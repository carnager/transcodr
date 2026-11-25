//! Plain RGBA bitmaps produced by the subtitle decoders, plus normalisation onto a
//! high-contrast plate and PNG I/O through cairo.

use anyhow::{Context, Result};
use pangocairo::cairo;
use std::path::Path;

/// Straight (non-premultiplied) RGBA, row-major, 4 bytes per pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

/// Background colour of the normalised plate.
pub const PLATE_BG: [u8; 3] = [18, 22, 30];
const PLATE_PAD: usize = 10;
const ALPHA_MIN: u8 = 40;

impl Rgba {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, px: vec![0; w * h * 4] }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.w + x) * 4;
        [self.px[i], self.px[i + 1], self.px[i + 2], self.px[i + 3]]
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, c: [u8; 4]) {
        let i = (y * self.w + x) * 4;
        self.px[i..i + 4].copy_from_slice(&c);
    }

    /// "Over" composite of `src` at (ox, oy); pixels outside self are clipped.
    pub fn blit(&mut self, src: &Rgba, ox: i64, oy: i64) {
        for sy in 0..src.h {
            let dy = oy + sy as i64;
            if dy < 0 || dy >= self.h as i64 {
                continue;
            }
            for sx in 0..src.w {
                let dx = ox + sx as i64;
                if dx < 0 || dx >= self.w as i64 {
                    continue;
                }
                let s = src.get(sx, sy);
                if s[3] == 0 {
                    continue;
                }
                let d = self.get(dx as usize, dy as usize);
                self.set(dx as usize, dy as usize, over(s, d));
            }
        }
    }

    /// Bounding box (x0, y0, x1, y1) exclusive of pixels with alpha > ALPHA_MIN.
    pub fn opaque_bbox(&self) -> Option<(usize, usize, usize, usize)> {
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        for y in 0..self.h {
            for x in 0..self.w {
                if self.px[(y * self.w + x) * 4 + 3] > ALPHA_MIN {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x + 1);
                    y1 = y1.max(y + 1);
                }
            }
        }
        (x0 != usize::MAX).then_some((x0, y0, x1, y1))
    }

    pub fn crop(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> Rgba {
        let mut out = Rgba::new(x1 - x0, y1 - y0);
        for y in y0..y1 {
            let s = (y * self.w + x0) * 4;
            let d = (y - y0) * out.w * 4;
            out.px[d..d + out.w * 4].copy_from_slice(&self.px[s..s + out.w * 4]);
        }
        out
    }

    /// Cheap content hash, used to merge consecutive identical display sets.
    pub fn fingerprint(&self) -> u64 {
        let mut h = super::cache::Fnv::new();
        h.write(&(self.w as u64).to_le_bytes());
        h.write(&(self.h as u64).to_le_bytes());
        h.write(&self.px);
        h.finish()
    }

    /// Write as PNG via a cairo ARGB32 (premultiplied) surface.
    pub fn save_png(&self, path: &Path) -> Result<()> {
        let surf = self.to_surface()?;
        let mut f = std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
        surf.write_to_png(&mut f).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    pub fn to_surface(&self) -> Result<cairo::ImageSurface> {
        let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, self.w.max(1) as i32, self.h.max(1) as i32)?;
        let stride = surf.stride() as usize;
        {
            let mut data = surf.data()?;
            for y in 0..self.h {
                for x in 0..self.w {
                    let [r, g, b, a] = self.get(x, y);
                    let pm = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
                    let px = u32::from_be_bytes([a, pm(r), pm(g), pm(b)]);
                    let o = y * stride + x * 4;
                    data[o..o + 4].copy_from_slice(&px.to_ne_bytes());
                }
            }
        }
        Ok(surf)
    }

    pub fn from_surface(surf: &mut cairo::ImageSurface) -> Result<Rgba> {
        surf.flush();
        let (w, h, stride) = (surf.width() as usize, surf.height() as usize, surf.stride() as usize);
        let fmt = surf.format();
        let data = surf.data()?;
        let mut out = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let o = y * stride + x * 4;
                let v = u32::from_ne_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
                let [a, r, g, b] = v.to_be_bytes();
                let a = if fmt == cairo::Format::Rgb24 { 255 } else { a };
                let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8 };
                out.set(x, y, [un(r), un(g), un(b), a]);
            }
        }
        Ok(out)
    }

    pub fn load_png(path: &Path) -> Result<Rgba> {
        let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut surf = cairo::ImageSurface::create_from_png(&mut f).with_context(|| format!("decoding {}", path.display()))?;
        Self::from_surface(&mut surf)
    }
}

