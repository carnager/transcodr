//! Native DVD subpicture (VobSub, dvd_subtitle) decoding: .idx header parsing, SPU
//! control sequences and interlaced 2-bit RLE.

use super::bitmap::Rgba;

#[derive(Clone, Debug, Default)]
pub struct IdxHeader {
    /// None if the stream carries no palette (e.g. a bare .vob; DVDs keep it in the IFO).
    pub palette: Option<[[u8; 3]; 16]>,
    pub size: Option<(u32, u32)>,
}

/// Parse the `.idx`-style text stored as codec extradata (`size: 720x576`, `palette: rrggbb, ...`).
pub fn parse_idx_header(text: &str) -> IdxHeader {
    let mut h = IdxHeader::default();
    for line in text.lines() {
        let line = line.trim();
        let Some((key, val)) = line.split_once(':') else { continue };
        match key.trim().to_ascii_lowercase().as_str() {
            "palette" => {
                let cols: Vec<[u8; 3]> = val
                    .split(',')
                    .filter_map(|s| {
                        let s = s.trim();
                        let v = u32::from_str_radix(s, 16).ok()?;
                        (s.len() <= 6).then_some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
                    })
                    .collect();
                if !cols.is_empty() {
                    let mut p = [[0u8; 3]; 16];
                    for (i, c) in cols.into_iter().take(16).enumerate() {
                        p[i] = c;
                    }
                    h.palette = Some(p);
                }
            }
            "size" => {
                if let Some((w, hh)) = val.trim().split_once('x')
                    && let (Ok(w), Ok(hh)) = (w.trim().parse(), hh.trim().parse()) {
                        h.size = Some((w, hh));
                    }
            }
            _ => {}
        }
    }
    h
}

#[derive(Debug)]
pub struct Spu {
    /// Offsets relative to the packet PTS.
    pub start_ms: Option<i64>,
    pub stop_ms: Option<i64>,
    /// Cue bitmap; None if the packet shows nothing.
    pub img: Option<Rgba>,
}

#[inline]
fn be16(b: &[u8], i: usize) -> Option<usize> {
    Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]) as usize)
}

/// Total SPU length from its header (for reassembling fragmented packets).
pub fn spu_len(buf: &[u8]) -> Option<usize> {
    be16(buf, 0).filter(|&n| n >= 4)
}

/// Decode one complete SPU packet.
pub fn decode_spu(buf: &[u8], palette: Option<&[[u8; 3]; 16]>) -> Option<Spu> {
    let size = spu_len(buf)?.min(buf.len());
    let buf = &buf[..size];
    let mut cmd_pos = be16(buf, 2)?;
    let (mut start, mut stop) = (None, None);
    let (mut colormap, mut alpha) = ([0u8; 4], [0u8; 4]);
    let (mut x1, mut x2, mut y1, mut y2) = (0usize, 0usize, 0usize, 0usize);
    let (mut off1, mut off2) = (None, None);
    let mut have_coords = false;
    let mut guard = 0;

    while cmd_pos + 4 <= buf.len() && guard < 64 {
        guard += 1;
        let date = be16(buf, cmd_pos)? as i64;
        let next = be16(buf, cmd_pos + 2)?;
        let ms = (date << 10) / 90;
        let mut pos = cmd_pos + 4;
        while pos < buf.len() {
            let cmd = buf[pos];
            pos += 1;
            match cmd {
                0x00 | 0x01 => start = Some(ms),
                0x02 => stop = Some(ms),
                0x03 if pos + 2 <= buf.len() => {
                    colormap = [buf[pos + 1] & 0xF, buf[pos + 1] >> 4, buf[pos] & 0xF, buf[pos] >> 4];
                    pos += 2;
                }
                0x04 if pos + 2 <= buf.len() => {
                    alpha = [buf[pos + 1] & 0xF, buf[pos + 1] >> 4, buf[pos] & 0xF, buf[pos] >> 4];
                    pos += 2;
                }
                0x05 if pos + 6 <= buf.len() => {
                    let b = &buf[pos..pos + 6];
                    x1 = ((b[0] as usize) << 4) | (b[1] as usize >> 4);
                    x2 = (((b[1] & 0xF) as usize) << 8) | b[2] as usize;
                    y1 = ((b[3] as usize) << 4) | (b[4] as usize >> 4);
                    y2 = (((b[4] & 0xF) as usize) << 8) | b[5] as usize;
                    have_coords = true;
                    pos += 6;
                }
                0x06 if pos + 4 <= buf.len() => {
                    off1 = be16(buf, pos);
                    off2 = be16(buf, pos + 2);
                    pos += 4;
                }
                0x07 => {
                    // Change colour/contrast: length-prefixed, skip it.
                    let Some(n) = be16(buf, pos) else { break };
                    pos += n.max(2);
                }
                _ => break, // 0xFF end of sequence, or unknown
            }
        }
        if next <= cmd_pos {
            break;
        }
        cmd_pos = next;
    }

    let mut spu = Spu { start_ms: start, stop_ms: stop, img: None };
    if start.is_none() || !have_coords || x2 < x1 || y2 < y1 {
        return Some(spu);
    }
    let (w, h) = (x2 - x1 + 1, y2 - y1 + 1);
    let (Some(o1), Some(o2)) = (off1, off2) else { return Some(spu) };
    if w > 4096 || h > 4096 {
        return Some(spu);
    }
    let mut idx = vec![0u8; w * h];
    decode_field(buf, o1, w, h, 0, &mut idx);
    decode_field(buf, o2, w, h, 1, &mut idx);

    let lut = match palette {
        Some(p) => std::array::from_fn(|i| {
            let c = p[colormap[i] as usize];
            [c[0], c[1], c[2], alpha[i] * 17]
        }),
        None => guess_lut(&colormap, &alpha),
    };
    let mut img = Rgba::new(w, h);
    let mut any = false;
    for (i, &v) in idx.iter().enumerate() {
        let px = lut[v as usize];
        any |= px[3] != 0;
        img.px[i * 4..i * 4 + 4].copy_from_slice(&px);
    }
    if any {
        spu.img = Some(img);
    }
    Some(spu)
}

