//! Native parser for Blu-ray PGS (`.sup`, hdmv_pgs_subtitle) streams.
//!
//! Segment layout: "PG" PTS(4) DTS(4) type(1) size(2) payload. A display set is
//! PCS [WDS] [PDS...] [ODS...] END. A PCS without composition objects clears the screen.

use super::DecodedCue;
use super::bitmap::Rgba;
use anyhow::Result;
use std::collections::HashMap;

const SEG_PDS: u8 = 0x14;
const SEG_ODS: u8 = 0x15;
const SEG_PCS: u8 = 0x16;
const SEG_END: u8 = 0x80;

struct CompObj {
    obj_id: u16,
    x: u16,
    y: u16,
    crop: Option<(u16, u16, u16, u16)>,
}

struct Pcs {
    pts_ms: i64,
    palette_only: bool,
    pal_id: u8,
    objs: Vec<CompObj>,
}

struct Object {
    w: u16,
    h: u16,
    data: Vec<u8>,
}

/// Limited-range BT.709 YCbCr to RGBA.
fn ycbcr_to_rgba(y: u8, cr: u8, cb: u8, a: u8) -> [u8; 4] {
    let y = (y as f32 - 16.0) * 255.0 / 219.0;
    let cr = (cr as f32 - 128.0) * 255.0 / 224.0;
    let cb = (cb as f32 - 128.0) * 255.0 / 224.0;
    let c = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    [c(y + 1.5748 * cr), c(y - 0.1873 * cb - 0.4681 * cr), c(y + 1.8556 * cb), a]
}

/// Decode PGS RLE into palette indices (w*h bytes).
pub fn decode_rle(data: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    let (mut x, mut y, mut i) = (0usize, 0usize, 0usize);
    let fill = |out: &mut Vec<u8>, x: &mut usize, y: usize, len: usize, color: u8| {
        let end = (*x + len).min(w);
        if color != 0 && end > *x {
            out[y * w + *x..y * w + end].fill(color);
        }
        *x = end;
    };
    while i < data.len() && y < h {
        let b = data[i];
        i += 1;
        if b != 0 {
            fill(&mut out, &mut x, y, 1, b);
            continue;
        }
        let Some(&flag) = data.get(i) else { break };
        i += 1;
        if flag == 0 {
            x = 0;
            y += 1;
            continue;
        }
        let long = flag & 0x40 != 0;
        let colored = flag & 0x80 != 0;
        let mut len = (flag & 0x3F) as usize;
        if long {
            let Some(&lo) = data.get(i) else { break };
            len = (len << 8) | lo as usize;
            i += 1;
        }
        let color = if colored {
            let Some(&c) = data.get(i) else { break };
            i += 1;
            c
        } else {
            0
        };
        fill(&mut out, &mut x, y, len, color);
    }
    out
}

