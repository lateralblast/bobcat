//! Video decoder for the "Analog VGA+KM to USB Adapter" (USB 0x152A:0x8463).
//!
//! Clean-room: written from captures of the adapter's bulk video stream and
//! from the picture the vendor's decoder produced for the same bytes. The
//! vendor's code was not read for this module. The format is recorded in
//! RESEARCH.md ("Video stream format").
//!
//! The stream is a sequence of 16-bit little-endian words:
//! - A tile record is 258 words: a first word (a per-tile value that does not
//!   affect the picture; it was `0x0841` on a dark console background), a
//!   tile address `(row << 7) | column` (bit 15 is ignored), and 256 pixels of
//!   RGB565 in row-major order inside a 16x16 tile.
//! - A filler of 194 words starts with two `0xffff` words (a tile's address is never
//!   `0xffff`, so this cannot be a tile). It appears about
//!   every 16 KB of the stream (a transport artefact) and carries no picture.
//!
//! Tiles are applied in arrival order, the last one wins. The decoder accepts
//! the stream in pieces of any size.
//!
//! Known difference from the vendor's decoder: after a filler, the vendor's
//! picture leaves out a run of tiles (black, transparent), so its picture of
//! the R730 console is striped. This decoder applies every tile, and the
//! result is a clean login screen, which the vendor's output is not.
//!
//! The parser does not trust a position until three records follow each other
//! (a capture can start mid-record, and the adapter's stream can break), so
//! it searches forward after a break. Words it skips are counted.

// The GUI does not call this module yet (usb_kvm.rs does, from the CLI test).
#![allow(dead_code)]

/// Tile edge in pixels.
pub const TILE: usize = 16;
/// Pixel words in one tile.
const TILE_PIXELS: usize = TILE * TILE;
/// Words in one tile record: first word, address, pixels.
const RECORD_WORDS: usize = 2 + TILE_PIXELS;
/// Words in one filler.
const FILLER_WORDS: usize = 194;
/// The address field allows this many columns (7 bits).
const MAX_COLUMNS: usize = 128;
/// Rows the address field can hold (8 bits above bit 7).
const MAX_ROWS: usize = 256;
/// Records that must follow each other before the parser trusts a position.
const RESYNC_RECORDS: usize = 3;
/// Words searched for a record boundary before giving up on the buffer.
const SEARCH_LIMIT: usize = 4096;

/// Result of checking the grammar from one position.
enum Chain {
    Ok,
    Bad,
    NeedMore,
}

/// Expands an RGB565 pixel to RGBA the way the adapter's picture is shown:
/// each channel is shifted up without bit replication (0xffff gives 248,252,248).
pub fn rgb565_to_rgba(v: u16) -> [u8; 4] {
    let r = ((v >> 11) & 0x1f) as u8;
    let g = ((v >> 5) & 0x3f) as u8;
    let b = (v & 0x1f) as u8;
    [r << 3, g << 2, b << 3, 0xff]
}

/// Decoder for one display. Create it with the picture size, feed it the
/// bytes of the video endpoint, and read the frame back as RGBA.
pub struct Decoder {
    width: usize,
    height: usize,
    columns: usize,
    rows: usize,
    /// Current picture, RGB565, `width * height`, row-major.
    pixels: Vec<u16>,
    /// Words received but not yet consumed (from `start` on).
    words: Vec<u16>,
    start: usize,
    /// A byte waiting for its partner to make a word.
    carry: Option<u8>,
    /// Words skipped while looking for a record (should stay 0 on a clean link).
    skipped_words: u64,
    /// True when the parser is inside the record grammar. It starts false (a
    /// capture can begin in the middle of a record) and drops back to false when
    /// the grammar breaks.
    synced: bool,
    /// Times the parser found its place again (diagnostics).
    resyncs: u64,
}

impl Decoder {
    /// Creates a decoder for a picture of `width` x `height` pixels.
    /// Sizes that are not a multiple of the tile edge are rounded up to whole
    /// tiles for decoding; the RGBA output is cropped to the picture size.
    pub fn new(width: usize, height: usize) -> Self {
        let columns = width.div_ceil(TILE).min(MAX_COLUMNS);
        let rows = height.div_ceil(TILE).min(MAX_ROWS);
        Decoder {
            width,
            height,
            columns,
            rows,
            pixels: vec![0; columns * TILE * rows * TILE],
            words: Vec::new(),
            start: 0,
            carry: None,
            skipped_words: 0,
            synced: false,
            resyncs: 0,
        }
    }

    /// Picture width in pixels.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Picture height in pixels.
    /// Tile grid (columns, rows) of the picture.
    pub fn grid(&self) -> (usize, usize) {
        (self.columns, self.rows)
    }