#[inline]
fn over(s: [u8; 4], d: [u8; 4]) -> [u8; 4] {
    let sa = s[3] as f32 / 255.0;
    let da = d[3] as f32 / 255.0;
    let oa = sa + da * (1.0 - sa);
    if oa <= 0.0 {
        return [0; 4];
    }
    let ch = |i: usize| ((s[i] as f32 * sa + d[i] as f32 * da * (1.0 - sa)) / oa).round().clamp(0.0, 255.0) as u8;
    [ch(0), ch(1), ch(2), (oa * 255.0).round() as u8]
}

#[inline]
pub fn luma(c: [u8; 4]) -> f32 {
    0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32
}

/// Tight-crop to opaque pixels, invert if the glyph bodies are dark, and composite onto a
/// padded dark plate. Returns None for empty/too-small images (clear-screen events, specks).
///
/// The "is the text dark?" decision looks at *interior* pixels (opaque pixels whose 5x5
/// neighbourhood is fully opaque) so a thick contrasting outline doesn't skew it; it falls
/// back to all opaque pixels for thin fonts.
pub fn normalize(img: &Rgba) -> Option<Rgba> {
    let (x0, y0, x1, y1) = img.opaque_bbox()?;
    if x1 - x0 < 4 || y1 - y0 < 4 {
        return None;
    }
    let mut c = img.crop(x0, y0, x1, y1);
    // Which colour is the glyph body? Outlines and anti-aliasing hug the transparent edge,
    // the body sits inside them. Group opaque pixels by luminance and pick the (non-trivial)
    // group with the greatest mean distance to transparency.
    let dist = distance_to_transparent(&c);
    let mut bins = [(0usize, 0u64, 0f64); 8]; // (count, depth sum, luma sum)
    let mut all_n = 0;
    for (i, &d) in dist.iter().enumerate() {
        if d == 0 {
            continue;
        }
        let l = luma(c.get(i % c.w, i / c.w));
        let b = &mut bins[(l as usize / 32).min(7)];
        b.0 += 1;
        b.1 += d as u64;
        b.2 += l as f64;
        all_n += 1;
    }
    if all_n < 10 {
        return None;
    }
    let body = bins
        .iter()
        .filter(|b| b.0 * 20 >= all_n)
        .max_by(|a, b| (a.1 as f64 / a.0 as f64).total_cmp(&(b.1 as f64 / b.0 as f64)))?;
    if body.2 / (body.0 as f64) < 100.0 {
        for p in c.px.as_chunks_mut::<4>().0 {
            p[0] = 255 - p[0];
            p[1] = 255 - p[1];
            p[2] = 255 - p[2];
        }
    }
    let mut plate = Rgba::new(c.w + PLATE_PAD * 2, c.h + PLATE_PAD * 2);
    for p in plate.px.as_chunks_mut::<4>().0 {
        p.copy_from_slice(&[PLATE_BG[0], PLATE_BG[1], PLATE_BG[2], 255]);
    }
    plate.blit(&c, PLATE_PAD as i64, PLATE_PAD as i64);
    Some(plate)
}

/// Chessboard distance from each opaque pixel to the nearest transparent pixel (or the
/// image border); 0 for transparent pixels. Classic two-pass chamfer transform.
fn distance_to_transparent(img: &Rgba) -> Vec<u32> {
    let (w, h) = (img.w, img.h);
    let inf = (w + h) as u32;
    let mut d: Vec<u32> = (0..w * h).map(|i| if img.px[i * 4 + 3] > ALPHA_MIN { inf } else { 0 }).collect();
    let at = |d: &Vec<u32>, x: isize, y: isize| -> u32 {
        if x < 0 || y < 0 || x >= w as isize || y >= h as isize { 0 } else { d[y as usize * w + x as usize] }
    };
    for y in 0..h as isize {
        for x in 0..w as isize {
            let i = y as usize * w + x as usize;
            if d[i] == 0 {
                continue;
            }
            let m = [at(&d, x - 1, y), at(&d, x - 1, y - 1), at(&d, x, y - 1), at(&d, x + 1, y - 1)].into_iter().min().unwrap();
            d[i] = d[i].min(m + 1);
        }
    }
    for y in (0..h as isize).rev() {
        for x in (0..w as isize).rev() {
            let i = y as usize * w + x as usize;
            if d[i] == 0 {
                continue;
            }
            let m = [at(&d, x + 1, y), at(&d, x + 1, y + 1), at(&d, x, y + 1), at(&d, x - 1, y + 1)].into_iter().min().unwrap();
            d[i] = d[i].min(m + 1);
        }
    }
    d
}

