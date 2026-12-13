//! Source analysis: black-bar detection and a transcode / copy recommendation.

use crate::caps::Caps;
use crate::model::*;
use crate::plan;
use crate::proc::{self, Cancel};
use anyhow::Result;
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Transcode,
    CopyVideo,
    AlreadyGood,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Analysis {
    pub crop: Option<CropRect>,
    pub verdict: Verdict,
    pub headline: String,
    pub reasons: Vec<String>,
    /// Suggested (codec, crf, encoder preset); None = copy video.
    pub suggested: Option<(String, u32, String)>,
    pub est_savings_bytes: u64,
}

/// Parse the final `crop=w:h:x:y` from a cropdetect run.
fn last_crop(stderr: &str) -> Option<CropRect> {
    let s = stderr.rsplit("crop=").next()?;
    let mut it = s.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).map(|x| x.parse::<u32>().ok());
    Some(CropRect { w: it.next()??, h: it.next()??, x: it.next()??, y: it.next()?? })
}

/// Combine per-sample crops into the *least aggressive* rectangle (their union), so a
/// dark scene or a variable-aspect (IMAX) section can never cause real picture to be cut.
pub fn union_crop(samples: &[CropRect], w: u32, h: u32) -> Option<CropRect> {
    let valid: Vec<&CropRect> = samples.iter().filter(|c| c.w as f64 >= w as f64 * 0.5 && c.h as f64 >= h as f64 * 0.5).collect();
    // Need agreement from most samples, otherwise detection is unreliable.
    if valid.len() * 3 < samples.len() * 2 || valid.is_empty() {
        return None;
    }
    let x0 = valid.iter().map(|c| c.x).min()?;
    let y0 = valid.iter().map(|c| c.y).min()?;
    let x1 = valid.iter().map(|c| c.x + c.w).max()?.min(w);
    let y1 = valid.iter().map(|c| c.y + c.h).max()?.min(h);
    let (cw, ch) = ((x1 - x0) & !1, (y1 - y0) & !1);
    if w - cw < 12 && h - ch < 12 {
        return None;
    }
    Some(CropRect { x: x0 & !1, y: y0 & !1, w: cw, h: ch })
}

pub fn detect_crop(media: &MediaInfo, cancel: &Cancel, progress: &mut dyn FnMut(&str)) -> Result<Option<CropRect>> {
    let Some(v) = media.video.as_ref() else { return Ok(None) };
    let dur = media.duration_sec.max(1.0);
    let points: Vec<f64> = if dur > 60.0 { [0.12, 0.25, 0.38, 0.5, 0.62, 0.75, 0.88].iter().map(|f| dur * f).collect() } else { vec![dur * 0.4] };
    let mut samples = Vec::new();
    for (i, ts) in points.iter().enumerate() {
        progress(&format!("Looking for black bars ({}/{})", i + 1, points.len()));
        let out = proc::run(
            Command::new("ffmpeg")
                .args(["-hide_banner", "-nostdin", "-ss", &format!("{ts:.2}"), "-i", &media.path])
                .args(["-map", &format!("0:{}", v.index), "-frames:v", "48", "-vf", "cropdetect=limit=0.1:round=2:reset=0", "-f", "null", "-"]),
            cancel,
            Some(Duration::from_secs(40)),
        )?;
        if let Some(c) = last_crop(&out.stderr) {
            samples.push(c);
        }
    }
    Ok(union_crop(&samples, v.width, v.height))
}