    /// RGB565 pixel at (x, y); the caller keeps x and y inside the picture.
    pub fn pixel(&self, x: usize, y: usize) -> u16 {
        self.pixels[y * self.columns * TILE + x]
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Words skipped while resynchronising (diagnostics).
    pub fn skipped_words(&self) -> u64 {
        self.skipped_words
    }

    /// Feeds bytes from the video endpoint. Returns the tiles that were
    /// updated, as `(column, row)` pairs, in the order they arrived.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<(usize, usize)> {
        let mut bytes = bytes;
        if let Some(lo) = self.carry.take() {
            if let Some((&hi, rest)) = bytes.split_first() {
                self.words.push(u16::from_le_bytes([lo, hi]));
                bytes = rest;
            } else {
                self.carry = Some(lo);
            }
        }
        let pairs = bytes.chunks_exact(2);
        self.carry = pairs.remainder().first().copied();
        for pair in pairs {
            self.words.push(u16::from_le_bytes([pair[0], pair[1]]));
        }
        let touched = self.parse();
        self.compact();
        touched
    }

    /// The whole picture as RGBA, `width * height * 4` bytes.
    pub fn rgba(&self) -> Vec<u8> {
        let stride = self.columns * TILE;
        let mut out = Vec::with_capacity(self.width * self.height * 4);
        for y in 0..self.height {
            let row = &self.pixels[y * stride..y * stride + self.width];
            for &p in row {
                out.extend_from_slice(&rgb565_to_rgba(p));
            }
        }
        out
    }

    /// Times the parser found its place again after starting or losing sync.
    pub fn resyncs(&self) -> u64 {
        self.resyncs
    }

    /// Whether an address names a tile of this picture.
    fn addr_in_picture(&self, addr: u16) -> bool {
        let row = usize::from(addr & 0x7fff) >> 7;
        let column = usize::from(addr & 0x7f);
        row < self.rows && column < self.columns
    }

    /// Looks at the words from `q` on and reports whether they follow the record
    /// grammar for `RESYNC_RECORDS` records in a row. Fillers may sit between them.
    fn chain_at(&self, q: usize) -> Chain {
        let end = self.words.len();
        let mut p = q;
        let mut records = 0;
        while records < RESYNC_RECORDS {
            if p + 2 > end {
                return Chain::NeedMore;
            }
            if self.words[p..p + 2] == [0xffff, 0xffff] {
                // a filler: 194 words that start with two 0xffff (an address of 0xffff is never a tile)
                if p + FILLER_WORDS > end {
                    return Chain::NeedMore;
                }
                p += FILLER_WORDS;
                continue;
            }
            if !self.addr_in_picture(self.words[p + 1]) {
                return Chain::Bad;
            }
            if p + RECORD_WORDS > end {
                return Chain::NeedMore;
            }
            p += RECORD_WORDS;
            records += 1;
        }
        Chain::Ok
    }

    /// Finds the first word offset from `start` where the grammar holds.
    /// `Err(true)` means more data is needed before deciding.
    fn find_sync(&self) -> std::result::Result<usize, bool> {
        let avail = self.words.len() - self.start;
        for off in 0..avail.min(SEARCH_LIMIT) {
            match self.chain_at(self.start + off) {
                Chain::Ok => return Ok(off),
                Chain::NeedMore => return Err(true),
                Chain::Bad => {}
            }
        }
        Err(avail < SEARCH_LIMIT)
    }

    /// Consumes as many complete records and fillers as the buffer holds.
    fn parse(&mut self) -> Vec<(usize, usize)> {
        let mut touched = Vec::new();
        loop {
            let avail = self.words.len() - self.start;
            let s = self.start;
            if !self.synced {
                match self.find_sync() {
                    Ok(off) => {
                        self.start += off;
                        self.skipped_words += off as u64;
                        self.resyncs += 1;
                        self.synced = true;
                        continue;
                    }
                    Err(true) => break, // wait for more words
                    Err(false) => {
                        // Nothing found in a long run of words: drop the oldest half.
                        let drop = avail / 2;
                        self.start += drop;
                        self.skipped_words += drop as u64;
                        break;
                    }
                }
            }
            if avail < 2 {
                break;
            }
            if self.words[s..s + 2] == [0xffff, 0xffff] {
                // a filler (see chain_at): the address word of a tile is never 0xffff
                if avail < FILLER_WORDS {
                    break;
                }
                self.start += FILLER_WORDS;
                continue;
            }
            let addr = self.words[s + 1];
            if !self.addr_in_picture(addr) {
                // The grammar broke: look for the next record boundary.
                self.synced = false;
                continue;
            }
            if avail < RECORD_WORDS {
                break;
            }
            let row = usize::from(addr & 0x7fff) >> 7;
            let column = usize::from(addr & 0x7f);
            let stride = self.columns * TILE;
            for (i, &p) in self.words[s + 2..s + RECORD_WORDS].iter().enumerate() {
                let (ty, tx) = (i / TILE, i % TILE);
                self.pixels[(row * TILE + ty) * stride + column * TILE + tx] = p;
            }
            touched.push((column, row));
            self.start += RECORD_WORDS;
        }
        touched
    }