/// Without a palette, give each distinct visible colour its own grey level (darkest for
/// the lowest index, like ffmpeg's guess_palette) so text and outline stay distinguishable.
fn guess_lut(colormap: &[u8; 4], alpha: &[u8; 4]) -> [[u8; 4]; 4] {
    let mut distinct: Vec<u8> = Vec::new();
    for i in 0..4 {
        if alpha[i] != 0 && !distinct.contains(&colormap[i]) {
            distinct.push(colormap[i]);
        }
    }
    let levels: &[u8] = match distinct.len() {
        0 | 1 => &[0xff],
        2 => &[0x00, 0xff],
        3 => &[0x00, 0x80, 0xff],
        _ => &[0x00, 0x55, 0xaa, 0xff],
    };
    std::array::from_fn(|i| {
        if alpha[i] == 0 {
            return [0; 4];
        }
        let pos = distinct.iter().position(|&c| c == colormap[i]).unwrap_or(0);
        let v = levels[pos.min(levels.len() - 1)];
        [v, v, v, alpha[i] * 17]
    })
}

/// Decode one interlaced field (rows `first_row`, +2, +4, ...) of 2-bit RLE starting at
/// byte offset `off`.
fn decode_field(buf: &[u8], off: usize, w: usize, h: usize, first_row: usize, out: &mut [u8]) {
    let mut nib = off * 2; // nibble position
    let total = buf.len() * 2;
    let get = |n: &mut usize| -> Option<usize> {
        if *n >= total {
            return None;
        }
        let b = buf[*n / 2];
        let v = if (*n).is_multiple_of(2) { b >> 4 } else { b & 0xF };
        *n += 1;
        Some(v as usize)
    };
    let mut y = first_row;
    let mut x = 0;
    while y < h {
        let Some(mut v) = get(&mut nib) else { return };
        if v < 0x4 {
            let Some(n) = get(&mut nib) else { return };
            v = (v << 4) | n;
            if v < 0x10 {
                let Some(n) = get(&mut nib) else { return };
                v = (v << 4) | n;
                if v < 0x40 {
                    let Some(n) = get(&mut nib) else { return };
                    v = (v << 4) | n;
                    if v < 0x4 {
                        v |= (w - x) << 2; // run to end of line
                    }
                }
            }
        }
        let len = (v >> 2).min(w - x);
        let color = (v & 3) as u8;
        if color != 0 {
            out[y * w + x..y * w + x + len].fill(color);
        }
        x += len;
        if x >= w {
            x = 0;
            y += 2;
            nib = nib.div_ceil(2) * 2; // lines are byte aligned
        }
    }
}

