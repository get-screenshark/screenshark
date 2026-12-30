//! Animated GIF export: colour histogram, median-cut palette and the encoder.

use std::collections::HashMap;

/// A borrowed 8-bit BGRA image with a top-left origin.
#[derive(Debug, Clone, Copy)]
pub struct BgraFrame<'a> {
    /// At least `bytes_per_row × (height − 1) + 4 × width` bytes.
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
    /// Bytes per row (may exceed `4 × width`).
    pub bytes_per_row: usize,
}

impl BgraFrame<'_> {
    /// Whether every pixel lies inside `data`: rows at least `4 × width` bytes apart and
    /// enough bytes for the last row. [`rgb`](Self::rgb) panics on frames that aren't.
    pub fn is_valid(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return true;
        }
        let Some(row) = self.width.checked_mul(4) else {
            return false;
        };
        self.bytes_per_row >= row
            && self
                .bytes_per_row
                .checked_mul(self.height - 1)
                .and_then(|n| n.checked_add(row))
                .is_some_and(|n| self.data.len() >= n)
    }

    /// `(r, g, b)` of the pixel at `(x, y)`.
    pub fn rgb(&self, x: usize, y: usize) -> (u8, u8, u8) {
        let o = y * self.bytes_per_row + x * 4;
        (self.data[o + 2], self.data[o + 1], self.data[o])
    }
}

/// An RGB palette colour.
pub type Rgb = [u8; 3];

/// Number of 15-bit colour keys.
pub const HISTOGRAM_SIZE: usize = 1 << 15;

/// The 15-bit histogram key of a colour.
pub fn colour_key(r: u8, g: u8, b: u8) -> u16 {
    (u16::from(r >> 3) << 10) | (u16::from(g >> 3) << 5) | u16::from(b >> 3)
}

/// Colour counts over 15-bit keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Histogram {
    counts: Vec<u32>,
}

impl Default for Histogram {
    fn default() -> Self {
        Self::new()
    }
}

impl Histogram {
    /// An empty histogram.
    pub fn new() -> Self {
        Self {
            counts: vec![0; HISTOGRAM_SIZE],
        }
    }

    /// Counts every second pixel of every second row.
    pub fn accumulate(&mut self, frame: &BgraFrame) {
        for y in (0..frame.height).step_by(2) {
            for x in (0..frame.width).step_by(2) {
                let (r, g, b) = frame.rgb(x, y);
                let c = &mut self.counts[usize::from(colour_key(r, g, b))];
                *c = c.wrapping_add(1);
            }
        }
    }

    /// All counters, indexed by key.
    pub fn counts(&self) -> &[u32] {
        &self.counts
    }

    /// Mutable access to the counters (e.g. to load a stored histogram).
    pub fn counts_mut(&mut self) -> &mut [u32] {
        &mut self.counts
    }

    /// `(key, count)` for every non-zero counter, in key order.
    pub fn nonzero(&self) -> Vec<(u16, u32)> {
        self.counts
            .iter()
            .enumerate()
            .filter(|(_, c)| **c > 0)
            .map(|(k, c)| (k as u16, *c))
            .collect()
    }
}

/// Most colours a palette holds (index 255 is reserved for transparency).
pub const MAX_PALETTE_COLOURS: usize = 255;

fn channel(key: u16, c: usize) -> u32 {
    u32::from((key >> (10 - 5 * c)) & 31)
}

/// Median-cut palette of up to 255 colours.
pub fn median_cut_palette(histogram: &Histogram) -> Vec<Rgb> {
    let entries = histogram.nonzero();
    if entries.is_empty() {
        return vec![[0, 0, 0]];
    }
    let mut boxes: Vec<Vec<(u16, u32)>> = vec![entries];
    while boxes.len() < MAX_PALETTE_COLOURS {
        let mut best: Option<(usize, usize, u64)> = None;
        let mut best_score = 0.0_f64;
        for (bi, entries) in boxes.iter().enumerate() {
            if entries.len() <= 1 {
                continue;
            }
            let mut lo = [u32::MAX; 3];
            let mut hi = [0u32; 3];
            let mut total = 0u64;
            for &(key, count) in entries {
                for c in 0..3 {
                    let v = channel(key, c);
                    lo[c] = lo[c].min(v);
                    hi[c] = hi[c].max(v);
                }
                total += u64::from(count);
            }
            let ranges = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
            let mut c = 0;
            for k in 1..3 {
                if ranges[k] > ranges[c] {
                    c = k;
                }
            }
            let score = f64::from(ranges[c]) * (total as f64).sqrt();
            if score > best_score {
                best_score = score;
                best = Some((bi, c, total));
            }
        }
        let Some((bi, c, total)) = best else { break };

        let entries = &mut boxes[bi];
        entries.sort_by_key(|&(key, _)| channel(key, c));
        let n = entries.len();
        let half = total / 2;
        let mut acc = 0u64;
        let mut split = 1;
        for (i, &(_, count)) in entries.iter().enumerate() {
            acc += u64::from(count);
            if acc >= half {
                split = (i + 1).min(n - 1).max(1);
                break;
            }
        }
        let rest = entries.split_off(split);
        boxes.push(rest);
    }

    boxes
        .iter()
        .map(|entries| {
            let weight: u64 = entries.iter().map(|&(_, w)| u64::from(w)).sum();
            let mut colour = [0u8; 3];
            for (c, out) in colour.iter_mut().enumerate() {
                let sum: u64 = entries
                    .iter()
                    .map(|&(key, w)| u64::from(channel(key, c)) * u64::from(w))
                    .sum();
                let avg = sum as f64 / weight.max(1) as f64 * (255.0 / 31.0);
                *out = avg.round() as u8;
            }
            colour
        })
        .collect()
}

