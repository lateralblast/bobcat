//! A serial console on a USB serial adaptor (for example the FTDI FT232R, `/dev/cu.usbserial-*`):
//! raw 8 data bits, no parity, one stop bit, no flow control. The page shows it as a text console
//! (protocol "Serial"); the same port code is in the command line (`src/serial.rs`).

use tauri::{AppHandle, State};

use crate::Session;

/// Speeds the adaptor and the consoles usually use.
pub const BAUDS: &[u32] = &[9600, 19200, 38400, 57600, 115200];

/// Serial parity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Parity {
    None,
    Even,
    Odd,
}

impl Parity {
    pub fn parse(s: &str) -> Result<Parity, String> {
        match s {
            "none" => Ok(Parity::None),
            "even" => Ok(Parity::Even),
            "odd" => Ok(Parity::Odd),
            other => Err(format!("unknown parity {other}")),
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Receiver;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tauri::AppHandle;

    use super::Parity;
    use crate::Cmd;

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

    /// Opens the device at `baud` (raw, no flow control) with `data` bits, `parity` and `stop` bits.
    pub fn open(path: &str, baud: u32, data: u8, parity: Parity, stop: u8) -> Result<File, String> {
        let speed = match baud {
            9600 => libc::B9600,
            19200 => libc::B19200,
            38400 => libc::B38400,
            57600 => libc::B57600,
            115200 => libc::B115200,
            _ => return Err(format!("unsupported speed {baud}")),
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
        // SAFETY: plain libc calls on a descriptor we own; tcgetattr fills the struct first.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) != 0 {
                return Err(format!("{path}: not a serial device"));
            }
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

    /// The termios flags for the data bits, parity and stop bits.
    fn frame_flags(data: u8, parity: Parity, stop: u8) -> libc::tcflag_t {
        let size = match data {
            5 => libc::CS5,
            6 => libc::CS6,
            7 => libc::CS7,
            _ => libc::CS8,
        };
        let par = match parity {
            Parity::None => 0,
            Parity::Even => libc::PARENB,
            Parity::Odd => libc::PARENB | libc::PARODD,
        };
        size | par | if stop == 2 { libc::CSTOPB } else { 0 }
    }

    /// Waits up to `timeout` for data and reads it (0 bytes on timeout).
    fn read_some(file: &mut File, buf: &mut [u8], timeout: Duration) -> Result<usize, String> {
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

    fn write_all(file: &mut File, mut bytes: &[u8]) -> Result<(), String> {
        while !bytes.is_empty() {
            match file.write(bytes) {
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(2)),
                Err(e) => return Err(format!("serial port: {e}")),
            }
        }
        file.flush().map_err(|e| e.to_string())
    }

    /// Runs the console until Stop: the device's bytes go to the page, typed bytes to the device.
    pub fn run(app: &AppHandle, device: &str, baud: u32, data: u8, parity: Parity, stop_bits: u8, cmds: &Receiver<Cmd>) -> Result<(), String> {
        let mut dev = open(device, baud, data, parity, stop_bits)?;
        let mut reader = dev.try_clone().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let failed: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let reader_thread = {
            let (stop, failed, app) = (stop.clone(), failed.clone(), app.clone());
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 4096];
                while !stop.load(Ordering::SeqCst) {
                    match read_some(&mut reader, &mut buf, Duration::from_millis(50)) {
                        Ok(0) => {}
                        Ok(n) => crate::emit_term(&app, &buf[..n]),
                        Err(e) => {
                            *failed.lock().unwrap() = Some(e);
                            break;
                        }
                    }
                }
            })
        };
        crate::status(app, format!("connected to {device} at {baud} {data}{}{stop_bits}", match parity { Parity::None => 'N', Parity::Even => 'E', Parity::Odd => 'O' }));
        let result = loop {
            if let Some(e) = failed.lock().unwrap().take() {
                break Err(e);
            }
            let mut stopped = false;
            while let Ok(cmd) = cmds.try_recv() {
                match cmd {
                    Cmd::Stop => stopped = true,
                    Cmd::Input(bytes) => {
                        if let Err(e) = write_all(&mut dev, &bytes) {
                            *failed.lock().unwrap() = Some(e);
                        }
                    }
                    _ => {}
                }
            }
            if stopped {
                break Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        stop.store(true, Ordering::SeqCst);
        let _ = reader_thread.join();
        result
    }
}

#[cfg(not(unix))]
mod imp {
    use std::sync::mpsc::Receiver;

    use tauri::AppHandle;

    use crate::Cmd;

    pub fn candidates() -> Vec<String> {
        Vec::new()
    }

    pub fn run(_app: &AppHandle, _device: &str, _baud: u32, _data: u8, _parity: super::Parity, _stop: u8, _cmds: &Receiver<Cmd>) -> Result<(), String> {
        Err("serial consoles are not available on Windows yet".into())
    }
}

/// The serial devices that look like USB serial adaptors (for the device list in the page).
#[tauri::command]
pub fn serial_ports() -> Vec<String> {
    imp::candidates()
}

/// Opens the serial console on `device` at `baud` with `data` bits (5 to 8), `parity` (none, even or odd)
/// and `stop` bits (1 or 2); the page's keyboard goes to it.
#[tauri::command]
pub fn connect_serial(app: AppHandle, state: State<Session>, device: String, baud: u32, data: u8, parity: String, stop: u8) {
    crate::disconnect(state.clone());
    crate::wait_text_session(8); // let the previous session release the device first
    let (tx, rx) = std::sync::mpsc::channel();
    *state.0.lock().unwrap() = Some(tx);
    let handle = std::thread::spawn(move || {
        let parity = match Parity::parse(&parity) {
            Ok(p) if BAUDS.contains(&baud) && (5..=8).contains(&data) && (stop == 1 || stop == 2) => p,
            Ok(_) => {
                crate::status(&app, format!("error: speed {baud}, {data} data bits or {stop} stop bits is not one of the choices"));
                return;
            }
            Err(e) => {
                crate::status(&app, format!("error: {e}"));
                return;
            }
        };
        crate::status(&app, format!("opening {device} at {baud}..."));
        match imp::run(&app, &device, baud, data, parity, stop, &rx) {
            Ok(()) => crate::status(&app, "disconnected"),
            Err(e) => crate::status(&app, format!("error: {e}")),
        }
    });
    *crate::TEXT_THREAD.lock().unwrap() = Some(handle);
}
