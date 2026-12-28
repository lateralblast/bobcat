//! Session with the "Analog VGA+KM to USB Adapter" (USB 0x152A:0x8463).
//!
//! The adapter takes the server's VGA picture and sends it over one bulk
//! endpoint. Its protocol is vendor specific; the command letters below come
//! from the vendor app's protocol definitions, and the tile format is decoded
//! by `usb_kvm_codec` (both documented in RESEARCH.md). Only the picture is
//! handled so far: no keyboard or mouse events are sent.
//!
//! Endpoints (interface 0): 0x04 commands out, 0x83 status and replies in
//! (interrupt, 36-byte status messages every 10 ms), 0x82 video in (bulk).

#![allow(dead_code)] // the GUI does not call this yet

use std::io::Read;
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rusb::{Context, DeviceHandle, UsbContext};

use crate::usb_kvm_codec::Decoder;

pub const VENDOR_ID: u16 = 0x152a;
pub const PRODUCT_ID: u16 = 0x8463;

const EP_CMD_OUT: u8 = 0x04;
const EP_STATUS_IN: u8 = 0x83;
const EP_VIDEO_IN: u8 = 0x82;

/// Payload bytes of one FPGA block (the vendor's FPGA_DATA_BLKSIZE at high speed).
const FPGA_BLOCK: usize = 507;

/// Where the vendor app keeps its FPGA image (gzip). Only read when the device
/// reports no FPGA; `BOBCAT_KVM_FPGA` overrides the path.
#[cfg(target_os = "macos")]
const DEFAULT_FPGA: &str =
    "/Applications/USB Crash Cart Adapter.app/Contents/Resources/data/ulcvm.fgz";
#[cfg(not(target_os = "macos"))]
const DEFAULT_FPGA: &str = "";

/// What the adapter reports in its status message ('S').
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub fpga_loaded: bool,
    pub fpga_powered: bool,
    pub keyboard_ok: bool,
    /// 0 when a picture is present; the vendor's "no video" codes otherwise.
    pub no_video: u8,
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u8,
}

/// Parses a status message (`'S'` followed by 35 payload bytes), or `None`
/// when the message is too short.
pub fn parse_status(msg: &[u8]) -> Option<Status> {
    if msg.len() < 36 || msg[0] != b'S' {
        return None;
    }
    let p = &msg[1..];
    Some(Status {
        fpga_loaded: p[0] != 0,
        fpga_powered: p[1] != 0,
        keyboard_ok: p[3] != 0,
        no_video: p[5],
        width: u16::from_be_bytes([p[6], p[7]]),
        height: u16::from_be_bytes([p[8], p[9]]),
        refresh_hz: p[10],
    })
}

/// Debug log line (`BOBCAT_DEBUG=1`).
pub fn debug(msg: &str) {
    if std::env::var("BOBCAT_DEBUG").is_ok() {
        eprintln!("[bobcat] usb kvm: {msg}");
    }
}

/// A command for the adapter, sent from the VNC side to the USB thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    Key { usage: u8, down: bool, all_up: bool },
    Mouse { buttons: u8, x: u16, y: u16, dz: i16 },
}

/// The picture and what the VNC side still has to send. The USB thread fills
/// it; the VNC writer takes the dirty tiles out.
pub struct Picture {
    pub decoder: Decoder,
    /// One flag per 16x16 tile that changed since the last update was sent.
    pub dirty: Vec<bool>,
    /// The client's pending FramebufferUpdateRequest (`Some(incremental)`).
    pub requested: Option<bool>,
    /// Set when the session ends or the client goes away.
    pub stop: bool,
    /// Counts picture size changes; the RFB writer tells the client when it moves.
    pub generation: u64,
}

/// Shared state between the USB thread, the RFB reader and writer.
pub struct Shared {
    pub inner: Mutex<Picture>,
    pub cond: Condvar,
}

impl Shared {
    pub fn new(width: usize, height: usize) -> Shared {
        let decoder = Decoder::new(width, height);
        let (cols, rows) = decoder.grid();
        Shared {
            inner: Mutex::new(Picture {
                decoder,
                dirty: vec![true; cols * rows],
                requested: None,
                stop: false,
                generation: 0,
            }),
            cond: Condvar::new(),
        }
    }

