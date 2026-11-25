//! Numbered contact sheets: one row per cue with an `[001]` badge + timestamp on the left
//! and the normalised cue bitmap on the right, so a vision model sees dialogue context.

use super::ExtractedCue;
use super::bitmap::Rgba;
use crate::model::lang_name;
use anyhow::{Context, Result};
use pangocairo::{cairo, pango};
use std::path::Path;

const MAX_WIDTH: f64 = 1280.0;
const HEADER_H: f64 = 42.0;
const BADGE_W: f64 = 92.0;
const ROW_PAD_Y: f64 = 10.0;
const ROW_PAD_X: f64 = 14.0;

pub struct SheetInfo<'a> {
    pub language: &'a str,
    pub batch_idx: usize,
    pub batch_total: usize,
}

fn rgb(cr: &cairo::Context, c: (u8, u8, u8)) {
    cr.set_source_rgb(c.0 as f64 / 255.0, c.1 as f64 / 255.0, c.2 as f64 / 255.0);
}

fn text(cr: &cairo::Context, s: &str, font: &str, x: f64, y: f64, c: (u8, u8, u8)) {
    let layout = pangocairo::functions::create_layout(cr);
    layout.set_font_description(Some(&pango::FontDescription::from_string(font)));
    layout.set_text(s);
    rgb(cr, c);
    cr.move_to(x, y);
    pangocairo::functions::show_layout(cr, &layout);
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

pub fn build(batch: &[ExtractedCue], out: &Path, info: &SheetInfo) -> Result<()> {
    anyhow::ensure!(!batch.is_empty(), "empty batch");
    let max_sub_w = MAX_WIDTH - BADGE_W - ROW_PAD_X * 2.0;

    // Load plates and choose a scale: enlarge tiny DVD text, shrink oversized bitmaps.
    let mut rows = Vec::with_capacity(batch.len());
    for cue in batch {
        let img = Rgba::load_png(&cue.image)?;
        let (w, h) = (img.w as f64, img.h as f64);
        let mut scale = if h < 36.0 { (44.0 / h.max(1.0)).min(1.8) } else { 1.0 };
        if w * scale > max_sub_w {
            scale = max_sub_w / w.max(1.0);
        }
        rows.push((cue, img.to_surface()?, scale, (w * scale).round(), (h * scale).round()));
    }

    let widest = rows.iter().map(|r| r.3).fold(480.0, f64::max);
    let sheet_w = (BADGE_W + ROW_PAD_X * 2.0 + widest).clamp(640.0, MAX_WIDTH).round();
    let row_hs: Vec<f64> = rows.iter().map(|r| (r.4 + ROW_PAD_Y * 2.0).max(48.0)).collect();
    let sheet_h = (HEADER_H + row_hs.iter().sum::<f64>() + 8.0).round();

    let surf = cairo::ImageSurface::create(cairo::Format::Rgb24, sheet_w as i32, sheet_h as i32)?;
    let cr = cairo::Context::new(&surf)?;
    rgb(&cr, (14, 17, 23));
    cr.paint()?;

    // Header
    rgb(&cr, (24, 30, 42));
    cr.rectangle(0.0, 0.0, sheet_w, HEADER_H);
    cr.fill()?;
    let hdr = format!(
        "SUBTITLE OCR SHEET  •  Batch {}/{}  •  Language: {} ({})  •  Cues #{}–#{}",
        info.batch_idx,
        info.batch_total,
        lang_name(info.language),
        info.language,
        batch[0].id,
        batch[batch.len() - 1].id
    );
    text(&cr, &hdr, "Sans Bold 11", 14.0, 11.0, (215, 226, 244));
    rgb(&cr, (52, 65, 88));
    cr.rectangle(0.0, HEADER_H - 1.0, sheet_w, 1.0);
    cr.fill()?;

    let mut y = HEADER_H;
    for (i, ((cue, surf_img, scale, w, h), rh)) in rows.iter().zip(&row_hs).enumerate() {
        rgb(&cr, if i % 2 == 0 { (18, 22, 30) } else { (22, 27, 37) });
        cr.rectangle(0.0, y, sheet_w, *rh);
        cr.fill()?;

        // ID badge (no timestamp: the model doesn't need it and could transcribe it)
        rounded_rect(&cr, 10.5, y + 7.5, BADGE_W - 18.0, rh - 15.0, 6.0);
        rgb(&cr, (32, 43, 62));
        cr.fill_preserve()?;
        rgb(&cr, (66, 135, 245));
        cr.set_line_width(1.0);
        cr.stroke()?;
        let badge_mid = y + rh / 2.0;
        text(&cr, &format!("[{:03}]", cue.id), "Monospace Bold 13", 18.0, badge_mid - 10.0, (122, 184, 255));

        // Cue bitmap, vertically centred
        let px = BADGE_W + 6.0;
        let py = (y + (rh - h) / 2.0).round();
        cr.save()?;
        cr.translate(px, py);
        cr.scale(*scale, *scale);
        cr.set_source_surface(surf_img, 0.0, 0.0)?;
        cr.source().set_filter(if *scale > 1.0 { cairo::Filter::Good } else { cairo::Filter::Best });
        cr.rectangle(0.0, 0.0, w / scale, h / scale);
        cr.fill()?;
        cr.restore()?;

        rgb(&cr, (38, 46, 62));
        cr.rectangle(0.0, y + rh - 1.0, sheet_w, 1.0);
        cr.fill()?;
        y += rh;
    }
    drop(cr);
    surf.flush();
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::File::create(out).with_context(|| format!("creating {}", out.display()))?;
    surf.write_to_png(&mut f).with_context(|| format!("writing {}", out.display()))?;
    Ok(())
}
