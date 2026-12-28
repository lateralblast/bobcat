//! A small RFB (VNC) server in front of the USB adapter. The GUI's VNC canvas
//! connects to it on 127.0.0.1, the same way the AMT and ARD protocols use
//! their local bridges. It sends the adapter's picture as Raw rectangles in one
//! fixed format (32 bits, little-endian, bytes B G R pad) and turns the client's
//! key and pointer events into adapter commands.
//!
//! Only one client is served. The format the client asks for is ignored: the
//! GUI always asks for the format this server sends.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::usb_kvm::{Input, Shared};
use crate::usb_kvm_codec::{rgb565_to_rgba, TILE};

/// Desktop name sent in ServerInit.
pub const NAME: &str = "USB VGA+KM";

/// Serves the first client that connects, then stops listening.
pub fn accept_one(listener: TcpListener, shared: Arc<Shared>, inputs: Sender<Input>, size: (u16, u16)) {
    let Ok((stream, _)) = listener.accept() else {
        shared.stop();
        return;
    };
    crate::usb_kvm::debug("client connected");
    drop(listener);
    if let Err(e) = serve(stream, &shared, inputs, size) {
        crate::usb_kvm::debug(&format!("client: {e}"));
    }
    crate::usb_kvm::debug("client gone");
    shared.stop();
}

/// The 16-byte pixel format this server always uses.
fn pixel_format() -> [u8; 16] {
    // bpp, depth, big-endian, true-colour, red/green/blue max (u16 each), red/green/blue shift, 3 pad
    [32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]
}

fn serve(mut s: TcpStream, shared: &Arc<Shared>, inputs: Sender<Input>, size: (u16, u16)) -> std::io::Result<()> {
    s.set_nodelay(true)?;
    s.write_all(b"RFB 003.008\n")?;
    let mut version = [0u8; 12];
    s.read_exact(&mut version)?;
    // one security type: None
    s.write_all(&[1, 1])?;
    let mut chosen = [0u8; 1];
    s.read_exact(&mut chosen)?;
    s.write_all(&0u32.to_be_bytes())?; // SecurityResult: OK
    let mut shared_flag = [0u8; 1];
    s.read_exact(&mut shared_flag)?;

    let mut init = Vec::new();
    init.extend_from_slice(&size.0.to_be_bytes());
    init.extend_from_slice(&size.1.to_be_bytes());
    init.extend_from_slice(&pixel_format());
    init.extend_from_slice(&(NAME.len() as u32).to_be_bytes());
    init.extend_from_slice(NAME.as_bytes());
    s.write_all(&init)?;

    let writer = s.try_clone()?;
    let reader_shared = shared.clone();
    thread::spawn(move || read_loop(s, &reader_shared, inputs));
    write_loop(writer, shared)
}