    /// Starts a new picture of the given size (the server changed its mode).
    pub fn resize(&self, width: usize, height: usize) {
        let mut g = self.inner.lock().unwrap();
        g.decoder = Decoder::new(width, height);
        let (cols, rows) = g.decoder.grid();
        g.dirty = vec![true; cols * rows];
        g.generation += 1;
        drop(g);
        self.cond.notify_all();
    }

    pub fn stop(&self) {
        self.inner.lock().unwrap().stop = true;
        self.cond.notify_all();
    }

    pub fn stopped(&self) -> bool {
        self.inner.lock().unwrap().stop
    }
}

/// Errors from the adapter, as text for the user.
pub type Result<T> = std::result::Result<T, String>;

fn usb_err(what: &str, e: rusb::Error) -> String {
    match e {
        rusb::Error::Access => format!(
            "{what}: access denied. Another program has the adapter open; quit \"USB Crash Cart Adapter\" first."
        ),
        other => format!("{what}: {other}"),
    }
}

/// An open adapter.
pub struct Session {
    handle: DeviceHandle<Context>,
    /// Latest status seen.
    pub status: Status,
    /// Set when the device sent a heartbeat that has to be answered.
    heartbeat: Option<[u8; 4]>,
}

impl Session {
    /// Opens the first adapter found and claims its interface.
    pub fn open() -> Result<Session> {
        let ctx = Context::new().map_err(|e| usb_err("USB", e))?;
        let devices = ctx.devices().map_err(|e| usb_err("USB", e))?;
        let device = devices
            .iter()
            .find(|d| {
                d.device_descriptor()
                    .map(|dd| dd.vendor_id() == VENDOR_ID && dd.product_id() == PRODUCT_ID)
                    .unwrap_or(false)
            })
            .ok_or_else(|| "USB VGA+KM adapter not found".to_string())?;
        let handle = device.open().map_err(|e| usb_err("open adapter", e))?;
        // The device has one configuration; selecting it is harmless when it is already active.
        let _ = handle.set_active_configuration(1);
        handle.claim_interface(0).map_err(|e| usb_err("claim adapter", e))?;
        let mut s = Session {
            handle,
            status: Status {
                fpga_loaded: false,
                fpga_powered: false,
                keyboard_ok: false,
                no_video: 99,
                width: 0,
                height: 0,
                refresh_hz: 0,
            },
            heartbeat: None,
        };
        s.refresh_status()?;
        Ok(s)
    }

    /// Asks for a status message and reads what arrives for about half a second.
    pub fn refresh_status(&mut self) -> Result<()> {
        self.command(b"s")?;
        for msg in self.read_replies(Duration::from_millis(500))? {
            if let Some(st) = parse_status(&msg) {
                self.status = st;
            }
        }
        Ok(())
    }