/// Palette index meaning "unchanged from the previous frame".
pub const TRANSPARENT_INDEX: u8 = 255;

const CACHE_SLOTS: usize = 1 << 18;
const EMPTY_SLOT: u16 = u16::MAX;

/// Streams frames into an animated GIF.
#[derive(Debug, Clone)]
pub struct GifEncoder {
    width: usize,
    height: usize,
    palette: Vec<Rgb>,
    dither: bool,
    cache: Vec<u16>,
    previous: Option<Vec<u8>>,
    elapsed: f64,
    written: i64,
    out: Vec<u8>,
}

fn push_u16(out: &mut Vec<u8>, v: usize) {
    out.extend_from_slice(&(v as u16).to_le_bytes());
}

impl GifEncoder {
    /// Writes the header, global colour table and (if `loops`) the looping extension.
    pub fn new(width: usize, height: usize, palette: &[Rgb], loops: bool, dither: bool) -> Self {
        let mut out = Vec::new();
        out.extend_from_slice(b"GIF89a");
        push_u16(&mut out, width);
        push_u16(&mut out, height);
        out.extend_from_slice(&[0xF7, 0x00, 0x00]);
        for i in 0..256 {
            out.extend_from_slice(palette.get(i).unwrap_or(&[0, 0, 0]));
        }
        if loops {
            out.extend_from_slice(&[0x21, 0xFF, 0x0B]);
            out.extend_from_slice(b"NETSCAPE2.0");
            out.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
        }
        Self {
            width,
            height,
            palette: palette.to_vec(),
            dither,
            cache: vec![EMPTY_SLOT; CACHE_SLOTS],
            previous: None,
            elapsed: 0.0,
            written: 0,
            out,
        }
    }

    /// Nearest palette index, decided once per coarse colour slot.
    pub fn nearest(&mut self, r: u8, g: u8, b: u8) -> u8 {
        let slot = (usize::from(r >> 2) << 12) | (usize::from(g >> 2) << 6) | usize::from(b >> 2);
        if self.cache[slot] != EMPTY_SLOT {
            return self.cache[slot] as u8;
        }
        let mut best = 0usize;
        let mut best_d = i64::MAX;
        for (i, p) in self.palette.iter().enumerate() {
            let dr = i64::from(r) - i64::from(p[0]);
            let dg = i64::from(g) - i64::from(p[1]);
            let db = i64::from(b) - i64::from(p[2]);
            let d = 2 * dr * dr + 4 * dg * dg + 3 * db * db;
            if d < best_d {
                best_d = d;
                best = i;
            }
        }
        self.cache[slot] = best as u16;
        best as u8
    }

    /// Palette indices for a frame, row-major.
    pub fn quantize(&mut self, frame: &BgraFrame) -> Vec<u8> {
        let (w, h) = (self.width, self.height);
        let mut indices = Vec::with_capacity(w * h);
        if !self.dither {
            for y in 0..h {
                for x in 0..w {
                    let (r, g, b) = frame.rgb(x, y);
                    indices.push(self.nearest(r, g, b));
                }
            }
            return indices;
        }
        let mut cur = vec![[0i32; 3]; w + 2];
        let mut next = vec![[0i32; 3]; w + 2];
        for y in 0..h {
            for x in 0..w {
                let (pr, pg, pb) = frame.rgb(x, y);
                let e = cur[x + 1];
                let adj = |v: u8, e: i32| (i32::from(v) + e / 4).clamp(0, 255);
                let (r, g, b) = (adj(pr, e[0]), adj(pg, e[1]), adj(pb, e[2]));
                let i = self.nearest(r as u8, g as u8, b as u8);
                let p = self
                    .palette
                    .get(usize::from(i))
                    .copied()
                    .unwrap_or([0, 0, 0]);
                let err = [
                    r - i32::from(p[0]),
                    g - i32::from(p[1]),
                    b - i32::from(p[2]),
                ];
                for c in 0..3 {
                    cur[x + 2][c] = cur[x + 2][c].wrapping_add(err[c].wrapping_mul(2));
                    next[x][c] = next[x][c].wrapping_add(err[c]);
                    next[x + 1][c] = next[x + 1][c].wrapping_add(err[c]);
                }
                indices.push(i);
            }
            std::mem::swap(&mut cur, &mut next);
            next.iter_mut().for_each(|e| *e = [0; 3]);
        }
        indices
    }