/// Reads the client's messages. Requests are recorded for the writer; key and
/// pointer events are sent to the USB thread. Returns when the client goes away.
fn read_loop(mut s: TcpStream, shared: &Arc<Shared>, inputs: Sender<Input>) {
    let mut keys = KeyState::default();
    loop {
        let mut t = [0u8; 1];
        if s.read_exact(&mut t).is_err() {
            break;
        }
        let ok = match t[0] {
            // SetPixelFormat: 3 pad, 16 bytes of format (ignored, see above)
            0 => skip(&mut s, 19),
            // SetEncodings: 1 pad, count, then 4 bytes per encoding
            2 => match read(&mut s, 3) {
                Ok(b) => {
                    let n = usize::from(u16::from_be_bytes([b[1], b[2]]));
                    skip(&mut s, 4 * n)
                }
                Err(_) => false,
            },
            // FramebufferUpdateRequest: incremental, x, y, w, h
            3 => match read(&mut s, 9) {
                Ok(b) => {
                    let mut p = shared.inner.lock().unwrap();
                    // a full request wins over an incremental one still waiting
                    let incremental = b[0] != 0;
                    p.requested = Some(match p.requested {
                        Some(false) => false,
                        _ => incremental,
                    });
                    drop(p);
                    shared.cond.notify_all();
                    true
                }
                Err(_) => false,
            },
            // KeyEvent: down, 2 pad, keysym
            4 => match read(&mut s, 7) {
                Ok(b) => {
                    let keysym = u32::from_be_bytes([b[3], b[4], b[5], b[6]]);
                    for input in keys.event(keysym, b[0] != 0) {
                        let _ = inputs.send(input);
                    }
                    true
                }
                Err(_) => false,
            },
            // PointerEvent: button mask, x, y
            5 => match read(&mut s, 5) {
                Ok(b) => {
                    let mask = b[0];
                    let x = u16::from_be_bytes([b[1], b[2]]);
                    let y = u16::from_be_bytes([b[3], b[4]]);
                    let buttons = pointer_buttons(mask);
                    let _ = inputs.send(Input::Mouse { buttons, x, y, dz: 0 });
                    // bits 3 and 4 are the wheel: a press is one notch (up is negative, as the vendor sends it)
                    if mask & 8 != 0 {
                        let _ = inputs.send(Input::Mouse { buttons, x, y, dz: -1 });
                    }
                    if mask & 16 != 0 {
                        let _ = inputs.send(Input::Mouse { buttons, x, y, dz: 1 });
                    }
                    true
                }
                Err(_) => false,
            },
            // ClientCutText: 3 pad, length, text (not used)
            6 => match read(&mut s, 7) {
                Ok(b) => {
                    let n = u32::from_be_bytes([b[3], b[4], b[5], b[6]]) as usize;
                    skip(&mut s, n)
                }
                Err(_) => false,
            },
            _ => false,
        };
        if !ok {
            break;
        }
    }
    // releasing the keys the client left down, so the server does not see them stuck
    for input in keys.release_all() {
        let _ = inputs.send(input);
    }
    shared.stop();
}

/// Maps RFB pointer bits to the adapter's (1 left, 2 right, 4 middle).
fn pointer_buttons(mask: u8) -> u8 {
    (mask & 1) | ((mask >> 1) & 1) << 2 | ((mask >> 2) & 1) << 1
}

fn read(s: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
    let mut b = vec![0u8; n];
    s.read_exact(&mut b)?;
    Ok(b)
}

fn skip(s: &mut TcpStream, n: usize) -> bool {
    let mut left = n;
    let mut buf = [0u8; 4096];
    while left > 0 {
        let k = left.min(buf.len());
        if s.read_exact(&mut buf[..k]).is_err() {
            return false;
        }
        left -= k;
    }
    true
}

/// Sends updates to the client when it asks for them. A full update is sent
/// for a non-incremental request (and the first one); an incremental request is
/// answered with the tiles that changed.
fn write_loop(mut s: TcpStream, shared: &Arc<Shared>) -> std::io::Result<()> {
    let mut full_sent = false;
    let mut seen_generation = shared.inner.lock().unwrap().generation;
    loop {
        let update = {
            let mut g = shared.inner.lock().unwrap();
            loop {
                if g.stop {
                    return Ok(());
                }
                if g.generation != seen_generation && g.requested.is_some() {
                    // the picture changed size: answer the request with a DesktopSize message; the
                    // client then asks for the whole new picture
                    seen_generation = g.generation;
                    g.requested = None;
                    full_sent = false;
                    let (w, h) = (g.decoder.width(), g.decoder.height());
                    break desktop_size(w, h);
                }
                if let Some(incremental) = g.requested {
                    if !full_sent {
                        crate::usb_kvm::debug("first update requested");
                    }
                    let full = !incremental || !full_sent;
                    if full || g.dirty.iter().any(|&d| d) {
                        g.requested = None;
                        let (cols, rows) = g.decoder.grid();
                        let (w, h) = (g.decoder.width(), g.decoder.height());
                        let rects = rectangles(cols, rows, w, h, &g.dirty, full);
                        g.dirty.iter_mut().for_each(|d| *d = false);
                        full_sent = true;
                        // copy the 16-bit pixels while locked; the USB thread waits for this lock
                        // to decode, and a stall there lets the adapter drop video data
                        break encode(&snapshot(&g.decoder, &rects));
                    }
                }
                let (ng, _) = shared.cond.wait_timeout(g, Duration::from_millis(100)).unwrap();
                g = ng;
            }
        };
        crate::usb_kvm::debug(&format!("update {} bytes", update.len()));
        s.write_all(&update)?;
    }
}