    /// Makes sure the FPGA is loaded (the adapter's video logic). Loads the
    /// image from `BOBCAT_KVM_FPGA` or the vendor app's copy when the device
    /// reports it missing; does nothing when it is loaded already.
    pub fn ensure_fpga(&mut self) -> Result<()> {
        if self.status.fpga_loaded {
            return Ok(());
        }
        let path = std::env::var("BOBCAT_KVM_FPGA").unwrap_or_else(|_| DEFAULT_FPGA.to_string());
        if path.is_empty() {
            return Err("the adapter has no FPGA loaded and no FPGA image is configured (set BOBCAT_KVM_FPGA)".into());
        }
        let file = std::fs::File::open(&path).map_err(|e| format!("FPGA image {path}: {e}"))?;
        let mut image = Vec::new();
        flate2::read::GzDecoder::new(file)
            .read_to_end(&mut image)
            .map_err(|e| format!("FPGA image {path}: {e}"))?;
        self.command(b"e")?; // file transfer off, as the vendor app does before loading
        for (seq, block) in image.chunks(FPGA_BLOCK).enumerate() {
            let mut msg = Vec::with_capacity(1 + 4 + FPGA_BLOCK);
            msg.push(b'f');
            msg.extend_from_slice(&(seq as u16).to_be_bytes());
            msg.extend_from_slice(&(block.len() as u16).to_be_bytes());
            msg.extend_from_slice(block);
            msg.resize(1 + 4 + FPGA_BLOCK, 0);
            self.handle
                .write_bulk(EP_CMD_OUT, &msg, Duration::from_secs(5))
                .map_err(|e| usb_err("FPGA load", e))?;
        }
        // The device answers 'F' (good) or 'X' (bad) when it has configured the FPGA.
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            for msg in self.read_replies(Duration::from_millis(200))? {
                match msg.first() {
                    Some(b'F') => {
                        self.refresh_status()?;
                        return Ok(());
                    }
                    Some(b'X') => return Err("the adapter rejected the FPGA image".into()),
                    _ => {}
                }
            }
        }
        Err("no answer from the adapter after loading the FPGA image".into())
    }

    /// Starts the video stream and asks for a full picture.
    pub fn start_video(&mut self) -> Result<()> {
        self.command(b"g")?;
        // 'i' sent straight after 'g' did not produce a full picture on the R730 (0.3 s did).
        std::thread::sleep(Duration::from_millis(300));
        self.command(b"i")
    }

    /// Reads the next piece of the video endpoint. Returns an empty vector on timeout.
    pub fn read_video(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        // Reads of 16 KB or less lost tiles (8 s capture: 512 skipped words at 16 KB, 258 at 4 KB,
        // none at 64 KB), so 64 KB is the default; BOBCAT_KVM_READ overrides it for experiments.
        let size: usize = std::env::var("BOBCAT_KVM_READ").ok().and_then(|v| v.parse().ok()).unwrap_or(65536);
        let mut buf = vec![0u8; size];
        match self.handle.read_bulk(EP_VIDEO_IN, &mut buf, timeout) {
            Ok(n) => {
                buf.truncate(n);
                Ok(buf)
            }
            Err(rusb::Error::Timeout) => Ok(Vec::new()),
            Err(e) => Err(usb_err("video", e)),
        }
    }

    /// Answers any heartbeat the device has sent and returns the latest status
    /// seen in the replies. Call this now and then while the video runs.
    pub fn service(&mut self) -> Result<()> {
        for msg in self.read_replies(Duration::from_millis(1))? {
            if let Some(st) = parse_status(&msg) {
                self.status = st;
            }
        }
        if let Some(hb) = self.heartbeat.take() {
            let mut out = vec![b'H'];
            out.extend_from_slice(&hb);
            self.handle
                .write_bulk(EP_CMD_OUT, &out, Duration::from_secs(1))
                .map_err(|e| usb_err("heartbeat", e))?;
        }
        Ok(())
    }

    /// Asks the adapter for a status message (it arrives on the status endpoint).
    pub fn request_status(&self) -> Result<()> {
        self.command(b"s")
    }

    /// Sends a key press or release: `usage` is a USB HID keyboard usage, `all_up`
    /// says that no key is held after this event.
    pub fn send_key(&self, usage: u8, down: bool, all_up: bool) -> Result<()> {
        self.command(&[b'k', usage, 0, u8::from(down), u8::from(all_up)])
    }

    /// Sends the pointer state. `x` and `y` are picture pixels (absolute mode),
    /// `buttons` is 1 left, 2 right, 4 middle, and `dz` the wheel movement.
    pub fn send_mouse(&self, buttons: u8, x: u16, y: u16, dz: i16) -> Result<()> {
        let mut m = vec![b'm', 1, buttons];
        m.extend_from_slice(&(x as i16).to_be_bytes());
        m.extend_from_slice(&(y as i16).to_be_bytes());
        m.extend_from_slice(&dz.to_be_bytes());
        self.command(&m)
    }

    fn command(&self, msg: &[u8]) -> Result<()> {
        self.handle
            .write_bulk(EP_CMD_OUT, msg, Duration::from_secs(2))
            .map(|_| ())
            .map_err(|e| usb_err("command", e))
    }

    /// Reads replies from the status endpoint for `dur`. Heartbeats are recorded
    /// for `service` to answer; everything else is returned.
    fn read_replies(&mut self, dur: Duration) -> Result<Vec<Vec<u8>>> {
        let end = Instant::now() + dur;
        let mut out = Vec::new();
        let mut buf = [0u8; 64];
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let wait = left.clamp(Duration::from_millis(1), Duration::from_millis(100));
            match self.handle.read_interrupt(EP_STATUS_IN, &mut buf, wait) {
                Ok(n) => {
                    let msg = buf[..n].to_vec();
                    if msg.first() == Some(&b'H') && msg.len() >= 5 {
                        self.heartbeat = Some([msg[1], msg[2], msg[3], msg[4]]);
                    } else if !msg.is_empty() {
                        out.push(msg);
                    }
                }
                Err(rusb::Error::Timeout) => {}
                Err(e) => return Err(usb_err("status", e)),
            }
            if Instant::now() >= end {
                break;
            }
        }
        Ok(out)
    }
}