/// Parse ffmpeg/ffprobe `av_hex_dump` text ("00000000: 0102 0304 ...  ascii") into bytes.
pub fn parse_hex_dump(dump: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(dump.len() / 3);
    for line in dump.lines() {
        let Some((_, rest)) = line.split_once(": ") else { continue };
        // Hex area is 8 groups of 4 hex digits separated by single spaces (40 chars);
        // the ASCII column follows after two spaces.
        let hex_area: String = rest.chars().take(40).collect();
        let hex_area = hex_area.split("  ").next().unwrap_or("");
        let digits: Vec<u8> = hex_area.bytes().filter(|b| b.is_ascii_hexdigit()).collect();
        for pair in digits.as_chunks::<2>().0 {
            let s = std::str::from_utf8(pair).unwrap_or("00");
            out.push(u8::from_str_radix(s, 16).unwrap_or(0));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Nibble writer for building test packets.
    struct Nibbles {
        bytes: Vec<u8>,
        half: bool,
    }
    impl Nibbles {
        fn push(&mut self, v: u8) {
            if self.half {
                *self.bytes.last_mut().unwrap() |= v & 0xF;
            } else {
                self.bytes.push(v << 4);
            }
            self.half = !self.half;
        }
        fn align(&mut self) {
            self.half = false;
        }
    }

    fn encode_field(idx: &[u8], w: usize, h: usize, first: usize) -> Vec<u8> {
        let mut nb = Nibbles { bytes: Vec::new(), half: false };
        let mut y = first;
        while y < h {
            let row = &idx[y * w..(y + 1) * w];
            let mut x = 0;
            while x < w {
                let c = row[x];
                let mut n = 1;
                while x + n < w && row[x + n] == c && n < 255 {
                    n += 1;
                }
                let v = (n << 2) | c as usize;
                if x + n == w && n > 3 {
                    // "rest of line" code: 14 zero bits + colour
                    for nib in [0, 0, 0, c] {
                        nb.push(nib);
                    }
                } else if n < 4 {
                    nb.push(v as u8);
                } else if n < 16 {
                    nb.push((v >> 4) as u8);
                    nb.push(v as u8 & 0xF);
                } else if n < 64 {
                    for s in [8, 4, 0] {
                        nb.push((v >> s) as u8 & 0xF);
                    }
                } else {
                    for s in [12, 8, 4, 0] {
                        nb.push((v >> s) as u8 & 0xF);
                    }
                }
                x += n;
            }
            nb.align();
            y += 2;
        }
        nb.bytes
    }

    /// Build a complete SPU: bitmap of 2-bit indices at (x, y), start/stop in 1024/90000 s ticks.
    pub fn build_spu(idx: &[u8], w: usize, h: usize, x: usize, y: usize, start: u16, stop: Option<u16>) -> Vec<u8> {
        let top = encode_field(idx, w, h, 0);
        let bot = encode_field(idx, w, h, 1);
        let mut buf = vec![0, 0, 0, 0];
        let o1 = buf.len();
        buf.extend(&top);
        let o2 = buf.len();
        buf.extend(&bot);
        let ctrl = buf.len();
        let (x2, y2) = (x + w - 1, y + h - 1);
        let seq2 = ctrl + 4 + 1 + 3 + 3 + 7 + 5 + 1;
        let next1 = if stop.is_some() { seq2 } else { ctrl };
        buf.extend(start.to_be_bytes());
        buf.extend((next1 as u16).to_be_bytes());
        buf.push(0x01);
        buf.extend([0x03, 0x32, 0x10]); // colours: idx3->3, idx2->2, idx1->1, idx0->0
        buf.extend([0x04, 0xFF, 0xF0]); // alpha: idx0 transparent, others opaque
        buf.extend([0x05, (x >> 4) as u8, (((x & 0xF) << 4) | (x2 >> 8)) as u8, x2 as u8]);
        buf.extend([(y >> 4) as u8, (((y & 0xF) << 4) | (y2 >> 8)) as u8, y2 as u8]);
        buf.push(0x06);
        buf.extend((o1 as u16).to_be_bytes());
        buf.extend((o2 as u16).to_be_bytes());
        buf.push(0xFF);
        if let Some(s) = stop {
            assert_eq!(buf.len(), seq2);
            buf.extend(s.to_be_bytes());
            buf.extend((seq2 as u16).to_be_bytes());
            buf.extend([0x02, 0xFF]);
        }
        let n = buf.len() as u16;
        buf[0..2].copy_from_slice(&n.to_be_bytes());
        buf[2..4].copy_from_slice(&(ctrl as u16).to_be_bytes());
        buf
    }

    pub fn glyphs(w: usize, h: usize) -> Vec<u8> {
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if y == 0 || y == h - 1 { 0 } else if x % 9 < 2 { 2 } else if x % 9 < 6 { 1 } else if y % 3 == 0 { 3 } else { 0 }
            })
            .collect()
    }

    const PAL: &str = "# VobSub index file, v7\nsize: 720x576\npalette: 000000, ffffff, 101010, 808080, 0000ff, 00ff00, ff0000, ffff00, 000000, 000000, 000000, 000000, 000000, 000000, 000000, 000000\n";

    #[test]
    fn idx_header() {
        let h = parse_idx_header(PAL);
        assert_eq!(h.size, Some((720, 576)));
        let p = h.palette.unwrap();
        assert_eq!(p[1], [255, 255, 255]);
        assert_eq!(p[4], [0, 0, 255]);
        assert!(parse_idx_header("garbage").palette.is_none());
    }

    #[test]
    fn decodes_synthetic_spu() {
        let (w, h) = (100, 21); // odd height: fields have different line counts
        let idx = glyphs(w, h);
        let pkt = build_spu(&idx, w, h, 50, 400, 0, Some(176)); // 176 ticks = 2002 ms
        let pal = parse_idx_header(PAL).palette.unwrap();
        let spu = decode_spu(&pkt, Some(&pal)).unwrap();
        assert_eq!(spu.start_ms, Some(0));
        assert_eq!(spu.stop_ms, Some(2002));
        let img = spu.img.unwrap();
        assert_eq!((img.w, img.h), (w, h));
        for y in 0..h {
            for x in 0..w {
                let want = match idx[y * w + x] {
                    0 => [0, 0, 0, 0],
                    1 => [255, 255, 255, 255],
                    2 => [16, 16, 16, 255],
                    _ => [128, 128, 128, 255],
                };
                assert_eq!(img.get(x, y), want, "pixel {x},{y}");
            }
        }
    }

    #[test]
    fn no_palette_gets_distinct_levels() {
        let (w, h) = (30, 8);
        let idx = glyphs(w, h);
        let spu = decode_spu(&build_spu(&idx, w, h, 0, 0, 0, None), None).unwrap();
        let img = spu.img.unwrap();
        let mut levels: Vec<u8> = (0..w * h).filter(|i| idx[*i] != 0).map(|i| img.get(i % w, i / w)[0]).collect();
        levels.sort();
        levels.dedup();
        assert_eq!(levels, vec![0x00, 0x80, 0xff]);
    }

    #[test]
    fn clear_packet_has_no_image() {
        // A typical "clear" SPU: only a stop-display command.
        let mut pkt = vec![0, 0, 0, 4];
        pkt.extend([0, 0, 0, 4, 0x02, 0xFF]);
        let n = pkt.len() as u16;
        pkt[0..2].copy_from_slice(&n.to_be_bytes());
        let spu = decode_spu(&pkt, None).unwrap();
        assert!(spu.img.is_none());
        assert_eq!(spu.stop_ms, Some(0));
        // Fully transparent bitmap also counts as empty.
        let idx = vec![0u8; 40 * 10];
        let spu = decode_spu(&build_spu(&idx, 40, 10, 0, 0, 0, None), None).unwrap();
        assert!(spu.img.is_none());
        // Truncated junk must not panic.
        assert!(decode_spu(&[0, 2], None).is_none());
        let _ = decode_spu(&[0, 40, 0, 6, 1, 2, 3], None);
    }

    #[test]
    fn hex_dump_parsing() {
        let dump = "\n00000000: 0102 0304 0506 0708 090a 0b0c 0d0e 0f10  ................\n00000010: 4142 43                                  ABC\n";
        let mut want: Vec<u8> = (1..=16).collect();
        want.extend(b"ABC");
        assert_eq!(parse_hex_dump(dump), want);
    }
}