/// Rectangles (x, y, w, h) covering the dirty tiles, merging neighbours in a row
/// into one rectangle; a full update is the whole picture as one rectangle.
fn rectangles(cols: usize, rows: usize, w: usize, h: usize, dirty: &[bool], full: bool) -> Vec<(usize, usize, usize, usize)> {
    // A full update is one rectangle for the whole picture: the vnc client's set_format
    // waits for exactly that, and stalls on one rectangle per row.
    if full {
        return if w > 0 && h > 0 { vec![(0, 0, w, h)] } else { Vec::new() };
    }
    let mut out = Vec::new();
    for row in 0..rows {
        let mut col = 0;
        while col < cols {
            if !(full || dirty[row * cols + col]) {
                col += 1;
                continue;
            }
            let start = col;
            while col < cols && (full || dirty[row * cols + col]) {
                col += 1;
            }
            let x = start * TILE;
            let y = row * TILE;
            let rw = ((col - start) * TILE).min(w.saturating_sub(x));
            let rh = TILE.min(h.saturating_sub(y));
            if rw > 0 && rh > 0 {
                out.push((x, y, rw, rh));
            }
        }
    }
    out
}

/// A FramebufferUpdate with one DesktopSize pseudo-rectangle (encoding -223, no pixels).
fn desktop_size(w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8, 0];
    out.extend_from_slice(&1u16.to_be_bytes());
    for v in [0usize, 0, w, h] {
        out.extend_from_slice(&(v as u16).to_be_bytes());
    }
    out.extend_from_slice(&(-223i32).to_be_bytes());
    out
}

/// The RGB565 pixels of each rectangle (taken while the picture is locked).
fn snapshot(decoder: &crate::usb_kvm_codec::Decoder, rects: &[(usize, usize, usize, usize)]) -> Vec<(usize, usize, usize, usize, Vec<u16>)> {
    rects
        .iter()
        .map(|&(x, y, w, h)| {
            let mut px = Vec::with_capacity(w * h);
            for py in y..y + h {
                for pxx in x..x + w {
                    px.push(decoder.pixel(pxx, py));
                }
            }
            (x, y, w, h, px)
        })
        .collect()
}

