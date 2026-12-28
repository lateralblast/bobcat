//! The "Analog VGA+KM to USB Adapter" (USB 0x152A:0x8463) on the command line: the
//! server's screen as text, with typed keys sent to the server (`--console usb`).
//!
//! The session and the video decoder are the same as the desktop app's (`gui/src-tauri/src/
//! usb_kvm.rs` and `usb_kvm_codec.rs`; copies, the two crates share no code). The screen is
//! read from the adapter's 8x16 text cells with the glyph table in `usb_font.rs`, which is the
//! same table the desktop app's Copy uses. Unix only (libusb, termios); see RESEARCH.md.
//!
//! Endpoints (interface 0): 0x04 commands out, 0x83 status and replies in (interrupt),
//! 0x82 video in (bulk).

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use rusb::{Context, DeviceHandle, UsbContext};

use crate::usb_font::GLYPHS;
use crate::usb_kvm_codec::{rgb565_to_rgba, Decoder};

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
const DEFAULT_FPGA: &str = "/Applications/USB Crash Cart Adapter.app/Contents/Resources/data/ulcvm.fgz";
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
    pub fn open() -> Result<Session, String> {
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
    pub fn refresh_status(&mut self) -> Result<(), String> {
        self.command(b"s")?;
        for msg in self.read_replies(Duration::from_millis(500))? {
            if let Some(st) = parse_status(&msg) {
                self.status = st;
            }
        }
        Ok(())
    }

    /// Makes sure the FPGA is loaded (the adapter's video logic). Loads the image from
    /// `BOBCAT_KVM_FPGA` or the vendor app's copy when the device reports it missing.
    pub fn ensure_fpga(&mut self) -> Result<(), String> {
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
    pub fn start_video(&mut self) -> Result<(), String> {
        self.command(b"g")?;
        // 'i' sent straight after 'g' did not produce a full picture on the R730 (0.3 s did).
        std::thread::sleep(Duration::from_millis(300));
        self.command(b"i")
    }

    /// Reads the next piece of the video endpoint. Returns an empty vector on timeout.
    /// Reads of 16 KB or less lost tiles on the R730, so the read is 64 KB.
    pub fn read_video(&mut self, timeout: Duration) -> Result<Vec<u8>, String> {
        let mut buf = vec![0u8; 65536];
        match self.handle.read_bulk(EP_VIDEO_IN, &mut buf, timeout) {
            Ok(n) => {
                buf.truncate(n);
                Ok(buf)
            }
            Err(rusb::Error::Timeout) => Ok(Vec::new()),
            Err(e) => Err(usb_err("video", e)),
        }
    }

    /// Answers any heartbeat the device has sent and records the status replies.
    pub fn service(&mut self) -> Result<(), String> {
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

    /// Sends a key press or release: `usage` is a USB HID keyboard usage, `all_up`
    /// says that no key is held after this event.
    pub fn send_key(&self, usage: u8, down: bool, all_up: bool) -> Result<(), String> {
        self.command(&[b'k', usage, 0, u8::from(down), u8::from(all_up)])
    }

    fn command(&self, msg: &[u8]) -> Result<(), String> {
        self.handle
            .write_bulk(EP_CMD_OUT, msg, Duration::from_secs(2))
            .map(|_| ())
            .map_err(|e| usb_err("command", e))
    }

    /// Reads replies from the status endpoint for `dur`. Heartbeats are recorded for
    /// `service` to answer; everything else is returned.
    fn read_replies(&mut self, dur: Duration) -> Result<Vec<Vec<u8>>, String> {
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

// ---- the screen as text --------------------------------------------------------------

/// Luminance of a picture pixel (0 outside the picture, which reads as dark).
fn luminance(dec: &Decoder, x: usize, y: usize) -> f32 {
    if x >= dec.width() || y >= dec.height() {
        return 0.0;
    }
    let [r, g, b, _] = rgb565_to_rgba(dec.pixel(x, y));
    f32::from(r) * 0.3 + f32::from(g) * 0.59 + f32::from(b) * 0.11
}

/// The character in the 8x16 cell whose top-left pixel is (x0, y0): a blank cell is a space.
/// Same rules as the desktop app's Copy (`readUsbText` in gui/ui/main.js).
fn glyph_at(dec: &Decoder, x0: usize, y0: usize) -> char {
    let mut lum = [0f32; 128];
    let (mut lo, mut hi) = (255f32, 0f32);
    for r in 0..16 {
        for c in 0..8 {
            let v = luminance(dec, x0 + c, y0 + r);
            lum[r * 8 + c] = v;
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if hi < 100.0 || hi - lo < 40.0 {
        return ' '; // dark, or no contrast: text is bright
    }
    let t = (lo + hi) / 2.0;
    let mut rows = [0u8; 16];
    for r in 0..16 {
        for c in 0..8 {
            if lum[r * 8 + c] > t {
                rows[r] |= 1 << (7 - c);
            }
        }
    }
    let ink: u32 = rows.iter().map(|v| v.count_ones()).sum();
    if ink < 3 {
        return ' '; // a stray pixel
    }
    let (mut best, mut best_d) = ('?', u32::MAX);
    for (ch, g) in GLYPHS {
        let d: u32 = (0..16).map(|r| (rows[r] ^ g[r]).count_ones()).sum();
        if d < best_d {
            best_d = d;
            best = *ch;
        }
    }
    if ink <= 5 {
        // the smallest glyphs (` , - .) match exactly; a few stray pixels do not
        return if best_d == 0 { best } else { ' ' };
    }
    if best_d <= 6 { best } else { '?' }
}

/// The whole picture as text: one line per 16-pixel row, trailing spaces and empty
/// trailing lines removed.
pub fn screen_text(dec: &Decoder) -> String {
    let mut lines: Vec<String> = Vec::new();
    for row in 0.. {
        let y0 = 1 + row * 16;
        if y0 >= dec.height() {
            break;
        }
        let mut line = String::new();
        for col in 0.. {
            let x0 = 4 + col * 8;
            if x0 >= dec.width() {
                break;
            }
            line.push(glyph_at(dec, x0, y0));
        }
        lines.push(line.trim_end().to_string());
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

// ---- keys -----------------------------------------------------------------------------

/// One key typed in the terminal, as a USB HID usage and the modifiers to hold with it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    pub usage: u8,
    /// 225 Shift, 224 Ctrl, 226 Alt (none when empty)
    pub modifiers: &'static [u8],
}

/// HID usage and whether Shift is needed, for a US-layout character.
fn char_usage(c: char) -> Option<(u8, bool)> {
    Some(match c {
        'a'..='z' => (4 + (c as u8 - b'a'), false),
        'A'..='Z' => (4 + (c as u8 - b'A'), true),
        '1'..='9' => (30 + (c as u8 - b'1'), false),
        '0' => (39, false),
        ' ' => (44, false),
        '-' => (45, false),
        '=' => (46, false),
        '[' => (47, false),
        ']' => (48, false),
        '\\' => (49, false),
        ';' => (51, false),
        '\'' => (52, false),
        '`' => (53, false),
        ',' => (54, false),
        '.' => (55, false),
        '/' => (56, false),
        '!' => (30, true),
        '@' => (31, true),
        '#' => (32, true),
        '$' => (33, true),
        '%' => (34, true),
        '^' => (35, true),
        '&' => (36, true),
        '*' => (37, true),
        '(' => (38, true),
        ')' => (39, true),
        '_' => (45, true),
        '+' => (46, true),
        '{' => (47, true),
        '}' => (48, true),
        '|' => (49, true),
        ':' => (51, true),
        '"' => (52, true),
        '~' => (53, true),
        '<' => (54, true),
        '>' => (55, true),
        '?' => (56, true),
        _ => return None,
    })
}

/// Splits what was read from the terminal into key strokes. Returns `None` when the
/// quit key (Ctrl+\) is among the bytes; the strokes before it are still returned.
pub fn parse_keys(bytes: &[u8]) -> (Vec<Stroke>, bool) {
    const SHIFT: &[u8] = &[225];
    const CTRL: &[u8] = &[224];
    const NONE: &[u8] = &[];
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        let stroke = match b {
            0x1c => return (out, true), // Ctrl+\ quits
            b'\r' | b'\n' => Stroke { usage: 40, modifiers: NONE },
            0x7f | 0x08 => Stroke { usage: 42, modifiers: NONE },
            b'\t' => Stroke { usage: 43, modifiers: NONE },
            27 if bytes.get(i) == Some(&b'[') => {
                // an escape sequence: arrows, Home, End, Delete, Page Up and Page Down
                let rest = &bytes[i + 1..];
                let (usage, used) = match rest {
                    [b'A', ..] => (82, 1),
                    [b'B', ..] => (81, 1),
                    [b'C', ..] => (79, 1),
                    [b'D', ..] => (80, 1),
                    [b'H', ..] => (74, 1),
                    [b'F', ..] => (77, 1),
                    [b'3', b'~', ..] => (76, 2),
                    [b'5', b'~', ..] => (75, 2),
                    [b'6', b'~', ..] => (78, 2),
                    _ => (0, 0),
                };
                i += 1 + used;
                if usage == 0 {
                    continue;
                }
                Stroke { usage, modifiers: NONE }
            }
            27 => Stroke { usage: 41, modifiers: NONE },
            1..=26 => Stroke { usage: 4 + (b - 1), modifiers: CTRL }, // Ctrl+letter (Ctrl+C is 3)
            32..=126 => match char_usage(b as char) {
                Some((usage, true)) => Stroke { usage, modifiers: SHIFT },
                Some((usage, false)) => Stroke { usage, modifiers: NONE },
                None => continue,
            },
            _ => continue, // non-ASCII bytes are not typed
        };
        out.push(stroke);
    }
    (out, false)
}

/// Sends one stroke: the modifiers go down, the key is pressed and released, and the
/// modifiers come up. `all_up` is set on the last event so the adapter knows nothing is held.
fn send_stroke(s: &Session, k: Stroke) -> Result<(), String> {
    for m in k.modifiers {
        s.send_key(*m, true, false)?;
    }
    s.send_key(k.usage, true, false)?;
    s.send_key(k.usage, false, k.modifiers.is_empty())?;
    for (n, m) in k.modifiers.iter().enumerate() {
        s.send_key(*m, false, n + 1 == k.modifiers.len())?;
    }
    Ok(())
}

// ---- the console ----------------------------------------------------------------------

/// `--console usb`: shows the server's screen as text, sends typed keys to the server,
/// until Ctrl+\ (or SIGTERM/SIGINT).
pub fn console() -> Result<(), String> {
    crate::install_signal_handlers();
    let mut s = Session::open()?;
    s.ensure_fpga()?;
    s.start_video()?;
    let st = s.status.clone();
    if st.no_video != 0 || st.width == 0 || st.height == 0 {
        return Err(format!(
            "no picture from the server (the adapter reports no video, code {}, {}x{})",
            st.no_video, st.width, st.height
        ));
    }
    let mut dec = Decoder::new(usize::from(st.width), usize::from(st.height));
    let raw = crate::RawMode::enter()?;
    eprintln!("Showing the USB VGA+KM adapter's screen ({}x{}). Ctrl+\\ disconnects.", st.width, st.height);
    let mut out = std::io::stdout();
    let mut first = true;
    let mut dirty = true;
    let mut next_draw = Instant::now();
    let mut next_service = Instant::now();
    loop {
        if crate::signaled() {
            break;
        }
        let chunk = s.read_video(Duration::from_millis(20))?;
        if !chunk.is_empty() {
            dec.push(&chunk);
            dirty = true;
        }
        if Instant::now() >= next_service {
            s.service()?;
            next_service = Instant::now() + Duration::from_millis(200);
        }
        if dirty && Instant::now() >= next_draw {
            let text = screen_text(&dec);
            let mut frame = String::new();
            frame.push_str(if first { "\x1b[2J\x1b[H" } else { "\x1b[H" });
            first = false;
            for line in text.lines() {
                frame.push_str(line);
                frame.push_str("\x1b[K\r\n");
            }
            frame.push_str("\x1b[J-- Ctrl+\\ disconnects --\x1b[K");
            out.write_all(frame.as_bytes()).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
            dirty = false;
            next_draw = Instant::now() + Duration::from_millis(250);
        }
        if crate::stdin_ready(0) {
            let mut buf = [0u8; 64];
            let n = std::io::stdin().read(&mut buf).map_err(|e| e.to_string())?;
            let (strokes, quit) = parse_keys(&buf[..n]);
            for k in strokes {
                send_stroke(&s, k)?;
            }
            if quit {
                break;
            }
        }
    }
    drop(raw);
    println!();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_letters_and_shifted_characters() {
        assert_eq!(parse_keys(b"a").0, vec![Stroke { usage: 4, modifiers: &[] }]);
        assert_eq!(parse_keys(b"A!").0, vec![
            Stroke { usage: 4, modifiers: &[225] },
            Stroke { usage: 30, modifiers: &[225] },
        ]);
    }

    #[test]
    fn enter_backspace_tab_and_arrows() {
        let (k, quit) = parse_keys(b"\r\x7f\t\x1b[A\x1b[3~");
        assert!(!quit);
        let usages: Vec<u8> = k.iter().map(|s| s.usage).collect();
        assert_eq!(usages, vec![40, 42, 43, 82, 76]);
    }

    #[test]
    fn ctrl_c_is_sent_and_ctrl_backslash_quits() {
        assert_eq!(parse_keys(&[3]).0, vec![Stroke { usage: 6, modifiers: &[224] }]);
        let (k, quit) = parse_keys(b"ab\x1cc");
        assert!(quit);
        assert_eq!(k.len(), 2);
    }

    #[test]
    fn lone_escape_is_escape() {
        assert_eq!(parse_keys(&[27]).0, vec![Stroke { usage: 41, modifiers: &[] }]);
    }
}
