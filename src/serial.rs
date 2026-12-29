//! A serial console on a USB serial adaptor (for example the FTDI FT232R, `/dev/cu.usbserial-*`),
//! raw 8 data bits, no parity, one stop bit, no flow control (`--console serial`).

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::time::Duration;

/// Speeds the adaptor and the consoles usually use.
pub const BAUDS: &[u32] = &[9600, 19200, 38400, 57600, 115200];

/// Serial devices that look like USB serial adaptors (macOS and Linux names).
pub fn candidates() -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir("/dev")
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| {
                    n.starts_with("cu.usbserial") || n.starts_with("cu.usbmodem") || n.starts_with("ttyUSB") || n.starts_with("ttyACM")
                })
                .map(|n| format!("/dev/{n}"))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// Opens the device at `baud` (raw, no flow control) with `data` bits (5 to 8), `parity` and
/// `stop` bits (1 or 2). Returns the open file.
pub fn open(path: &str, baud: u32, data: u8, parity: crate::Parity, stop: u8) -> Result<File, String> {
    let speed = match baud {
        9600 => libc::B9600,
        19200 => libc::B19200,
        38400 => libc::B38400,
        57600 => libc::B57600,
        115200 => libc::B115200,
        _ => return Err(format!("unsupported speed {baud} (use one of {BAUDS:?})")),
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            let hint = if cfg!(target_os = "linux") { " (your user needs to be in the dialout group)" } else { "" };
            format!("{path}: {e}{hint}")
        })?;
    let fd = file.as_raw_fd();
    // SAFETY: plain libc calls on a descriptor we own; the termios struct is filled by tcgetattr first.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut t) != 0 {
            return Err(format!("{path}: not a serial device"));
        }
        // raw: no echo, no line editing, no signals, no output or input translation
        t.c_iflag &= !(libc::IGNBRK | libc::BRKINT | libc::PARMRK | libc::ISTRIP | libc::INLCR | libc::IGNCR | libc::ICRNL | libc::IXON | libc::IXOFF | libc::IXANY);
        t.c_oflag &= !libc::OPOST;
        t.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG | libc::IEXTEN);
        t.c_cflag &= !(libc::CSIZE | libc::PARENB | libc::PARODD | libc::CSTOPB | libc::CRTSCTS);
        t.c_cflag |= frame_flags(data, parity, stop) | libc::CREAD | libc::CLOCAL;
        libc::cfsetispeed(&mut t, speed);
        libc::cfsetospeed(&mut t, speed);
        t.c_cc[libc::VMIN] = 1;
        t.c_cc[libc::VTIME] = 0;
        if libc::tcsetattr(fd, libc::TCSANOW, &t) != 0 {
            return Err(format!("{path}: could not set {baud} 8N1"));
        }
    }
    Ok(file)
}

fn parity_letter(p: crate::Parity) -> char {
    match p {
        crate::Parity::None => 'N',
        crate::Parity::Even => 'E',
        crate::Parity::Odd => 'O',
    }
}

/// The termios flags for the data bits, parity and stop bits.
fn frame_flags(data: u8, parity: crate::Parity, stop: u8) -> libc::tcflag_t {
    let size = match data {
        5 => libc::CS5,
        6 => libc::CS6,
        7 => libc::CS7,
        _ => libc::CS8,
    };
    let par = match parity {
        crate::Parity::None => 0,
        crate::Parity::Even => libc::PARENB,
        crate::Parity::Odd => libc::PARENB | libc::PARODD,
    };
    size | par | if stop == 2 { libc::CSTOPB } else { 0 }
}

/// Waits up to `timeout` for the device to have data and reads it. Returns the number of bytes
/// read (0 on timeout). An error means the device went away.
pub fn read_some(file: &mut File, buf: &mut [u8], timeout: Duration) -> Result<usize, String> {
    let mut p = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: one pollfd, owned by this function
    let ready = unsafe { libc::poll(&mut p, 1, ms) };
    if ready <= 0 {
        return Ok(0);
    }
    match file.read(buf) {
        Ok(n) => Ok(n),
        Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(0),
        Err(e) => Err(format!("serial port: {e} (was the adaptor unplugged?)")),
    }
}

/// Writes all of `bytes`, waiting when the adaptor's buffer is full.
pub fn write_all(file: &mut File, mut bytes: &[u8]) -> Result<(), String> {
    while !bytes.is_empty() {
        match file.write(bytes) {
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(2)),
            Err(e) => return Err(format!("serial port: {e}")),
        }
    }
    file.flush().map_err(|e| e.to_string())
}

/// `--console serial`: the device's bytes go to the terminal and the terminal's keys go to the
/// device, until Ctrl+\ (or SIGTERM/SIGINT).
pub fn console(path: &str, baud: u32, data: u8, parity: crate::Parity, stop: u8) -> Result<(), String> {
    crate::install_signal_handlers();
    let mut dev = open(path, baud, data, parity, stop)?;
    let raw = crate::RawMode::enter()?;
    eprintln!("Connected to {path} at {baud} {}{}{}. Ctrl+\\ disconnects.", data, parity_letter(parity), stop);
    let mut out = std::io::stdout();
    let mut buf = [0u8; 4096];
    let result = loop {
        if crate::signaled() {
            break Ok(());
        }
        let n = match read_some(&mut dev, &mut buf, Duration::from_millis(20)) {
            Ok(n) => n,
            Err(e) => break Err(e),
        };
        if n > 0 {
            if out.write_all(&buf[..n]).and_then(|_| out.flush()).is_err() {
                break Ok(());
            }
        }
        if crate::stdin_ready(0) {
            let mut keys = [0u8; 256];
            let k = std::io::stdin().read(&mut keys).map_err(|e| e.to_string())?;
            if keys[..k].contains(&0x1c) {
                break Ok(()); // Ctrl+\
            }
            if let Err(e) = write_all(&mut dev, &keys[..k]) {
                break Err(e);
            }
        }
    };
    drop(raw);
    println!();
    result
}