/// A FramebufferUpdate with Raw rectangles, in the fixed pixel format.
fn encode(rects: &[(usize, usize, usize, usize, Vec<u16>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0); // message type
    out.push(0); // pad
    out.extend_from_slice(&(rects.len() as u16).to_be_bytes());
    for (x, y, w, h, px) in rects {
        for v in [x, y, w, h] {
            out.extend_from_slice(&(*v as u16).to_be_bytes());
        }
        out.extend_from_slice(&0i32.to_be_bytes()); // encoding: Raw
        for &p in px {
            let rgba = rgb565_to_rgba(p);
            out.extend_from_slice(&[rgba[2], rgba[1], rgba[0], 0]);
        }
    }
    out
}

/// Keyboard state: which USB usages are down, and which implicit Shift presses
/// were added for a character that needs Shift (such as `!` or `A`).
#[derive(Default)]
pub struct KeyState {
    held: HashSet<u8>,
    pressed: HashMap<u32, (u8, Vec<u8>)>,
}

impl KeyState {
    /// The adapter inputs for one RFB key event.
    pub fn event(&mut self, keysym: u32, down: bool) -> Vec<Input> {
        let mut out = Vec::new();
        if let Some(usage) = modifier_usage(keysym) {
            if down {
                if self.held.insert(usage) {
                    out.push(self.key(usage, true));
                }
            } else if self.held.remove(&usage) {
                out.push(self.key(usage, false));
            }
            return out;
        }
        let Some((usage, shift)) = keysym_usage(keysym) else {
            return out;
        };
        if down {
            if self.pressed.contains_key(&keysym) {
                return out; // a repeat of a key already down
            }
            let mut implicit = Vec::new();
            if shift && !self.held.contains(&225) && !self.held.contains(&229) {
                self.held.insert(225);
                implicit.push(225);
                out.push(self.key(225, true));
            }
            if self.held.insert(usage) {
                out.push(self.key(usage, true));
            }
            self.pressed.insert(keysym, (usage, implicit));
        } else if let Some((usage, implicit)) = self.pressed.remove(&keysym) {
            if self.held.remove(&usage) {
                out.push(self.key(usage, false));
            }
            for s in implicit {
                if self.held.remove(&s) {
                    out.push(self.key(s, false));
                }
            }
        }
        out
    }

    /// Releases everything still down (the client went away).
    pub fn release_all(&mut self) -> Vec<Input> {
        let mut usages: Vec<u8> = self.held.drain().collect();
        usages.sort();
        self.pressed.clear();
        usages.into_iter().map(|u| self.key(u, false)).collect()
    }

    /// One press or release; `all_up` is true when no key is down after it.
    fn key(&self, usage: u8, down: bool) -> Input {
        Input::Key { usage, down, all_up: self.held.is_empty() }
    }
}

/// HID usage of a modifier keysym (left and right Shift, Control, Alt, Super).
fn modifier_usage(keysym: u32) -> Option<u8> {
    Some(match keysym {
        0xffe1 => 225, // Shift_L
        0xffe2 => 229, // Shift_R
        0xffe3 => 224, // Control_L
        0xffe4 => 228, // Control_R
        0xffe9 => 226, // Alt_L
        0xffea => 230, // Alt_R (AltGr on European layouts)
        0xffeb => 227, // Super_L
        0xffec => 231, // Super_R
        _ => return None,
    })
}

/// HID usage and whether Shift is needed, for an X keysym of the US layout.
/// Usages are from the USB HID Usage Tables.
pub fn keysym_usage(keysym: u32) -> Option<(u8, bool)> {
    let c = char::from_u32(keysym).filter(|_| keysym < 0x100);
    if let Some(c) = c {
        return char_usage(c);
    }
    Some(match keysym {
        0xff0d | 0xff0a => (40, false), // Return, Linefeed
        0xff1b => (41, false),          // Escape
        0xff08 => (42, false),          // BackSpace
        0xff09 => (43, false),          // Tab
        0xffff => (76, false),          // Delete
        0xff63 => (73, false),          // Insert
        0xff50 => (74, false),          // Home
        0xff57 => (77, false),          // End
        0xff55 => (75, false),          // Page Up
        0xff56 => (78, false),          // Page Down
        0xff53 => (79, false),          // Right
        0xff51 => (80, false),          // Left
        0xff54 => (81, false),          // Down
        0xff52 => (82, false),          // Up
        0xffe5 => (57, false),          // Caps Lock
        0xff14 => (71, false),          // Scroll Lock
        0xff13 => (72, false),          // Pause
        0xff61 => (70, false),          // Print Screen
        0xff7f => (83, false),          // Num Lock
        0xff67 => (101, false),         // Menu
        0xffbe..=0xffc9 => (58 + (keysym - 0xffbe) as u8, false), // F1..F12
        0xffb0 => (98, false),          // KP 0
        0xffb1..=0xffb9 => (89 + (keysym - 0xffb1) as u8, false), // KP 1..9
        0xff8d => (88, false),          // KP Enter
        0xffaa => (85, false),          // KP Multiply
        0xffab => (87, false),          // KP Add
        0xffad => (86, false),          // KP Subtract
        0xffae => (99, false),          // KP Decimal
        0xffaf => (84, false),          // KP Divide
        _ => return None,
    })
}

fn char_usage(c: char) -> Option<(u8, bool)> {
    Some(match c {
        'a'..='z' => (4 + (c as u8 - b'a'), false),
        'A'..='Z' => (4 + (c as u8 - b'A'), true),
        '1'..='9' => (30 + (c as u8 - b'1'), false),
        '0' => (39, false),
        ' ' => (44, false),
        '\n' | '\r' => (40, false), // Return (a paste of a newline)
        '\t' => (43, false),         // Tab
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_digits_and_symbols_use_the_us_layout() {
        assert_eq!(keysym_usage('a' as u32), Some((4, false)));
        assert_eq!(keysym_usage('A' as u32), Some((4, true)));
        assert_eq!(keysym_usage('z' as u32), Some((29, false)));
        assert_eq!(keysym_usage('1' as u32), Some((30, false)));
        assert_eq!(keysym_usage('0' as u32), Some((39, false)));
        assert_eq!(keysym_usage('!' as u32), Some((30, true)));
        assert_eq!(keysym_usage('/' as u32), Some((56, false)));
        assert_eq!(keysym_usage(0xff0d), Some((40, false)));
        assert_eq!(keysym_usage('\n' as u32), Some((40, false)));
        assert_eq!(keysym_usage(0xff09), Some((43, false)));
        assert_eq!(keysym_usage(0xffbe), Some((58, false)));
        assert_eq!(keysym_usage(0xffc9), Some((69, false)));
        assert_eq!(keysym_usage(0xffb1), Some((89, false)));
        assert_eq!(keysym_usage(0x1f600), None);
    }

    #[test]
    fn a_plain_key_is_one_press_and_one_release() {
        let mut k = KeyState::default();
        assert_eq!(k.event('a' as u32, true), vec![Input::Key { usage: 4, down: true, all_up: false }]);
        assert_eq!(k.event('a' as u32, false), vec![Input::Key { usage: 4, down: false, all_up: true }]);
    }

    #[test]
    fn a_shifted_character_presses_shift_around_it() {
        let mut k = KeyState::default();
        assert_eq!(
            k.event('!' as u32, true),
            vec![
                Input::Key { usage: 225, down: true, all_up: false },
                Input::Key { usage: 30, down: true, all_up: false },
            ]
        );
        assert_eq!(
            k.event('!' as u32, false),
            vec![
                Input::Key { usage: 30, down: false, all_up: false },
                Input::Key { usage: 225, down: false, all_up: true },
            ]
        );
    }

    #[test]
    fn a_held_shift_is_not_pressed_again() {
        let mut k = KeyState::default();
        k.event(0xffe1, true); // Shift_L from the client
        let out = k.event('A' as u32, true);
        assert_eq!(out, vec![Input::Key { usage: 4, down: true, all_up: false }]);
        k.event('A' as u32, false);
        assert_eq!(k.event(0xffe1, false), vec![Input::Key { usage: 225, down: false, all_up: true }]);
    }

    #[test]
    fn release_all_lets_go_of_what_is_down() {
        let mut k = KeyState::default();
        k.event(0xffe3, true); // Control_L
        k.event('x' as u32, true);
        let out = k.release_all();
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|i| matches!(i, Input::Key { down: false, .. })));
        assert!(matches!(out.last(), Some(Input::Key { all_up: true, .. })));
    }

    #[test]
    fn pointer_bits_become_adapter_buttons() {
        assert_eq!(pointer_buttons(1), 1); // left
        assert_eq!(pointer_buttons(2), 4); // middle (RFB 2) -> 4
        assert_eq!(pointer_buttons(4), 2); // right (RFB 4) -> 2
        assert_eq!(pointer_buttons(7), 7);
    }

    #[test]
    fn rectangles_merge_neighbours_and_clip_to_the_picture() {
        // 3 x 2 tiles, picture 40 x 20 (so the right column and bottom row are cut)
        let dirty = [true, true, false, false, false, true];
        let r = rectangles(3, 2, 40, 20, &dirty, false);
        assert_eq!(r, vec![(0, 0, 32, 16), (32, 16, 8, 4)]);
        let all = rectangles(3, 2, 40, 20, &[false; 6], true);
        assert_eq!(all, vec![(0, 0, 40, 20)]);
    }

    /// A change of picture size: the client gets a DesktopSize message, then the whole new picture.
    #[test]
    fn a_size_change_is_sent_as_desktop_size() {
        use std::io::{Read, Write};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared::new(32, 16));
        let (tx, _rx) = std::sync::mpsc::channel();
        let s2 = shared.clone();
        thread::spawn(move || accept_one(listener, s2, tx, (32, 16)));
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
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
        let name_len = u32::from_be_bytes([init[20], init[21], init[22], init[23]]) as usize;
        let mut name = vec![0u8; name_len];
        c.read_exact(&mut name).unwrap();

        // first full update
        c.write_all(&[3, 0, 0, 0, 0, 0, 0, 32, 0, 16]).unwrap();
        let mut hdr = [0u8; 4];
        c.read_exact(&mut hdr).unwrap();
        let mut rect = [0u8; 12];
        c.read_exact(&mut rect).unwrap();
        let mut px = vec![0u8; 32 * 16 * 4];
        c.read_exact(&mut px).unwrap();

        // the picture becomes 64 x 32; the next request gets the DesktopSize message
        shared.resize(64, 32);
        c.write_all(&[3, 1, 0, 0, 0, 0, 0, 64, 0, 32]).unwrap();
        let mut hdr = [0u8; 4];
        c.read_exact(&mut hdr).unwrap();
        assert_eq!(u16::from_be_bytes([hdr[2], hdr[3]]), 1);
        let mut rect = [0u8; 12];
        c.read_exact(&mut rect).unwrap();
        assert_eq!(u16::from_be_bytes([rect[4], rect[5]]), 64);
        assert_eq!(u16::from_be_bytes([rect[6], rect[7]]), 32);
        assert_eq!(i32::from_be_bytes([rect[8], rect[9], rect[10], rect[11]]), -223);

        // the client asks for the whole picture: 64 x 32 in one rectangle
        c.write_all(&[3, 0, 0, 0, 0, 0, 0, 64, 0, 32]).unwrap();
        let mut hdr = [0u8; 4];
        c.read_exact(&mut hdr).unwrap();
        let mut rect = [0u8; 12];
        c.read_exact(&mut rect).unwrap();
        assert_eq!(u16::from_be_bytes([rect[4], rect[5]]), 64);
        assert_eq!(u16::from_be_bytes([rect[6], rect[7]]), 32);
        let mut px = vec![0u8; 64 * 32 * 4];
        c.read_exact(&mut px).unwrap();
        drop(c);
    }

    /// The whole RFB exchange over loopback: handshake, a full update, an
    /// incremental update after a change, and a key and a pointer event out.
    #[test]
    fn serves_a_client_over_loopback() {
        use std::io::{Read, Write};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared::new(32, 16)); // 2 x 1 tiles
        let (tx, rx) = std::sync::mpsc::channel();
        let s2 = shared.clone();
        thread::spawn(move || accept_one(listener, s2, tx, (32, 16)));

        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut v = [0u8; 12];
        c.read_exact(&mut v).unwrap();
        assert_eq!(&v, b"RFB 003.008\n");
        c.write_all(b"RFB 003.008\n").unwrap();
        let mut sec = [0u8; 2];
        c.read_exact(&mut sec).unwrap();
        assert_eq!(sec, [1, 1]);
        c.write_all(&[1]).unwrap();
        let mut ok = [0u8; 4];
        c.read_exact(&mut ok).unwrap();
        assert_eq!(ok, [0, 0, 0, 0]);
        c.write_all(&[1]).unwrap(); // shared
        let mut init = [0u8; 24];
        c.read_exact(&mut init).unwrap();
        assert_eq!(u16::from_be_bytes([init[0], init[1]]), 32);
        assert_eq!(u16::from_be_bytes([init[2], init[3]]), 16);
        let name_len = u32::from_be_bytes([init[20], init[21], init[22], init[23]]) as usize;
        let mut name = vec![0u8; name_len];
        c.read_exact(&mut name).unwrap();
        assert_eq!(name, NAME.as_bytes());

        // full update request: two raw rectangles of one row, each 16 x 16 (the whole 32 x 16 picture in one merged rectangle)
        c.write_all(&[3, 0, 0, 0, 0, 0, 0, 32, 0, 16]).unwrap();
        let mut hdr = [0u8; 4];
        c.read_exact(&mut hdr).unwrap();
        assert_eq!(hdr[0], 0);
        let n = u16::from_be_bytes([hdr[2], hdr[3]]);
        assert_eq!(n, 1);
        let mut rect = [0u8; 12];
        c.read_exact(&mut rect).unwrap();
        assert_eq!(u16::from_be_bytes([rect[4], rect[5]]), 32);
        assert_eq!(u16::from_be_bytes([rect[6], rect[7]]), 16);
        let mut px = vec![0u8; 32 * 16 * 4];
        c.read_exact(&mut px).unwrap();
        assert_eq!(&px[0..4], &[0, 0, 0, 0]); // black

        // a tile changes; an incremental request gets just that tile
        {
            // the tile at column 1 turns white: three records first (the decoder
            // trusts a position only after a few good records), then the white one
            let mut g = shared.inner.lock().unwrap();
            let mut stream = Vec::new();
            for (addr, px) in [(0u16, 0x0001u16), (0, 0x0001), (0, 0x0001), (1, 0xffff)] {
                for w in [0x0841u16, addr].into_iter().chain(std::iter::repeat(px).take(256)) {
                    stream.extend_from_slice(&w.to_le_bytes());
                }
            }
            let touched = g.decoder.push(&stream);
            let cols = g.decoder.grid().0;
            for (col, row) in touched {
                g.dirty[row * cols + col] = true;
            }
        }
        shared.cond.notify_all();
        c.write_all(&[3, 1, 0, 0, 0, 0, 0, 32, 0, 16]).unwrap();
        let mut hdr = [0u8; 4];
        c.read_exact(&mut hdr).unwrap();
        assert_eq!(u16::from_be_bytes([hdr[2], hdr[3]]), 1);
        let mut rect = [0u8; 12];
        c.read_exact(&mut rect).unwrap();
        // the lead-in records also touch tile 0, so the update covers both tiles in one row
        assert_eq!(u16::from_be_bytes([rect[0], rect[1]]), 0);
        assert_eq!(u16::from_be_bytes([rect[4], rect[5]]), 32);
        let mut px = vec![0u8; 32 * 16 * 4];
        c.read_exact(&mut px).unwrap();
        assert_eq!(&px[64..68], &[248, 252, 248, 0]); // pixel (16, 0): 0xffff in BGRX
        assert_eq!(&px[0..4], &[8, 0, 0, 0]); // the lead-in colour at (0, 0): 0x0001 is blue 8

        // a key press (keysym 'a') and a pointer move reach the USB side
        c.write_all(&[4, 1, 0, 0, 0, 0, 0, 0x61]).unwrap();
        c.write_all(&[5, 0, 0, 3, 0, 4]).unwrap();
        let got: Vec<Input> = (0..2).map(|_| rx.recv_timeout(Duration::from_secs(2)).unwrap()).collect();
        assert_eq!(got[0], Input::Key { usage: 4, down: true, all_up: false });
        assert_eq!(got[1], Input::Mouse { buttons: 0, x: 3, y: 4, dz: 0 });
        drop(c);
    }
}