/// Parse a whole .sup buffer. `sink` receives each finished cue (end_ms None if the stream
/// ended while it was still shown) and returns false to stop early.
pub fn parse(raw: &[u8], sink: &mut dyn FnMut(DecodedCue) -> Result<bool>) -> Result<()> {
    let mut palettes: HashMap<u8, [[u8; 4]; 256]> = HashMap::new();
    let mut objects: HashMap<u16, Object> = HashMap::new();
    let mut pcs: Option<Pcs> = None;
    // Currently shown cue: (start, image, fingerprint)
    let mut open: Option<(i64, Rgba, u64)> = None;
    let mut pos = 0usize;

    while pos + 13 <= raw.len() {
        if &raw[pos..pos + 2] != b"PG" {
            match raw[pos + 1..].windows(2).position(|w| w == b"PG") {
                Some(off) => {
                    pos += 1 + off;
                    continue;
                }
                None => break,
            }
        }
        let pts = u32::from_be_bytes(raw[pos + 2..pos + 6].try_into().unwrap());
        let seg_type = raw[pos + 10];
        let size = u16::from_be_bytes([raw[pos + 11], raw[pos + 12]]) as usize;
        let start = pos + 13;
        let end = start + size;
        if end > raw.len() {
            break;
        }
        let p = &raw[start..end];
        pos = end;
        let pts_ms = (pts as i64 * 1000 + 45) / 90_000;

        match seg_type {
            SEG_PCS if p.len() >= 11 => {
                let comp_state = p[7];
                let palette_only = p[8] & 0x80 != 0;
                let pal_id = p[9];
                let count = p[10] as usize;
                if comp_state & 0xC0 != 0 {
                    // Epoch start / acquisition point: object buffer is refreshed.
                    objects.clear();
                }
                let mut objs = Vec::new();
                let mut off = 11;
                for _ in 0..count {
                    if off + 8 > p.len() {
                        break;
                    }
                    let obj_id = u16::from_be_bytes([p[off], p[off + 1]]);
                    let flags = p[off + 3];
                    let x = u16::from_be_bytes([p[off + 4], p[off + 5]]);
                    let y = u16::from_be_bytes([p[off + 6], p[off + 7]]);
                    off += 8;
                    // 0x80 = object_cropped_flag (0x40 is the forced flag).
                    let crop = if flags & 0x80 != 0 && off + 8 <= p.len() {
                        let r = |o: usize| u16::from_be_bytes([p[off + o], p[off + o + 1]]);
                        let c = (r(0), r(2), r(4), r(6));
                        off += 8;
                        Some(c)
                    } else {
                        None
                    };
                    objs.push(CompObj { obj_id, x, y, crop });
                }
                pcs = Some(Pcs { pts_ms, palette_only, pal_id, objs });
            }
            SEG_PDS if p.len() >= 2 => {
                let pal = palettes.entry(p[0]).or_insert([[0; 4]; 256]);
                for e in p[2..].as_chunks::<5>().0 {
                    pal[e[0] as usize] = ycbcr_to_rgba(e[1], e[2], e[3], e[4]);
                }
            }
            SEG_ODS if p.len() >= 4 => {
                let obj_id = u16::from_be_bytes([p[0], p[1]]);
                if p[3] & 0x80 != 0 {
                    if p.len() < 11 {
                        continue;
                    }
                    let w = u16::from_be_bytes([p[7], p[8]]);
                    let h = u16::from_be_bytes([p[9], p[10]]);
                    objects.insert(obj_id, Object { w, h, data: p[11..].to_vec() });
                } else if let Some(o) = objects.get_mut(&obj_id) {
                    o.data.extend_from_slice(&p[4..]);
                }
            }
            SEG_END => {
                let Some(set) = pcs.take() else { continue };
                if set.palette_only && open.is_some() && !set.objs.is_empty() {
                    // Palette animation (fade) of the cue already on screen.
                    continue;
                }
                let img = if set.objs.is_empty() {
                    None
                } else {
                    let pal = palettes.get(&set.pal_id).copied().unwrap_or([[0; 4]; 256]);
                    composite(&set, &objects, &pal)
                };
                let fp = img.as_ref().map(|i| i.fingerprint());
                if let (Some((_, _, ofp)), Some(fp)) = (&open, fp)
                    && *ofp == fp {
                        continue; // identical redisplay (e.g. acquisition point)
                    }
                if let Some((s, im, _)) = open.take()
                    && !sink(DecodedCue { start_ms: s, end_ms: Some(set.pts_ms), img: im })? {
                        return Ok(());
                    }
                if let (Some(im), Some(fp)) = (img, fp) {
                    open = Some((set.pts_ms, im, fp));
                }
            }
            _ => {}
        }
    }
    if let Some((s, im, _)) = open {
        sink(DecodedCue { start_ms: s, end_ms: None, img: im })?;
    }
    Ok(())
}