/// Grayscale, dark-on-light, upscaled copy of a plate for tesseract.
pub fn tesseract_input(plate: &Rgba) -> Rgba {
    let scale = if plate.h < 80 { 3 } else if plate.h < 160 { 2 } else { 1 };
    let border = 16;
    let (w, h) = (plate.w * scale + border * 2, plate.h * scale + border * 2);
    let mut out = Rgba::new(w, h);
    for p in out.px.as_chunks_mut::<4>().0 {
        p.copy_from_slice(&[255, 255, 255, 255]);
    }
    // Bilinear upscale of the inverted luminance.
    // Plates are light text on dark: keep only the bright glyph bodies (black on white) and
    // wash out outlines, shadows and background boxes, which confuse tesseract.
    let lum = |x: usize, y: usize| {
        let l = luma(plate.get(x.min(plate.w - 1), y.min(plate.h - 1)));
        255.0 - ((l - 90.0) * 255.0 / 100.0).clamp(0.0, 255.0)
    };
    for y in 0..plate.h * scale {
        let fy = ((y as f32 + 0.5) / scale as f32 - 0.5).max(0.0);
        let (y0, ty) = (fy.floor() as usize, fy.fract());
        for x in 0..plate.w * scale {
            let fx = ((x as f32 + 0.5) / scale as f32 - 0.5).max(0.0);
            let (x0, tx) = (fx.floor() as usize, fx.fract());
            let top = lum(x0, y0) * (1.0 - tx) + lum(x0 + 1, y0) * tx;
            let bot = lum(x0, y0 + 1) * (1.0 - tx) + lum(x0 + 1, y0 + 1) * tx;
            let v = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
            out.set(x + border, y + border, [v, v, v, 255]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_like(fg: [u8; 4], outline: [u8; 4]) -> Rgba {
        // 40x20 block of `fg` with a 2px outline of `outline`, on transparent.
        let mut img = Rgba::new(60, 40);
        for y in 8..32 {
            for x in 8..52 {
                let edge = !(10..30).contains(&y) || !(10..50).contains(&x);
                img.set(x, y, if edge { outline } else { fg });
            }
        }
        img
    }

    #[test]
    fn normalize_crops_and_keeps_light_text() {
        let plate = normalize(&text_like([240, 240, 240, 255], [0, 0, 0, 255])).unwrap();
        assert_eq!((plate.w, plate.h), (44 + 20, 24 + 20));
        assert!(luma(plate.get(30, 22)) > 200.0);
        assert_eq!(plate.get(0, 0), [PLATE_BG[0], PLATE_BG[1], PLATE_BG[2], 255]);
    }

    #[test]
    fn normalize_inverts_dark_text_with_light_outline() {
        let plate = normalize(&text_like([10, 10, 10, 255], [250, 250, 250, 255])).unwrap();
        assert!(luma(plate.get(30, 22)) > 200.0, "glyph body should become light");
    }

    #[test]
    fn normalize_rejects_empty() {
        assert!(normalize(&Rgba::new(100, 50)).is_none());
    }

    #[test]
    fn png_roundtrip() {
        let img = text_like([200, 100, 50, 255], [0, 0, 0, 128]);
        let dir = std::env::temp_dir().join(format!("transcodr-ocr-test-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.png");
        img.save_png(&p).unwrap();
        let back = Rgba::load_png(&p).unwrap();
        assert_eq!(back.get(30, 20), [200, 100, 50, 255]);
        assert_eq!(back.get(0, 0)[3], 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