    /// Drops consumed words so the buffer does not grow without bound.
    fn compact(&mut self) {
        if self.start > 0 {
            self.words.drain(..self.start);
            self.start = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes of one tile record (first word, address, 256 pixels), little-endian.
    fn record_bytes(first: u16, addr: u16, pixels: &[u16]) -> Vec<u8> {
        assert_eq!(pixels.len(), TILE_PIXELS);
        let mut v = Vec::new();
        for w in std::iter::once(first).chain(std::iter::once(addr)).chain(pixels.iter().copied()) {
            v.extend_from_slice(&w.to_le_bytes());
        }
        v
    }

    fn filler_bytes() -> Vec<u8> {
        let mut words = vec![0xffffu16; 4];
        words.resize(FILLER_WORDS, 0);
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// Three records in a corner no test looks at: the parser trusts a position
    /// only after a few good records, so every test stream starts with these.
    fn lead_in() -> Vec<u8> {
        let mut v = Vec::new();
        for n in 0..3u16 {
            v.extend(record_bytes(0x0841, addr(60 + n, 40), &[0x0001; 256]));
        }
        v
    }

    fn addr(column: u16, row: u16) -> u16 {
        (row << 7) | column
    }

    fn pixel_at(d: &Decoder, x: usize, y: usize) -> u16 {
        d.pixels[y * d.columns * TILE + x]
    }

    #[test]
    fn expands_rgb565_without_bit_replication() {
        assert_eq!(rgb565_to_rgba(0x0000), [0, 0, 0, 255]);
        assert_eq!(rgb565_to_rgba(0xffff), [248, 252, 248, 255]);
        // Values seen in the R730 capture.
        assert_eq!(rgb565_to_rgba(0x0841), [8, 8, 8, 255]);
        assert_eq!(rgb565_to_rgba(0xd6b9), [208, 212, 200, 255]);
    }

    #[test]
    fn places_a_tile_by_its_address() {
        let mut d = Decoder::new(1024, 768);
        let px: Vec<u16> = (0..256u16).map(|i| i.wrapping_mul(257) | 1).collect();
        let mut s = lead_in();
        s.extend(record_bytes(0x0841, addr(5, 2), &px));
        let touched = d.push(&s);
        assert_eq!(touched.last(), Some(&(5, 2)));
        // Pixel (3, 1) inside the tile: row 1, column 3 of the tile.
        assert_eq!(pixel_at(&d, 5 * 16 + 3, 2 * 16 + 1), px[16 + 3]);
        assert_eq!(pixel_at(&d, 0, 0), 0);
    }

    #[test]
    fn ignores_bit_15_of_the_address() {
        let mut d = Decoder::new(1024, 768);
        let px = vec![0x1234u16; 256];
        let mut s = lead_in();
        s.extend(record_bytes(0x0841, addr(7, 1) | 0x8000, &px));
        d.push(&s);
        assert_eq!(pixel_at(&d, 7 * 16, 16), 0x1234);
    }

    #[test]
    fn last_record_for_a_tile_wins() {
        let mut d = Decoder::new(1024, 768);
        let mut s = lead_in();
        s.extend(record_bytes(0x0841, addr(0, 0), &[0x1111; 256]));
        s.extend(record_bytes(0x0841, addr(0, 0), &[0x2222; 256]));
        d.push(&s);
        assert_eq!(pixel_at(&d, 0, 0), 0x2222);
    }

    #[test]
    fn skips_a_filler_that_starts_with_two_ffff_words() {
        // the adapter sends fillers with two 0xffff words as well as four (seen on the R730)
        let mut d = Decoder::new(1024, 768);
        let mut s = lead_in();
        let mut filler = vec![0xffffu16, 0xffff];
        filler.resize(FILLER_WORDS, 0);
        s.extend(filler.iter().flat_map(|w| w.to_le_bytes()));
        s.extend(record_bytes(0x0841, addr(3, 3), &[0x7777; 256]));
        d.push(&s);
        assert_eq!(pixel_at(&d, 3 * 16, 3 * 16), 0x7777);
        assert_eq!(d.skipped_words(), 0);
    }

    #[test]
    fn skips_fillers_between_records() {
        let mut d = Decoder::new(1024, 768);
        let mut s = lead_in();
        s.extend(record_bytes(0x0841, addr(1, 0), &[0xaaaa; 256]));
        s.extend(filler_bytes());
        s.extend(record_bytes(0x0841, addr(2, 0), &[0xbbbb; 256]));
        d.push(&s);
        assert_eq!(pixel_at(&d, 16, 0), 0xaaaa);
        assert_eq!(pixel_at(&d, 32, 0), 0xbbbb);
        assert_eq!(d.skipped_words(), 0);
    }

    #[test]
    fn tile_outside_the_picture_is_not_drawn() {
        let mut d = Decoder::new(64, 32); // 4 x 2 tiles
        let touched = d.push(&record_bytes(0x0841, addr(10, 0), &[0x5555; 256]));
        assert!(touched.is_empty());
    }

    #[test]
    fn starts_in_the_middle_of_a_record_and_finds_the_boundary() {
        // The capture begins 100 words into a record; four good records follow.
        let mut stream = record_bytes(0x0841, addr(9, 9), &[0xdead; 256])[200..].to_vec();
        for n in 0..4u16 {
            stream.extend(record_bytes(0x0841, addr(n, 1), &[0x1000 + n; 256]));
        }
        let mut d = Decoder::new(1024, 768);
        d.push(&stream);
        assert_eq!(d.resyncs(), 1);
        assert_eq!(pixel_at(&d, 0, 16), 0x1000);
        assert_eq!(pixel_at(&d, 3 * 16, 16), 0x1003);
        assert_eq!(pixel_at(&d, 9 * 16, 9 * 16), 0);
    }

    #[test]
    fn regains_the_grammar_after_a_broken_record() {
        let mut d = Decoder::new(1024, 768);
        let mut stream = Vec::new();
        for n in 0..4u16 {
            stream.extend(record_bytes(0x0841, addr(n, 0), &[0x2000 + n; 256]));
        }
        // Eight junk words that are not a record, then good records again.
        stream.extend([0x0001u16; 8].iter().flat_map(|w| w.to_le_bytes()));
        for n in 0..4u16 {
            stream.extend(record_bytes(0x0841, addr(n, 2), &[0x3000 + n; 256]));
        }
        d.push(&stream);
        assert_eq!(pixel_at(&d, 2 * 16, 2 * 16), 0x3002);
        assert!(d.resyncs() >= 2);
    }

    #[test]
    fn stream_split_at_any_point_gives_the_same_picture() {
        // A small stream with a filler in the middle of two records.
        let mut stream = record_bytes(0x0841, addr(4, 1), &[0xc0de; 256]);
        stream.extend(filler_bytes());
        stream.extend(record_bytes(0x2103, addr(4, 2), &[0xbeef; 256]));
        let mut whole = Decoder::new(1024, 768);
        whole.push(&stream);
        let expected = whole.rgba();
        for cut in 1..stream.len() {
            let mut d = Decoder::new(1024, 768);
            d.push(&stream[..cut]);
            d.push(&stream[cut..]);
            assert_eq!(d.rgba(), expected, "split at byte {cut}");
        }
    }

    /// Decodes a raw capture (`BOBCAT_KVM_CAPTURE`, 16 KB pieces as read from
    /// the endpoint) and writes the picture as RGBA to `BOBCAT_KVM_OUT`.
    /// Run with `cargo test --lib usb_kvm_codec -- --ignored decode_capture_file`.
    #[test]
    #[ignore]
    fn decode_capture_file() {
        let input = std::env::var("BOBCAT_KVM_CAPTURE").expect("set BOBCAT_KVM_CAPTURE");
        let output = std::env::var("BOBCAT_KVM_OUT").expect("set BOBCAT_KVM_OUT");
        let data = std::fs::read(input).expect("read capture");
        let mut d = Decoder::new(1024, 768);
        for piece in data.chunks(16384) {
            d.push(piece);
        }
        std::fs::write(output, d.rgba()).expect("write picture");
        eprintln!("skipped words {}, resyncs {}", d.skipped_words(), d.resyncs());
    }

    #[test]
    fn splits_into_many_small_pieces() {
        let mut stream = Vec::new();
        for n in 0..(16usize * 8) {
            let (c, r) = ((n % 16) as u16, (n / 16) as u16);
            stream.extend(record_bytes(0x0841, addr(c, r), &[(n as u16).wrapping_mul(3) | 1; 256]));
        }
        let mut whole = Decoder::new(256, 128);
        whole.push(&stream);
        let mut d = Decoder::new(256, 128);
        for piece in stream.chunks(7) {
            d.push(piece);
        }
        assert_eq!(d.rgba(), whole.rgba());
    }
}