/// Render all composition objects of a display set into one image covering their union.
fn composite(set: &Pcs, objects: &HashMap<u16, Object>, pal: &[[u8; 4]; 256]) -> Option<Rgba> {
    let mut parts = Vec::new();
    for co in &set.objs {
        let Some(o) = objects.get(&co.obj_id) else { continue };
        let (w, h) = (o.w as usize, o.h as usize);
        if w == 0 || h == 0 || w * h > 16_000_000 {
            continue;
        }
        let idx = decode_rle(&o.data, w, h);
        let mut img = Rgba::new(w, h);
        for (i, &c) in idx.iter().enumerate() {
            img.px[i * 4..i * 4 + 4].copy_from_slice(&pal[c as usize]);
        }
        if let Some((cx, cy, cw, ch)) = co.crop {
            let (x0, y0) = ((cx as usize).min(w), (cy as usize).min(h));
            let (x1, y1) = ((x0 + cw as usize).min(w), (y0 + ch as usize).min(h));
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            img = img.crop(x0, y0, x1, y1);
        }
        parts.push((co.x as i64, co.y as i64, img));
    }
    let min_x = parts.iter().map(|p| p.0).min()?;
    let min_y = parts.iter().map(|p| p.1).min()?;
    let max_x = parts.iter().map(|p| p.0 + p.2.w as i64).max()?;
    let max_y = parts.iter().map(|p| p.1 + p.2.h as i64).max()?;
    let mut canvas = Rgba::new((max_x - min_x).max(1) as usize, (max_y - min_y).max(1) as usize);
    for (x, y, im) in &parts {
        canvas.blit(im, x - min_x, y - min_y);
    }
    Some(canvas)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Test-only PGS RLE encoder (one line at a time).
    pub fn encode_rle(idx: &[u8], w: usize, h: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for y in 0..h {
            let row = &idx[y * w..(y + 1) * w];
            let mut x = 0;
            while x < w {
                let c = row[x];
                let mut n = 1;
                while x + n < w && row[x + n] == c && n < 0x3FFF {
                    n += 1;
                }
                if c != 0 && n < 3 {
                    out.extend(std::iter::repeat_n(c, n));
                } else {
                    out.push(0);
                    let long = if n > 63 { 0x40 } else { 0 };
                    let colored = if c != 0 { 0x80 } else { 0 };
                    if long != 0 {
                        out.push(colored | long | (n >> 8) as u8);
                        out.push((n & 0xFF) as u8);
                    } else {
                        out.push(colored | n as u8);
                    }
                    if c != 0 {
                        out.push(c);
                    }
                }
                x += n;
            }
            out.extend([0, 0]);
        }
        out
    }

    fn seg(out: &mut Vec<u8>, pts_ms: i64, ty: u8, payload: &[u8]) {
        out.extend(b"PG");
        out.extend(((pts_ms * 90) as u32).to_be_bytes());
        out.extend(0u32.to_be_bytes());
        out.push(ty);
        out.extend((payload.len() as u16).to_be_bytes());
        out.extend(payload);
    }

    /// Append one display set showing `idx` (w*h palette indices, 1 = white, 2 = black).
    pub fn display_set(out: &mut Vec<u8>, pts_ms: i64, idx: &[u8], w: u16, h: u16, cropped: bool) {
        let mut pcs = vec![0x07, 0x80, 0x04, 0x38, 0x10, 0x00, 0x01, 0x80, 0x00, 0x00, 0x01];
        pcs.extend(1u16.to_be_bytes()); // obj id
        pcs.push(0); // window
        pcs.push(if cropped { 0x80 } else { 0x40 });
        pcs.extend(100u16.to_be_bytes());
        pcs.extend(900u16.to_be_bytes());
        if cropped {
            for v in [0u16, 0, w, h] {
                pcs.extend(v.to_be_bytes());
            }
        }
        seg(out, pts_ms, SEG_PCS, &pcs);
        seg(out, pts_ms, 0x17, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // palette: 1 = white opaque, 2 = black opaque
        seg(out, pts_ms, SEG_PDS, &[0, 0, 1, 235, 128, 128, 255, 2, 16, 128, 128, 255]);
        let rle = encode_rle(idx, w as usize, h as usize);
        // Split the object across two ODS fragments to exercise reassembly.
        let mid = rle.len() / 2;
        let mut ods = vec![0, 1, 0, 0x80];
        ods.extend(&((rle.len() + 4) as u32).to_be_bytes()[1..]);
        ods.extend(w.to_be_bytes());
        ods.extend(h.to_be_bytes());
        ods.extend(&rle[..mid]);
        seg(out, pts_ms, SEG_ODS, &ods);
        let mut ods2 = vec![0, 1, 0, 0x40];
        ods2.extend(&rle[mid..]);
        seg(out, pts_ms, SEG_ODS, &ods2);
        seg(out, pts_ms, SEG_END, &[]);
    }

    pub fn clear_set(out: &mut Vec<u8>, pts_ms: i64) {
        seg(out, pts_ms, SEG_PCS, &[0x07, 0x80, 0x04, 0x38, 0x10, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00]);
        seg(out, pts_ms, 0x17, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        seg(out, pts_ms, SEG_END, &[]);
    }

    fn pattern(w: usize, h: usize, seed: usize) -> Vec<u8> {
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if y < 2 || y >= h - 2 { 0 } else if (x / 7 + seed).is_multiple_of(3) { 2 } else if x % 5 == 0 { 0 } else { 1 }
            })
            .collect()
    }

    #[test]
    fn rle_roundtrip() {
        let (w, h) = (300, 20);
        let idx = pattern(w, h, 1);
        assert_eq!(decode_rle(&encode_rle(&idx, w, h), w, h), idx);
    }

    #[test]
    fn parses_synthetic_sup() {
        let (w, h) = (200u16, 30u16);
        let mut sup = Vec::new();
        display_set(&mut sup, 1000, &pattern(200, 30, 0), w, h, false);
        clear_set(&mut sup, 3500);
        display_set(&mut sup, 4000, &pattern(200, 30, 1), w, h, true);
        // Identical redisplay must not create a new cue.
        display_set(&mut sup, 5000, &pattern(200, 30, 1), w, h, false);
        display_set(&mut sup, 6000, &pattern(200, 30, 2), w, h, false);
        clear_set(&mut sup, 7000);
        display_set(&mut sup, 9000, &pattern(200, 30, 0), w, h, false); // never cleared

        let mut got = Vec::new();
        parse(&sup, &mut |c| {
            got.push(c);
            Ok(true)
        })
        .unwrap();
        let times: Vec<_> = got.iter().map(|c| (c.start_ms, c.end_ms)).collect();
        assert_eq!(times, vec![(1000, Some(3500)), (4000, Some(6000)), (6000, Some(7000)), (9000, None)]);
        let img = &got[0].img;
        assert_eq!((img.w, img.h), (200, 30));
        // pattern index 1 -> white, 2 -> black
        let want = |i: u8| if i == 1 { 255 } else { 0 };
        let p = pattern(200, 30, 0);
        for (x, y) in [(1, 5), (7, 5), (14, 10)] {
            let px = img.get(x, y);
            assert_eq!(px[0], want(p[y * 200 + x]), "pixel {x},{y}");
            assert_eq!(px[3], 255);
        }
        assert_eq!(img.get(0, 0)[3], 0);
    }

    #[test]
    fn early_stop_and_garbage() {
        let mut sup = b"garbage".to_vec();
        for i in 0..5 {
            display_set(&mut sup, i * 2000, &pattern(50, 10, i as usize), 50, 10, false);
        }
        sup.extend(b"PG\x00\x00"); // truncated tail
        let mut n = 0;
        parse(&sup, &mut |_| {
            n += 1;
            Ok(n < 2)
        })
        .unwrap();
        assert_eq!(n, 2);
    }
}