    /// Appends one frame shown for `duration` seconds.
    pub fn add_frame(&mut self, frame: &BgraFrame, duration: f64) {
        let (w, h) = (self.width, self.height);
        let indices = self.quantize(frame);
        let mut shown = indices.clone();
        let (x0, y0, x1, y1, transparency) = match &self.previous {
            Some(prev) => {
                let mut bbox: Option<(usize, usize, usize, usize)> = None;
                for y in 0..h {
                    for x in 0..w {
                        let i = y * w + x;
                        if indices[i] == prev[i] {
                            shown[i] = TRANSPARENT_INDEX;
                        } else {
                            bbox = Some(match bbox {
                                None => (x, y, x, y),
                                Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x), d.max(y)),
                            });
                        }
                    }
                }
                let (a, b, c, d) = bbox.unwrap_or((0, 0, 0, 0));
                (a, b, c, d, true)
            }
            None => (0, 0, w.saturating_sub(1), h.saturating_sub(1), false),
        };
        self.previous = Some(indices);

        self.elapsed += duration * 100.0;
        let delay = (self.elapsed.round() as i64 - self.written).max(1);
        self.written += delay;

        let out = &mut self.out;
        out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x04 | u8::from(transparency)]);
        push_u16(out, delay as usize);
        out.extend_from_slice(&[0xFF, 0x00]);

        out.push(0x2C);
        push_u16(out, x0);
        push_u16(out, y0);
        push_u16(out, x1 - x0 + 1);
        push_u16(out, y1 - y0 + 1);
        out.push(0x00);

        let mut region = Vec::with_capacity((x1 - x0 + 1) * (y1 - y0 + 1));
        if w > 0 && h > 0 {
            for y in y0..=y1 {
                region.extend_from_slice(&shown[y * w + x0..=y * w + x1]);
            }
        }
        out.push(0x08);
        for block in lzw_encode(&region).chunks(255) {
            out.push(block.len() as u8);
            out.extend_from_slice(block);
        }
        out.push(0x00);
    }

    /// Appends the trailer and returns the file.
    pub fn finish(mut self) -> Vec<u8> {
        self.out.push(0x3B);
        self.out
    }
}

/// GIF LZW compression of 8-bit indices, codes packed LSB first.
pub fn lzw_encode(pixels: &[u8]) -> Vec<u8> {
    const CLEAR: u32 = 256;
    const END: u32 = 257;
    const FIRST_FREE: u32 = 258;
    const MAX_CODES: u32 = 4096;

    struct Bits {
        out: Vec<u8>,
        acc: u32,
        n: u32,
        size: u32,
    }
    impl Bits {
        fn emit(&mut self, code: u32) {
            self.acc |= code << self.n;
            self.n += self.size;
            while self.n >= 8 {
                self.out.push(self.acc as u8);
                self.acc >>= 8;
                self.n -= 8;
            }
        }
        fn flush(&mut self) {
            if self.n > 0 {
                self.out.push(self.acc as u8);
                self.acc = 0;
                self.n = 0;
            }
        }
    }

    let mut bits = Bits {
        out: Vec::new(),
        acc: 0,
        n: 0,
        size: 9,
    };
    bits.emit(CLEAR);
    let Some((&first, rest)) = pixels.split_first() else {
        bits.emit(END);
        bits.flush();
        return bits.out;
    };
    let mut table: HashMap<u32, u32> = HashMap::new();
    let mut next = FIRST_FREE;
    let mut prefix = u32::from(first);
    for &p in rest {
        let key = (prefix << 8) | u32::from(p);
        if let Some(&code) = table.get(&key) {
            prefix = code;
            continue;
        }
        bits.emit(prefix);
        if next < MAX_CODES {
            table.insert(key, next);
            next += 1;
            if next > (1 << bits.size) && bits.size < 12 {
                bits.size += 1;
            }
        } else {
            bits.emit(CLEAR);
            table.clear();
            next = FIRST_FREE;
            bits.size = 9;
        }
        prefix = u32::from(p);
    }
    bits.emit(prefix);
    bits.emit(END);
    bits.flush();
    bits.out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(data: &[u8], width: usize, height: usize, bytes_per_row: usize) -> BgraFrame<'_> {
        BgraFrame {
            data,
            width,
            height,
            bytes_per_row,
        }
    }

    #[test]
    fn frame_validity() {
        let data = [0u8; 40];
        // 3×2 with padded rows: 16 bytes for the first row, 12 for the last.
        assert!(frame(&data[..28], 3, 2, 16).is_valid());
        assert!(!frame(&data[..27], 3, 2, 16).is_valid());
        // Rows closer together than a row of pixels.
        assert!(!frame(&data, 3, 2, 8).is_valid());
        // Empty frames have no pixels to read.
        assert!(frame(&[], 0, 5, 0).is_valid());
        assert!(!frame(&data, usize::MAX, 1, usize::MAX).is_valid());
    }
}