pub fn analyze(media: &MediaInfo, cfg: &EncodingConfig, caps: &Caps, cancel: &Cancel, progress: &mut dyn FnMut(&str)) -> Result<Analysis> {
    let mut reasons = Vec::new();
    let crop = detect_crop(media, cancel, progress)?;
    if let Some(c) = crop {
        reasons.push(format!("Black bars found — active picture is {}×{}.", c.w, c.h));
    }
    progress("Weighing codec, bitrate, audio and subtitles");

    let audio = plan::resolve_audio(media, cfg, &cfg.output.container, &Default::default(), media.duration_sec);
    let audio_before: u64 = media.audio.iter().map(|a| a.estimated_bytes).sum();
    let audio_after: u64 = audio.iter().map(|a| a.est_bytes).sum();
    let audio_saving = audio_before.saturating_sub(audio_after);
    let dropped = audio.iter().filter(|a| !a.ov.keep).count();
    let shrunk: Vec<String> = audio.iter().filter(|a| a.ov.keep && a.ov.codec != "copy").map(|a| format!("{} {}", lang_name(&a.src.language), a.src.codec.to_uppercase())).collect();
    if !shrunk.is_empty() {
        reasons.push(format!("Large audio worth re-encoding: {}.", shrunk.join(", ")));
    }
    if dropped > 0 {
        reasons.push(format!("{dropped} audio track(s) in other languages can be dropped."));
    }
    let subs = plan::resolve_subs(media, cfg, &cfg.output.container, &Default::default());
    let ocr = subs.iter().filter(|s| s.ov.action == SubAction::OcrSrt).count();
    let sub_converted = subs.iter().filter(|s| s.ov.action == SubAction::ConvertSrt).count();
    let sub_dropped = subs.iter().filter(|s| s.ov.action == SubAction::Drop).count();
    if ocr > 0 {
        reasons.push(format!("{ocr} picture subtitle track(s) can become searchable SRT text."));
    }
    let audio_transcoded = audio.iter().any(|a| a.ov.keep && a.ov.codec != "copy");
    let needs_remux = audio_saving > 30 << 20 || audio_transcoded || ocr > 0 || sub_converted > 0 || sub_dropped > 0 || dropped > 0;

    let Some(v) = media.video.as_ref() else {
        return Ok(Analysis {
            crop: None,
            verdict: if audio_saving > 0 { Verdict::CopyVideo } else { Verdict::AlreadyGood },
            headline: "No video stream — audio clean-up only".into(),
            reasons,
            suggested: None,
            est_savings_bytes: audio_saving,
        });
    };

    let fps = v.fps.max(1.0);
    let v_bps = v.bitrate_bps.max(100_000) as f64;
    let bpp = v_bps / (v.width.max(1) as f64 * v.height.max(1) as f64 * fps);
    let (aw, ah) = crop.map(|c| (c.w, c.h)).unwrap_or((v.width, v.height));
    let (ow, oh) = plan::fit_dims(aw, ah, &cfg.video.resolution_cap);
    let downscale = (ow, oh) != (aw, ah);

    let (class, threshold) = match v.codec.as_str() {
        "mpeg2video" | "vc1" | "wmv3" | "mpeg4" | "msmpeg4v3" | "mjpeg" => ("legacy", 0.0),
        "h264" => ("h264", 0.075),
        "hevc" | "vp9" => ("modern", 0.11),
        "av1" => ("nextgen", 0.13),
        _ => ("other", 0.08),
    };
    let mut transcode = downscale || class == "legacy" || bpp > threshold;
    if v.dv_profile == Some(5) {
        transcode = false;
        reasons.push("Dolby Vision profile 5 — video must be copied to keep correct colours.".into());
    }

    let codec = if cfg.video.codec == "copy" {
        if caps.has_encoder("libx265") { "libx265" } else { "libx264" }.to_string()
    } else {
        cfg.video.codec.clone()
    };
    let (preset, crf) = plan::tier_settings(&codec, "balanced");
    let crf = if codec == "libx265" && oh <= 720 { crf + 1 } else { crf };
    let src_bytes = v_bps / 8.0 * media.duration_sec;
    let mut est_new = src_bytes;
    if transcode {
        let target_bpp = match codec.as_str() {
            "libsvtav1" => 0.036,
            "libx265" => 0.046,
            c if plan::is_hw(c) => 0.06,
            _ => 0.074,
        };
        est_new = (target_bpp * ow as f64 * oh as f64 * fps).min(v_bps * 0.85).max(450_000.0) / 8.0 * media.duration_sec;
        if !downscale && class != "legacy" && est_new > src_bytes * 0.85 {
            transcode = false;
            est_new = src_bytes;
        }
    }
    let video_saving = (src_bytes - est_new).max(0.0) as u64;
    let total = video_saving + audio_saving;
    let pct = total as f64 / media.size_bytes.max(1) as f64 * 100.0;
    let desc = format!("{} {}×{} at {:.1} Mb/s (bpp {:.3})", v.codec.to_uppercase(), v.width, v.height, v_bps / 1e6, bpp);

    let (verdict, headline, suggested) = if transcode {
        reasons.insert(0, format!("{desc} — room to compress with {} CRF {crf}{}.", plan::codec_short(&codec), if downscale { format!(" at {ow}×{oh}") } else { String::new() }));
        (Verdict::Transcode, format!("Re-encode — saves about {pct:.0}% ({})", format_bytes(total)), Some((codec, crf, preset)))
    } else {
        reasons.insert(0, format!("{desc} — already efficient; copying avoids quality loss."));
        if needs_remux {
            (Verdict::CopyVideo, format!("Copy video, clean up audio/subs — saves {}", format_bytes(audio_saving)), None)
        } else {
            (Verdict::AlreadyGood, "Already in good shape — nothing worth re-encoding".into(), None)
        }
    };
    Ok(Analysis { crop, verdict, headline, reasons, suggested, est_savings_bytes: total })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_last_crop_line() {
        let s = "[Parsed_cropdetect_0] x1:0 crop=1920:800:0:140\n... crop=1920:804:0:138\n";
        assert_eq!(last_crop(s), Some(CropRect { w: 1920, h: 804, x: 0, y: 138 }));
    }

    #[test]
    fn union_is_least_aggressive() {
        let a = CropRect { x: 0, y: 140, w: 1920, h: 800 };
        let dark = CropRect { x: 200, y: 300, w: 1500, h: 560 }; // dark scene over-crops
        let imax = CropRect { x: 0, y: 0, w: 1920, h: 1080 };
        assert_eq!(union_crop(&[a, a, dark, a], 1920, 1080), Some(CropRect { x: 0, y: 140, w: 1920, h: 800 }));
        assert_eq!(union_crop(&[a, imax, a], 1920, 1080), None);
        // too few usable samples → don't guess
        let tiny = CropRect { x: 0, y: 0, w: 100, h: 100 };
        assert_eq!(union_crop(&[a, tiny, tiny], 1920, 1080), None);
    }
}