/// Opens the adapter, starts the video and returns the picture after `seconds`
/// (RGBA, `width * height * 4`) with the status it was taken with.
pub fn capture(seconds: f32) -> Result<(Status, Vec<u8>)> {
    let mut s = Session::open()?;
    s.ensure_fpga()?;
    s.start_video()?;
    let mut decoder: Option<Decoder> = None;
    let mut total = 0usize;
    let end = Instant::now() + Duration::from_secs_f32(seconds);
    while Instant::now() < end {
        let chunk = s.read_video(Duration::from_millis(300))?;
        total += chunk.len();
        if let Ok(path) = std::env::var("BOBCAT_KVM_DUMP") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = f.write_all(&chunk);
            }
        }
        if !chunk.is_empty() {
            let d = decoder.get_or_insert_with(|| {
                let st = &s.status;
                Decoder::new(usize::from(st.width).max(1), usize::from(st.height).max(1))
            });
            d.push(&chunk);
        }
        s.service()?;
    }
    let status = s.status.clone();
    match decoder {
        Some(d) => {
            eprintln!("usb_kvm: {} bytes, skipped {} words, resyncs {}", total, d.skipped_words(), d.resyncs());
            Ok((status, d.rgba()))
        }
        None => Err(format!(
            "no video from the adapter (no_video={}, fpga_loaded={})",
            status.no_video, status.fpga_loaded
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_status_message_seen_on_the_r730() {
        // 'S' then 35 bytes as read from the adapter with the R730 picture: 1024x768 at 60 Hz.
        let msg: [u8; 36] = [
            0x53, 0x01, 0x01, 0x00, 0x01, 0x00, 0x00, 0x04, 0x00, 0x03, 0x00, 0x3c, 0x01, 0x00, 0x03, 0xe8,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x50, 0x50,
            0x50, 0x04, 0x04, 0x04,
        ];
        let st = parse_status(&msg).expect("status");
        assert!(st.fpga_loaded && st.fpga_powered && st.keyboard_ok);
        assert_eq!(st.no_video, 0);
        assert_eq!((st.width, st.height, st.refresh_hz), (1024, 768, 60));
    }

    #[test]
    fn rejects_short_or_other_messages() {
        assert!(parse_status(&[0x53, 0, 0]).is_none());
        assert!(parse_status(&[b'V'; 60]).is_none());
    }
}

#[cfg(test)]
mod device_tests {
    use super::*;

    /// Captures from the attached adapter. Needs the vendor app closed.
    /// `BOBCAT_KVM_OUT` gets the RGBA picture, `BOBCAT_KVM_SECS` the time (default 5).
    /// Run with `cargo test --lib usb_kvm -- --ignored capture_to_file --nocapture`.
    #[test]
    #[ignore]
    fn capture_to_file() {
        let out = std::env::var("BOBCAT_KVM_OUT").expect("set BOBCAT_KVM_OUT");
        let secs: f32 = std::env::var("BOBCAT_KVM_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(5.0);
        let (status, rgba) = capture(secs).expect("capture");
        eprintln!("status: {status:?}, {} bytes", rgba.len());
        std::fs::write(out, rgba).expect("write picture");
    }
}

/// Starts the adapter for the VNC canvas: opens it, starts the video, runs the
/// USB thread and serves one RFB client on 127.0.0.1. Returns the port to
/// connect to. The USB thread stops when that client goes away.
pub fn bridge() -> Result<u16> {
    debug("opening the adapter");
    let mut s = open_with_retry()?;
    debug(&format!("adapter open: {:?}", s.status));
    s.ensure_fpga()?;
    debug("FPGA ok");
    s.start_video()?;
    s.refresh_status()?;
    let st = s.status.clone();
    debug(&format!("status {:?}", st));
    if st.no_video != 0 || st.width == 0 || st.height == 0 {
        return Err(format!(
            "no picture from the server (no_video={}, {}x{}): check the VGA cable and that the server is on",
            st.no_video, st.width, st.height
        ));
    }
    let (w, h) = (usize::from(st.width), usize::from(st.height));
    let shared = Arc::new(Shared::new(w, h));
    let (tx, rx) = channel::<Input>();
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("local port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    debug(&format!("serving on 127.0.0.1:{port}"));

    let usb_shared = shared.clone();
    thread::spawn(move || {
        pump(s, &usb_shared, rx);
        usb_shared.stop();
    });
    let rfb_shared = shared;
    thread::spawn(move || {
        crate::usb_kvm_rfb::accept_one(listener, rfb_shared, tx, (st.width, st.height));
    });
    Ok(port)
}

/// Opens the adapter, retrying for a few seconds: a session that is just being
/// closed (the previous connection) still holds the interface for a moment.
fn open_with_retry() -> Result<Session> {
    let mut last = String::new();
    for _ in 0..30 {
        match Session::open() {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(last)
}

/// The USB thread: forwards commands from the VNC side to the adapter, and
/// decodes the video into the shared picture until the client goes away.
fn pump(mut s: Session, shared: &Shared, rx: Receiver<Input>) {
    let mut chunks = 0u64;
    let mut last_log = Instant::now();
    let mut next_status = Instant::now();
    // BOBCAT_KVM_STATUS_POLL=1 asks for a status message every second (experiment: it may disturb the stream)
    let poll_status = std::env::var("BOBCAT_KVM_STATUS_POLL").as_deref() == Ok("1");
    // a new size is taken only when the adapter reports it twice in a row (a mode change passes through odd readings)
    let mut pending_size: Option<(u16, u16)> = None;
    loop {
        if shared.stopped() {
            break;
        }
        if Instant::now() >= next_status {
            next_status = Instant::now() + Duration::from_secs(1);
            // the status read during the last second is checked here, once per reading
            let st = s.status.clone();
            let (w, h) = {
                let g = shared.inner.lock().unwrap();
                (g.decoder.width(), g.decoder.height())
            };
            let reported = (st.width, st.height);
            let differs = usize::from(reported.0) != w || usize::from(reported.1) != h;
            let usable = st.no_video == 0 && reported.0 > 0 && reported.1 > 0;
            if usable && differs {
                if pending_size == Some(reported) {
                    debug(&format!("picture size {}x{} -> {}x{}", w, h, reported.0, reported.1));
                    shared.resize(usize::from(reported.0), usize::from(reported.1));
                    pending_size = None;
                } else {
                    pending_size = Some(reported);
                }
            } else {
                pending_size = None;
            }
            if poll_status {
                if let Err(e) = s.request_status() {
                    eprintln!("[bobcat] usb kvm: {e}");
                    break;
                }
            }
        }
        while let Ok(input) = rx.try_recv() {
            let t0 = Instant::now();
            let r = match input {
                Input::Key { usage, down, all_up } => s.send_key(usage, down, all_up),
                Input::Mouse { buttons, x, y, dz } => s.send_mouse(buttons, x, y, dz),
            };
            debug(&format!("input took {} ms", t0.elapsed().as_millis()));
            if let Err(e) = r {
                eprintln!("[bobcat] usb kvm input: {e}");
            }
        }
        match s.read_video(Duration::from_millis(20)) {
            Ok(chunk) if !chunk.is_empty() => {
                let mut g = shared.inner.lock().unwrap();
                let (cols, _) = g.decoder.grid();
                let touched = g.decoder.push(&chunk);
                chunks += 1;
                if chunks % 50 == 1 {
                    debug(&format!(
                        "video chunks {chunks}, last {} bytes, tiles touched {}, skipped words {}, resyncs {}, {:.0} ms since the last 50",
                        chunk.len(), touched.len(), g.decoder.skipped_words(), g.decoder.resyncs(), last_log.elapsed().as_millis()
                    ));
                    last_log = Instant::now();
                }
                for (c, r) in touched {
                    g.dirty[r * cols + c] = true;
                }
                drop(g);
                shared.cond.notify_all();
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("[bobcat] usb kvm: {e}");
                break;
            }
        }
        if let Err(e) = s.service() {
            eprintln!("[bobcat] usb kvm: {e}");
            break;
        }
    }
    shared.stop();
}

#[cfg(test)]
mod bridge_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    /// Minimal RFB client for the live test: returns the picture as BGRX.
    struct Rfb {
        c: TcpStream,
        w: usize,
        h: usize,
        fb: Vec<u8>,
    }

    impl Rfb {
        fn connect(port: u16) -> Rfb {
            let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut v = [0u8; 12];
            c.read_exact(&mut v).unwrap();
            c.write_all(b"RFB 003.008\n").unwrap();
            let mut sec = [0u8; 2];
            c.read_exact(&mut sec).unwrap();
            c.write_all(&[1]).unwrap();
            let mut ok = [0u8; 4];
            c.read_exact(&mut ok).unwrap();
            c.write_all(&[1]).unwrap();
            let mut init = [0u8; 24];
            c.read_exact(&mut init).unwrap();
            let w = u16::from_be_bytes([init[0], init[1]]) as usize;
            let h = u16::from_be_bytes([init[2], init[3]]) as usize;
            let n = u32::from_be_bytes([init[20], init[21], init[22], init[23]]) as usize;
            let mut name = vec![0u8; n];
            c.read_exact(&mut name).unwrap();
            Rfb { c, w, h, fb: vec![0; w * h * 4] }
        }

        /// Asks for an update and applies it to the local picture. Returns false when the
        /// server sent nothing (an incremental request waits for a change).
        fn update(&mut self, incremental: bool) -> bool {
            let w = self.w as u16;
            let h = self.h as u16;
            let mut req = vec![3, u8::from(incremental), 0, 0, 0, 0];
            req.extend_from_slice(&w.to_be_bytes());
            req.extend_from_slice(&h.to_be_bytes());
            self.c.write_all(&req).unwrap();
            let mut hdr = [0u8; 4];
            if self.c.read_exact(&mut hdr).is_err() {
                return false;
            }
            let n = u16::from_be_bytes([hdr[2], hdr[3]]);
            for _ in 0..n {
                let mut r = [0u8; 12];
                self.c.read_exact(&mut r).unwrap();
                let x = u16::from_be_bytes([r[0], r[1]]) as usize;
                let y = u16::from_be_bytes([r[2], r[3]]) as usize;
                let rw = u16::from_be_bytes([r[4], r[5]]) as usize;
                let rh = u16::from_be_bytes([r[6], r[7]]) as usize;
                let mut px = vec![0u8; rw * rh * 4];
                self.c.read_exact(&mut px).unwrap();
                for row in 0..rh {
                    let dst = ((y + row) * self.w + x) * 4;
                    self.fb[dst..dst + rw * 4].copy_from_slice(&px[row * rw * 4..(row + 1) * rw * 4]);
                }
            }
            true
        }

        fn key(&mut self, keysym: u32) {
            let mut m = vec![4, 1, 0, 0];
            m.extend_from_slice(&keysym.to_be_bytes());
            self.c.write_all(&m).unwrap();
            m[1] = 0;
            self.c.write_all(&m).unwrap();
        }

        fn pointer(&mut self, mask: u8, x: u16, y: u16) {
            let mut m = vec![5, mask];
            m.extend_from_slice(&x.to_be_bytes());
            m.extend_from_slice(&y.to_be_bytes());
            self.c.write_all(&m).unwrap();
        }

        fn save(&self, path: &str) {
            std::fs::write(path, &self.fb).unwrap();
        }
    }

    /// Needs the R730 adapter attached, the vendor app closed, and no GUI running.
    /// Types BOBCAT_KVM_TYPE (default "x") and a Backspace at the login prompt,
    /// saving the picture before (BOBCAT_KVM_OUT_BEFORE) and after (BOBCAT_KVM_OUT_AFTER)
    /// as BGRX bytes with the size printed.
    /// Run with `cargo test --lib usb_kvm::bridge_tests -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn typing_reaches_the_server() {
        let before = std::env::var("BOBCAT_KVM_OUT_BEFORE").expect("set BOBCAT_KVM_OUT_BEFORE");
        let after = std::env::var("BOBCAT_KVM_OUT_AFTER").expect("set BOBCAT_KVM_OUT_AFTER");
        let text = std::env::var("BOBCAT_KVM_TYPE").unwrap_or_else(|_| "x".into());
        let port = bridge().expect("bridge");
        let mut c = Rfb::connect(port);
        eprintln!("picture {}x{}", c.w, c.h);
        // a full picture takes about ten seconds of stream: poll until the picture is complete
        let start = std::time::Instant::now();
        c.update(false);
        while start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(500));
            c.update(true);
        }
        c.save(&before);
        for ch in text.chars() {
            c.key(ch as u32);
            std::thread::sleep(Duration::from_millis(150));
        }
        std::thread::sleep(Duration::from_millis(800));
        if std::env::var("BOBCAT_KVM_ENTER").is_ok() {
            c.key(0xff0d); // Return
            // BOBCAT_KVM_WAIT_SECS (default 1.5): time for the adapter to show the change
            let wait: f64 = std::env::var("BOBCAT_KVM_WAIT_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(1.5);
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
        // BOBCAT_KVM_BACKSPACES (default 1) Backspaces after the text, to clear what was typed
        let backspaces: usize = std::env::var("BOBCAT_KVM_BACKSPACES").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        for _ in 0..backspaces {
            c.key(0xff08);
            std::thread::sleep(Duration::from_millis(150));
        }
        // pointer: a move, a left click and a wheel notch (a text console shows no pointer;
        // errors from the adapter are logged as "usb kvm input")
        for (mask, x, y) in [(0u8, 100u16, 100u16), (1, 100, 100), (0, 100, 100), (8, 100, 100), (0, 100, 100)] {
            c.pointer(mask, x, y);
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(1500));
        for _ in 0..3 {
            if !c.update(true) {
                eprintln!("no update after the last keys (the screen did not change)");
                break;
            }
        }
        c.save(&after);
        eprintln!("typed {text:?} and a BackSpace");
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    /// Watches the adapter's status messages for BOBCAT_KVM_SECS (default 15) and prints
    /// each change. Needs the adapter free (no GUI running).
    /// Run with `cargo test --lib usb_kvm::status_tests -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn watch_status() {
        let secs: u64 = std::env::var("BOBCAT_KVM_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(15);
        let mut s = Session::open().expect("open");
        eprintln!("start: {:?}", s.status);
        let end = Instant::now() + Duration::from_secs(secs);
        let mut count = 0u64;
        let mut last = s.status.clone();
        while Instant::now() < end {
            let _ = s.read_video(Duration::from_millis(50));
            s.service().expect("service");
            count += 1;
            if s.status != last {
                eprintln!("change after {} polls: {:?}", count, s.status);
                last = s.status.clone();
            }
        }
        eprintln!("done, final: {:?}", s.status);
    }
}

#[cfg(test)]
mod raw_status_tests {
    use super::*;

    /// Prints the raw status fields (ticks, words, fps, pixPerClk) a few times.
    /// Run with `cargo test --lib usb_kvm::raw_status_tests -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_raw_status() {
        let mut s = Session::open().expect("open");
        for _ in 0..4 {
            s.request_status().unwrap();
            for msg in s.read_replies(Duration::from_millis(400)).unwrap() {
                if msg.first() == Some(&b'S') && msg.len() >= 36 {
                    let p = &msg[1..];
                    eprintln!(
                        "fpga {} pow {} kbd {} km {} leds {} novideo {} w {} h {} hz {} pixPerClk {} savedPos {} ticks {} words {} fps {} misc {:?}",
                        p[0], p[1], p[2], p[3], p[4], p[5],
                        u16::from_be_bytes([p[6], p[7]]), u16::from_be_bytes([p[8], p[9]]), p[10], p[11], p[12],
                        u16::from_be_bytes([p[13], p[14]]), u32::from_be_bytes([p[15], p[16], p[17], p[18]]), p[19], &p[20..35]
                    );
                }
            }
        }
    }
}
