//! Turns (media, job settings, capabilities) into a concrete, validated ffmpeg invocation.
//! Pure functions only — no I/O except `Path::exists` for output-name collisions.

use crate::caps::Caps;
use crate::model::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Bounding boxes for the resolution caps. Output is fitted *inside* the box, so a
/// cropped 1920x800 film capped at 720p becomes 1280x534, not 1728x720.
pub fn cap_box(cap: &str) -> Option<(u32, u32)> {
    match cap {
        "2160p" => Some((3840, 2160)),
        "1440p" => Some((2560, 1440)),
        "1080p" => Some((1920, 1080)),
        "720p" => Some((1280, 720)),
        "480p" => Some((854, 480)),
        _ => None,
    }
}

/// Human resolution label for actual output dimensions: the smallest standard box that holds it.
pub fn res_label(w: u32, h: u32) -> String {
    for cap in ["480p", "720p", "1080p", "1440p", "2160p"] {
        let (bw, bh) = cap_box(cap).unwrap();
        // small tolerance for odd sources like 1920x1088 or 720x576 PAL
        if w <= bw + 8 && h <= bh + 100 {
            return cap.into();
        }
    }
    format!("{h}p")
}

fn even(x: f64) -> u32 {
    ((x / 2.0).round() as u32 * 2).max(2)
}

/// Fit (w, h) inside the cap box, keeping aspect ratio, never upscaling.
pub fn fit_dims(w: u32, h: u32, cap: &str) -> (u32, u32) {
    match cap_box(cap) {
        Some((bw, bh)) if w > bw || h > bh => {
            let f = (bw as f64 / w as f64).min(bh as f64 / h as f64);
            (even(w as f64 * f), even(h as f64 * f))
        }
        _ => (w, h),
    }
}

pub fn codec_short(codec: &str) -> &str {
    match codec {
        "libsvtav1" => "av1",
        "libx265" => "x265",
        "libx264" => "x264",
        "hevc_vaapi" => "hevc",
        "h264_vaapi" => "h264",
        "av1_vaapi" => "av1",
        "hevc_nvenc" => "hevc",
        "h264_nvenc" => "h264",
        other => other,
    }
}

pub fn is_hw(codec: &str) -> bool {
    codec.ends_with("_vaapi") || codec.ends_with("_nvenc")
}

fn is_h264_family(codec: &str) -> bool {
    matches!(codec, "libx264" | "h264_vaapi" | "h264_nvenc")
}

/// Encoder speed preset + CRF/QP for a speed/quality tier.
pub fn tier_settings(codec: &str, tier: &str) -> (String, u32) {
    let t = match tier {
        "fast" => 0,
        "quality" => 2,
        "archival" => 3,
        _ => 1,
    };
    let (presets, crfs): (&[&str], [u32; 4]) = match codec {
        "libsvtav1" => (&["10", "6", "4", "3"], [30, 27, 24, 21]),
        "libx265" => (&["fast", "medium", "slow", "slower"], [23, 21, 19, 17]),
        "libx264" => (&["veryfast", "medium", "slow", "veryslow"], [22, 20, 18, 16]),
        _ => (&["medium", "medium", "medium", "medium"], [27, 24, 21, 18]),
    };
    (presets[t].to_string(), crfs[t])
}

pub fn encoder_presets(codec: &str) -> &'static [&'static str] {
    match codec {
        "libsvtav1" => &["12", "10", "8", "6", "5", "4", "3", "2"],
        "libx265" | "libx264" => &["ultrafast", "superfast", "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow"],
        _ => &[],
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedAudio {
    pub src: AudioStream,
    pub ov: AudioOverride,
    pub reason: String,
    pub est_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ResolvedSub {
    pub src: SubtitleStream,
    pub ov: SubOverride,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub final_path: PathBuf,
    /// Where ffmpeg actually writes; renamed to `final_path` after verification.
    pub part_path: PathBuf,
    pub container: String,
    pub video: VideoSettings,
    pub crop: Option<CropRect>,
    pub out_dims: Option<(u32, u32)>,
    pub audio: Vec<ResolvedAudio>,
    pub subs: Vec<ResolvedSub>,
    pub ocr_tracks: Vec<SubtitleStream>,
    pub args: Vec<String>,
    pub est_bytes: u64,
    pub expected_duration: f64,
    pub warnings: Vec<String>,
    /// Problems that make the encode impossible; the job must not start while non-empty.
    pub errors: Vec<String>,
}

impl Plan {
    pub fn command_line(&self) -> String {
        self.args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
    }
}

pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=,+%@".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Minimal POSIX-ish word splitter for the "extra ffmpeg args" field.
pub fn shell_split(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(x) => cur.push(x),
                        None => return Err("unmatched single quote".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => cur.push(chars.next().ok_or("dangling backslash")?),
                        Some(x) => cur.push(x),
                        None => return Err("unmatched double quote".into()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                cur.push(chars.next().ok_or("dangling backslash")?);
            }
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Audio / subtitle resolution
// ---------------------------------------------------------------------------

const MP4_AUDIO_OK: &[&str] = &["aac", "ac3", "eac3", "mp3", "opus", "flac", "alac"];

pub fn resolve_audio(media: &MediaInfo, cfg: &EncodingConfig, container: &str, ovs: &BTreeMap<u32, AudioOverride>, dur: f64) -> Vec<ResolvedAudio> {
    let r = &cfg.audio;
    let keep: Vec<String> = r.keep_languages.iter().map(|l| normalize_lang(l)).filter(|l| l != "und" || r.keep_languages.iter().any(|x| x == "und")).collect();
    let lang_ok = |a: &AudioStream| keep.is_empty() || keep.contains(&a.language);
    let any_match = media.audio.iter().any(lang_ok);
    let keep_all = !any_match && r.keep_all_if_none_matched;

    let target_codec = match container {
        "webm" => "libopus",
        "mp4" if r.transcode_codec == "flac" => "aac",
        _ => r.transcode_codec.as_str(),
    };

    let mut out = Vec::new();
    let mut default_given = ovs.values().any(|o| o.keep && o.is_default);
    for a in &media.audio {
        let (ov, reason) = if let Some(o) = ovs.get(&a.index) {
            (o.clone(), "Manual override".to_string())
        } else if !(lang_ok(a) || keep_all) {
            (
                AudioOverride { keep: false, codec: "copy".into(), bitrate_kbps: r.stereo_kbps, channels: None, is_default: false },
                format!("{} not in keep list", lang_name(&a.language)),
            )
        } else {
            let lossless = matches!(a.codec.as_str(), "truehd" | "mlp" | "flac" | "alac" | "wavpack") || a.codec.starts_with("pcm_");
            let huge = lossless || a.codec == "dts" || a.bitrate_bps >= r.huge_threshold_kbps as u64 * 1000;
            let already_target_opus = target_codec == "libopus"
                && a.codec == "opus"
                && (!r.downmix_to_stereo || a.channels <= 2)
                && a.bitrate_bps > 0
                && a.bitrate_bps <= ((if r.downmix_to_stereo || a.channels <= 2 { r.stereo_kbps } else { r.surround_kbps }) as u64 + 32) * 1000;
            let (need, why) = if r.policy == "transcode_all" {
                if already_target_opus {
                    (false, "Already compact Opus — copy".to_string())
                } else {
                    (true, format!("Policy: transcode all → {target_codec}"))
                }
            } else if container == "webm" && !matches!(a.codec.as_str(), "opus" | "vorbis") {
                (true, "WebM needs Opus".to_string())
            } else if container == "mp4" && !MP4_AUDIO_OK.contains(&a.codec.as_str()) {
                (true, format!("{} can't go in MP4", a.codec.to_uppercase()))
            } else if r.policy == "smart_compact" && huge {
                (true, format!("Large {} ({} kbps)", a.codec.to_uppercase(), a.bitrate_bps / 1000))
            } else {
                (false, "Already compact — copy".to_string())
            };
            let downmix = r.downmix_to_stereo && a.channels > 2 && need;
            let eff_ch = if downmix { 2 } else { a.channels };
            let br = if eff_ch <= 2 { r.stereo_kbps } else { r.surround_kbps };
            let is_default = !default_given;
            default_given = true;
            (
                AudioOverride {
                    keep: true,
                    codec: if need { target_codec.into() } else { "copy".into() },
                    bitrate_kbps: br,
                    channels: downmix.then_some(2),
                    is_default,
                },
                why,
            )
        };
        let est_bytes = if !ov.keep {
            0
        } else if ov.codec == "copy" {
            (a.estimated_bytes as f64 * dur / media.duration_sec.max(1.0)) as u64
        } else if ov.codec == "flac" {
            (a.estimated_bytes as f64 * 0.6 * dur / media.duration_sec.max(1.0)) as u64
        } else {
            (ov.bitrate_kbps as f64 * 125.0 * dur) as u64
        };
        out.push(ResolvedAudio { src: a.clone(), ov, reason, est_bytes });
    }
    out
}

fn subtitle_preference_score(s: &SubtitleStream) -> i32 {
    let t = s.title.to_lowercase();
    let mut score = 0;
    if t.contains("commentary") || t.contains("kommentar") || t.contains("director") || t.contains("regisseur") || t.contains("trivia") {
        score -= 100;
    }
    if t.contains("sdh")
        || t.contains("hearing")
        || t.contains("hörgesch")
        || t.contains("hoergesch")
        || t.contains("geschädigt")
        || t.contains("closed caption")
        || t == "cc"
        || t.ends_with(" cc")
        || t.ends_with("(cc)")
        || t.ends_with("(hi)")
    {
        score -= 20;
    }
    if matches!(s.codec.as_str(), "subrip" | "srt") {
        score += 15;
    } else if !s.is_bitmap {
        score += 10;
    }
    if s.is_default {
        score += 3;
    }
    score
}

pub fn resolve_subs(media: &MediaInfo, cfg: &EncodingConfig, container: &str, ovs: &BTreeMap<u32, SubOverride>) -> Vec<ResolvedSub> {
    let r = &cfg.subtitles;
    let keep: Vec<String> = r.keep_languages.iter().map(|l| normalize_lang(l)).collect();
    let mut out: Vec<ResolvedSub> = media
        .subtitles
        .iter()
        .map(|s| {
            if let Some(o) = ovs.get(&s.index) {
                return ResolvedSub { src: s.clone(), ov: o.clone(), reason: "Manual override".into() };
            }
            let lang_ok = keep.is_empty() || keep.contains(&s.language) || (r.keep_forced_any_language && s.is_forced);
            let (action, reason) = if r.policy == "drop_all" {
                (SubAction::Drop, "Policy: drop all".to_string())
            } else if !lang_ok {
                (SubAction::Drop, format!("{} not in keep list", lang_name(&s.language)))
            } else if s.is_bitmap {
                let ocr_wanted = r.ocr_bitmap && (r.policy == "smart_text" || container != "mkv");
                if ocr_wanted {
                    (SubAction::OcrSrt, format!("Picture subtitle → {} OCR", r.ocr.engine.label()))
                } else if container == "mkv" {
                    (SubAction::Copy, "Picture subtitle — copy".to_string())
                } else {
                    (SubAction::Drop, format!("{} can't hold picture subtitles", container.to_uppercase()))
                }
            } else if container != "mkv" {
                (SubAction::ConvertSrt, format!("Convert to {}", if container == "mp4" { "mov_text" } else { "WebVTT" }))
            } else if r.convert_text_to_srt && !matches!(s.codec.as_str(), "subrip" | "srt") {
                (SubAction::ConvertSrt, format!("{} → SRT", s.codec.to_uppercase()))
            } else {
                (SubAction::Copy, "Text subtitle — copy".to_string())
            };
            ResolvedSub {
                src: s.clone(),
                ov: SubOverride { action, is_default: s.is_default && action != SubAction::Drop, is_forced: s.is_forced },
                reason,
            }
        })
        .collect();

    if r.one_per_language {
        // Keep at most one forced and one full track per language (respecting manual overrides).
        let mut best: std::collections::HashMap<(String, bool), (usize, i32)> = std::collections::HashMap::new();
        for (idx, item) in out.iter().enumerate() {
            if item.ov.action == SubAction::Drop || ovs.contains_key(&item.src.index) {
                continue;
            }
            let key = (item.src.language.clone(), item.ov.is_forced);
            let score = subtitle_preference_score(&item.src);
            match best.get(&key) {
                Some(&(_, best_score)) if score <= best_score => {}
                _ => {
                    best.insert(key, (idx, score));
                }
            }
        }
        for (idx, item) in out.iter_mut().enumerate() {
            if item.ov.action == SubAction::Drop || ovs.contains_key(&item.src.index) {
                continue;
            }
            let key = (item.src.language.clone(), item.ov.is_forced);
            if let Some(&(winner, _)) = best.get(&key)
                && winner != idx
            {
                let variant = if item.ov.is_forced { "forced" } else { "full" };
                item.ov.action = SubAction::Drop;
                item.ov.is_default = false;
                item.reason = format!("Duplicate {} {} subtitle", lang_name(&item.src.language), variant);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Video pipeline (shared with the preview/compare encoder so they can't drift)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct VideoPipeline {
    /// Filters applied before any hardware upload, in order.
    pub filters: Vec<String>,
    /// Trailing filters (format + hwupload) for VAAPI.
    pub hw_upload: Option<String>,
    /// `-c:v ...` and everything after it (rate control, presets, pix_fmt, tags).
    pub codec_args: Vec<String>,
    /// Global args that must precede `-i` (e.g. `-vaapi_device`).
    pub pre_input: Vec<String>,
    pub out_dims: (u32, u32),
    pub video: VideoSettings,
    pub tonemap: bool,
}

pub fn effective_crop(media: &MediaInfo, cfg: &EncodingConfig, detected: Option<CropRect>) -> Option<CropRect> {
    if cfg.video.codec == "copy" {
        return None;
    }
    let v = media.video.as_ref()?;
    let c = cfg.filters.manual_crop.or(if cfg.filters.auto_crop { detected } else { None })?;
    // Reject nonsense (stale crops from a different file, etc.)
    (c.w >= 16 && c.h >= 16 && c.x + c.w <= v.width && c.y + c.h <= v.height && (c.w, c.h) != (v.width, v.height)).then_some(c)
}

/// Build the video encode pipeline. Pushes problems into `warnings` / `errors`.
pub fn video_pipeline(
    media: &MediaInfo,
    cfg: &EncodingConfig,
    container: &str,
    crop: Option<CropRect>,
    caps: &Caps,
    warnings: &mut Vec<String>,
    errors: &mut Vec<String>,
) -> VideoPipeline {
    let mut v = cfg.video.clone();
    let Some(src) = media.video.as_ref() else {
        return VideoPipeline { video: v, ..Default::default() };
    };
    let mut p = VideoPipeline { out_dims: (src.width, src.height), ..Default::default() };

    if v.codec == "copy" {
        if container == "webm" && !matches!(src.codec.as_str(), "av1" | "vp9" | "vp8") {
            errors.push(format!("WebM can't hold {} video — pick AV1 or another container.", src.codec.to_uppercase()));
        }
        if container == "mp4" && matches!(src.codec.as_str(), "vc1" | "wmv3" | "msmpeg4v3") {
            errors.push(format!("MP4 can't hold {} video — re-encode or use MKV.", src.codec.to_uppercase()));
        }
        if cap_box(&v.resolution_cap).is_some_and(|(bw, bh)| src.width > bw + 8 || src.height > bh + 8) {
            warnings.push("Video is copied, so the resolution cap is ignored.".into());
        }
        p.codec_args = vec!["-c:v".into(), "copy".into()];
        if container == "mp4" && src.codec == "hevc" {
            p.codec_args.extend(["-tag:v".into(), "hvc1".into()]);
        }
        p.video = v;
        return p;
    }

    if !caps.has_encoder(&v.codec) {
        errors.push(format!("Encoder {} isn't available on this machine.", v.codec));
    }
    if container == "webm" && !v.codec.contains("av1") {
        errors.push("WebM needs AV1 video — choose SVT-AV1 or another container.".into());
    }
    if src.dv_profile == Some(5) {
        errors.push("Dolby Vision profile 5 can't be re-encoded without wrong colours. Copy the video instead.".into());
    } else if src.is_dolby_vision {
        warnings.push("Dolby Vision metadata will be lost; the HDR10 base layer is kept.".into());
    }

    // HDR handling
    let mut tonemap = src.is_hdr && v.hdr_mode == "tonemap_sdr";
    if src.is_hdr && !tonemap && is_h264_family(&v.codec) {
        warnings.push("H.264 can't carry HDR properly — tone-mapping to SDR.".into());
        tonemap = true;
    }
    if src.is_hdr && !tonemap && !v.ten_bit {
        warnings.push("HDR needs 10-bit output — enabling 10-bit.".into());
        v.ten_bit = true;
    }
    if tonemap && !caps.has_zscale {
        errors.push("Tone-mapping needs ffmpeg built with zscale (libzimg).".into());
    }
    p.tonemap = tonemap;

    let deint = cfg.filters.deinterlace == "on" || (cfg.filters.deinterlace == "auto" && src.is_interlaced);
    if deint {
        p.filters.push("bwdif=mode=send_frame:parity=auto:deint=all".into());
    }
    let (mut w, mut h) = (src.width, src.height);
    if let Some(c) = crop {
        p.filters.push(format!("crop={}:{}:{}:{}", c.w, c.h, c.x, c.y));
        (w, h) = (c.w, c.h);
    }
    let (ow, oh) = fit_dims(w, h, &v.resolution_cap);
    if (ow, oh) != (w, h) {
        p.filters.push(format!("scale={ow}:{oh}:flags=lanczos"));
    }
    p.out_dims = (ow, oh);
    match cfg.filters.denoise.as_str() {
        "light" => p.filters.push("hqdn3d=1.5:1.5:4:4".into()),
        "medium" => p.filters.push("hqdn3d=3:2:6:4".into()),
        _ => {}
    }
    if tonemap {
        p.filters.push(
            "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p".into(),
        );
    }

    let ten = v.ten_bit && !is_h264_family(&v.codec);
    if v.codec.ends_with("_vaapi") {
        if let Some(dev) = &caps.vaapi_device {
            p.pre_input = vec!["-vaapi_device".into(), dev.clone()];
        }
        p.hw_upload = Some(format!("format={},hwupload", if ten { "p010" } else { "nv12" }));
    }

    let a = &mut p.codec_args;
    a.extend(["-c:v".into(), v.codec.clone()]);
    if !v.codec.ends_with("_vaapi") {
        let pix = if v.codec.ends_with("_nvenc") { if ten { "p010le" } else { "yuv420p" } } else if ten { "yuv420p10le" } else { "yuv420p" };
        a.extend(["-pix_fmt".into(), pix.into()]);
    }
    if v.fps != "source" {
        a.extend(["-r".into(), v.fps.clone()]);
    }
    match v.rate_control.as_str() {
        "bitrate" => a.extend(["-b:v".into(), format!("{}k", v.bitrate_kbps)]),
        "target_size" => {} // filled in by build(), which knows audio size and duration
        _ => {
            if v.codec.ends_with("_vaapi") {
                a.extend(["-rc_mode".into(), "CQP".into(), "-qp".into(), v.crf.to_string()]);
            } else if v.codec.ends_with("_nvenc") {
                a.extend(["-rc".into(), "vbr".into(), "-cq".into(), v.crf.to_string(), "-b:v".into(), "0".into(), "-preset".into(), "p5".into()]);
            } else {
                a.extend(["-crf".into(), v.crf.to_string()]);
            }
        }
    }
    match v.codec.as_str() {
        "libsvtav1" => {
            let preset = if v.encoder_preset.parse::<u32>().is_ok() { v.encoder_preset.clone() } else { "6".into() };
            a.extend(["-preset".into(), preset]);
            let mut params = vec!["tune=0".to_string()];
            if v.tune == "grain" {
                params.push("film-grain=8".into());
            }
            a.extend(["-svtav1-params".into(), params.join(":")]);
        }
        "libx265" | "libx264" => {
            let preset = if encoder_presets(&v.codec).contains(&v.encoder_preset.as_str()) { v.encoder_preset.clone() } else { "medium".into() };
            a.extend(["-preset".into(), preset]);
            let tune_ok = match v.codec.as_str() {
                "libx265" => matches!(v.tune.as_str(), "grain" | "animation"),
                _ => matches!(v.tune.as_str(), "film" | "grain" | "animation"),
            };
            if tune_ok {
                a.extend(["-tune".into(), v.tune.clone()]);
            }
            if v.codec == "libx265" {
                a.extend(["-x265-params".into(), "log-level=error".into()]);
            }
        }
        _ => {}
    }
    if container == "mp4" && v.codec.contains("265") || container == "mp4" && v.codec.starts_with("hevc") {
        a.extend(["-tag:v".into(), "hvc1".into()]);
    }
    p.video = v;
    p
}

// ---------------------------------------------------------------------------
// Output naming
// ---------------------------------------------------------------------------

pub fn output_path(media: &MediaInfo, cfg: &EncodingConfig, codec: &str, dims: Option<(u32, u32)>) -> PathBuf {
    let src = Path::new(&media.path);
    let dir = if cfg.output.output_dir.trim().is_empty() {
        src.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        PathBuf::from(expand_tilde(cfg.output.output_dir.trim()))
    };
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let res = dims.map(|(w, h)| res_label(w, h)).unwrap_or_else(|| "audio".into());
    let codec_tag = if codec == "copy" {
        media.video.as_ref().map(|v| v.codec.clone()).unwrap_or_else(|| "copy".into())
    } else {
        codec_short(codec).to_string()
    };
    let template = if cfg.output.filename_template.trim().is_empty() { "{name}.{res}.{codec}" } else { cfg.output.filename_template.trim() };
    let name = template.replace("{name}", &stem).replace("{res}", &res).replace("{codec}", &codec_tag);
    let name: String = name.chars().map(|c| if c == '/' { '_' } else { c }).collect();
    let ext = &cfg.output.container;
    let mut cand = dir.join(format!("{name}.{ext}"));
    if same_file(&cand, src) {
        cand = dir.join(format!("{name}.transcoded.{ext}"));
    }
    if !cfg.output.overwrite_existing {
        let base = cand.clone();
        let mut n = 2;
        while cand.exists() {
            cand = base.with_file_name(format!("{name}_{n}.{ext}"));
            n += 1;
        }
    }
    cand
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

pub fn expand_tilde(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("{}/{}", std::env::var("HOME").unwrap_or_default(), rest),
        None => p.to_string(),
    }
}

pub fn part_path(final_path: &Path) -> PathBuf {
    let name = final_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    final_path.with_file_name(format!(".{name}.transcodr-part"))
}

fn muxer(container: &str) -> &'static str {
    match container {
        "mp4" => "mp4",
        "webm" => "webm",
        _ => "matroska",
    }
}

// ---------------------------------------------------------------------------
// Size estimate
// ---------------------------------------------------------------------------

fn estimate_video_bytes(media: &MediaInfo, v: &VideoSettings, dims: (u32, u32), dur: f64, audio_bytes: u64) -> u64 {
    let Some(src) = media.video.as_ref() else { return 0 };
    let src_bps = if src.bitrate_bps > 0 { src.bitrate_bps } else { media.bitrate_bps } as f64;
    match (v.codec.as_str(), v.rate_control.as_str()) {
        ("copy", _) => (src_bps / 8.0 * dur) as u64,
        (_, "bitrate") => (v.bitrate_kbps as f64 * 125.0 * dur) as u64,
        (_, "target_size") => ((v.target_size_mb as f64 * 1_048_576.0 * 0.97) as u64).saturating_sub(audio_bytes).max(100_000),
        (codec, _) => {
            let (bpp, ref_crf) = match codec {
                "libsvtav1" => (0.036, 27.0),
                "libx265" => (0.046, 21.0),
                c if is_hw(c) => (0.060, 24.0),
                _ => (0.074, 20.0),
            };
            let f = 2f64.powf((ref_crf - v.crf as f64) / 6.0);
            let est = (bpp * f * dims.0 as f64 * dims.1 as f64 * src.fps.max(1.0)).min(src_bps * 1.15).max(220_000.0);
            (est / 8.0 * dur) as u64
        }
    }
}

// ---------------------------------------------------------------------------
// The full plan
// ---------------------------------------------------------------------------

/// Files the encode needs besides the source, produced by the worker right before ffmpeg runs.
/// Left empty, the plan shows placeholders (for display before OCR / extraction has happened).
#[derive(Debug, Clone, Default)]
pub struct ExtraInputs {
    /// stream index → SRT file, already windowed to the trim range
    pub ocr_srt: BTreeMap<u32, PathBuf>,
    /// folder holding attachments extracted as `att<stream index>`
    pub attach_dir: Option<PathBuf>,
}

pub fn build(media: &MediaInfo, job: &JobSettings, caps: &Caps, extra: &ExtraInputs) -> Plan {
    let ocr_srt = &extra.ocr_srt;
    let cfg = &job.config;
    let container = cfg.output.container.as_str();
    let mut warnings = Vec::new();
    let mut errors = Vec::new();

    let (t0, t1) = job.trim.range(media.duration_sec);
    let trimmed = job.trim.is_set() && t1 - t0 < media.duration_sec - 0.05;
    let dur = if trimmed { (t1 - t0).max(0.0) } else { media.duration_sec };
    if trimmed && dur < 0.5 {
        errors.push("Trim range is empty.".into());
    }

    let crop = effective_crop(media, cfg, job.detected_crop);
    let vp = video_pipeline(media, cfg, container, crop, caps, &mut warnings, &mut errors);
    let audio = resolve_audio(media, cfg, container, &job.audio_overrides, dur);
    let mut subs = resolve_subs(media, cfg, container, &job.sub_overrides);

    if !media.audio.is_empty() && !audio.iter().any(|a| a.ov.keep) {
        warnings.push("No audio track will be kept.".into());
    }
    for a in &audio {
        if a.ov.keep && a.ov.codec != "copy" && !caps.has_encoder(&a.ov.codec) {
            errors.push(format!("Audio encoder {} isn't available.", a.ov.codec));
        }
        if a.ov.keep && a.ov.codec == "copy" && container == "mp4" && !MP4_AUDIO_OK.contains(&a.src.codec.as_str()) {
            errors.push(format!("MP4 can't hold {} audio (track #{}).", a.src.codec.to_uppercase(), a.src.index));
        }
    }

    // Subtitle sanity per container
    let mut burn: Option<SubtitleStream> = None;
    for s in subs.iter_mut() {
        match s.ov.action {
            SubAction::Copy if container != "mkv" && s.src.is_bitmap => {
                errors.push(format!("{} can't hold picture subtitles (track #{}) — OCR or drop it.", container.to_uppercase(), s.src.index));
            }
            SubAction::Copy if container != "mkv" => {
                s.ov.action = SubAction::ConvertSrt;
            }
            SubAction::ConvertSrt if s.src.is_bitmap => {
                errors.push(format!("Picture subtitle #{} can't be converted directly — use OCR.", s.src.index));
            }
            SubAction::OcrSrt if !s.src.is_bitmap => {
                s.ov.action = SubAction::ConvertSrt;
            }
            SubAction::OcrSrt if !caps.has_ocr_engine(cfg.subtitles.ocr.engine) => {
                errors.push(format!("OCR engine {} isn't installed.", cfg.subtitles.ocr.engine.label()));
            }
            SubAction::Burn => {
                if burn.is_some() {
                    errors.push("Only one subtitle track can be burned in.".into());
                } else if vp.video.codec == "copy" || media.video.is_none() {
                    errors.push("Burning in subtitles needs the video to be re-encoded.".into());
                } else {
                    burn = Some(s.src.clone());
                }
            }
            _ => {}
        }
    }
    let ocr_tracks: Vec<SubtitleStream> = subs.iter().filter(|s| s.ov.action == SubAction::OcrSrt).map(|s| s.src.clone()).collect();

    let audio_bytes: u64 = audio.iter().map(|a| a.est_bytes).sum();
    let out_dims = media.video.as_ref().map(|_| vp.out_dims);
    let video_bytes = estimate_video_bytes(media, &vp.video, vp.out_dims, dur, audio_bytes);
    let est_bytes = ((video_bytes + audio_bytes) as f64 * 1.01) as u64;

    let final_path = output_path(media, cfg, &vp.video.codec, out_dims);
    let part = part_path(&final_path);

    // ---------------- ffmpeg argv ----------------
    let mut a: Vec<String> = vec!["ffmpeg".into(), "-hide_banner".into(), "-nostdin".into(), "-y".into()];
    a.extend(vp.pre_input.iter().cloned());
    if trimmed && t0 > 0.0 {
        a.extend(["-ss".into(), format!("{t0:.3}")]);
    }
    a.extend(["-i".into(), media.path.clone()]);
    let mut ocr_input: BTreeMap<u32, usize> = BTreeMap::new();
    for (n, s) in ocr_tracks.iter().enumerate() {
        let p = ocr_srt.get(&s.index).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| format!("<ocr-track-{}.srt>", s.index));
        a.extend(["-i".into(), p]);
        ocr_input.insert(s.index, n + 1);
    }

    if let Some(src) = media.video.as_ref() {
        if vp.video.codec == "copy" {
            a.extend(["-map".into(), format!("0:{}", src.index)]);
        } else {
            let mut chain = vp.filters.clone();
            match &burn {
                Some(b) if !b.is_bitmap => {
                    let esc = media.path.replace('\\', r"\\\\").replace(':', r"\\:").replace('\'', r"\\\'").replace('[', r"\[").replace(']', r"\]").replace(',', r"\,");
                    let sub = format!("subtitles=filename={esc}:si={}", b.order);
                    // Filters see trimmed timestamps starting at 0; shift so the subtitle file lines up.
                    if trimmed && t0 > 0.0 {
                        chain.push(format!("setpts=PTS+{t0:.3}/TB"));
                        chain.push(sub);
                        chain.push("setpts=PTS-STARTPTS".into());
                    } else {
                        chain.push(sub);
                    }
                }
                _ => {}
            }
            chain.extend(vp.hw_upload.iter().cloned());
            match &burn {
                Some(b) if b.is_bitmap => {
                    let rest = if chain.is_empty() { "null".to_string() } else { chain.join(",") };
                    a.extend([
                        "-filter_complex".into(),
                        format!("[0:{}][0:{}]overlay=eof_action=pass,{rest}[vout]", src.index, b.index),
                        "-map".into(),
                        "[vout]".into(),
                    ]);
                }
                _ => {
                    a.extend(["-map".into(), format!("0:{}", src.index)]);
                    if !chain.is_empty() {
                        a.extend(["-vf".into(), chain.join(",")]);
                    }
                }
            }
        }
        let mut codec_args = vp.codec_args.clone();
        if vp.video.codec != "copy" && vp.video.rate_control == "target_size" {
            let target = ((vp.video.target_size_mb as f64 * 1_048_576.0 * 0.96) as u64).saturating_sub(audio_bytes).max(500_000);
            let kbps = ((target as f64 * 8.0 / dur.max(1.0)) / 1000.0).max(200.0) as u64;
            let pos = codec_args.iter().position(|x| x == "-pix_fmt").unwrap_or(2);
            let rc = ["-b:v".to_string(), format!("{kbps}k"), "-maxrate".into(), format!("{}k", kbps * 3 / 2), "-bufsize".into(), format!("{}k", kbps * 2)];
            for (i, x) in rc.into_iter().enumerate() {
                codec_args.insert(pos + i, x);
            }
            if kbps < 600 {
                warnings.push(format!("Target size gives only ~{kbps} kbps video — expect visible quality loss."));
            }
        }
        a.extend(codec_args);
        if vp.video.codec != "copy" {
            // Stale mkvmerge statistics tags (BPS, NUMBER_OF_BYTES...) would lie about the new stream.
            a.extend(["-metadata:s:v:0".into(), "BPS=".into(), "-metadata:s:v:0".into(), "NUMBER_OF_BYTES=".into()]);
        }
    }

    for (ai, t) in audio.iter().filter(|t| t.ov.keep).enumerate() {
        a.extend(["-map".into(), format!("0:{}", t.src.index)]);
        if t.ov.codec == "copy" {
            a.extend([format!("-c:a:{ai}"), "copy".into()]);
        } else {
            a.extend([format!("-c:a:{ai}"), t.ov.codec.clone()]);
            if t.ov.codec != "flac" {
                a.extend([format!("-b:a:{ai}"), format!("{}k", t.ov.bitrate_kbps)]);
            }
            let ch = t.ov.channels.unwrap_or(t.src.channels);
            if let Some(c) = t.ov.channels {
                a.extend([format!("-ac:a:{ai}"), c.to_string()]);
            } else if t.ov.codec == "ac3" && t.src.channels > 6 {
                a.extend([format!("-ac:a:{ai}"), "6".into()]);
            }
            if t.ov.codec == "libopus" && ch > 2 && t.ov.channels.is_none() {
                // libopus rejects layouts like 5.1(side); normalise to a layout it accepts.
                a.extend([format!("-filter:a:{ai}"), "aformat=channel_layouts=7.1|5.1|stereo".into()]);
            }
            a.extend([format!("-metadata:s:a:{ai}"), "BPS=".into(), format!("-metadata:s:a:{ai}"), "NUMBER_OF_BYTES=".into()]);
        }
        a.extend([format!("-disposition:a:{ai}"), if t.ov.is_default { "default".into() } else { "0".into() }]);
        if t.src.language != "und" {
            a.extend([format!("-metadata:s:a:{ai}"), format!("language={}", t.src.language)]);
        }
    }

    let mut si = 0;
    for s in &subs {
        let text_codec = match container {
            "mp4" => "mov_text",
            "webm" => "webvtt",
            _ => "srt",
        };
        match s.ov.action {
            SubAction::Drop | SubAction::Burn => continue,
            SubAction::OcrSrt => {
                a.extend(["-map".into(), format!("{}:0", ocr_input[&s.src.index]), format!("-c:s:{si}"), text_codec.into()]);
                let title = if s.src.title.is_empty() { "OCR".to_string() } else { format!("{} (OCR)", s.src.title) };
                a.extend([format!("-metadata:s:s:{si}"), format!("title={title}")]);
            }
            SubAction::ConvertSrt => a.extend(["-map".into(), format!("0:{}", s.src.index), format!("-c:s:{si}"), text_codec.into()]),
            SubAction::Copy => a.extend(["-map".into(), format!("0:{}", s.src.index), format!("-c:s:{si}"), "copy".into()]),
        }
        let mut d = Vec::new();
        if s.ov.is_default {
            d.push("default");
        }
        if s.ov.is_forced {
            d.push("forced");
        }
        a.extend([format!("-disposition:s:{si}"), if d.is_empty() { "0".into() } else { d.join("+") }]);
        if s.src.language != "und" {
            a.extend([format!("-metadata:s:s:{si}"), format!("language={}", s.src.language)]);
        }
        si += 1;
    }

    if container == "mkv" {
        // Fonts for ASS subtitles live in attachments; without them styled subs render wrong.
        // They are re-added with -attach from extracted files: copying them with `-map 0:t`
        // makes ffmpeg write subtitles from separate inputs (OCR) at the end of the file,
        // which breaks subtitles after seeking.
        let mut n = 0;
        for att in &media.attachments {
            let path = match &extra.attach_dir {
                Some(dir) => {
                    let p = dir.join(format!("att{}", att.index));
                    if !p.exists() {
                        continue;
                    }
                    p.to_string_lossy().into_owned()
                }
                None => format!("<attachment-{}>", att.index),
            };
            a.extend(["-attach".into(), path]);
            let mime = if att.mimetype.is_empty() { "application/octet-stream" } else { att.mimetype.as_str() };
            a.extend([format!("-metadata:s:t:{n}"), format!("mimetype={mime}")]);
            if !att.filename.is_empty() {
                a.extend([format!("-metadata:s:t:{n}"), format!("filename={}", att.filename)]);
            }
            n += 1;
        }
    }
    a.extend(["-map_chapters".into(), if cfg.output.keep_chapters { "0".into() } else { "-1".into() }]);
    a.extend(["-map_metadata".into(), if cfg.output.keep_metadata { "0".into() } else { "-1".into() }]);
    if trimmed {
        if t0 > 0.0 {
            // Output-side seek to 0 drops packets that start before the cut (e.g. a subtitle
            // overlapping the trim point), which would otherwise shift every stream.
            a.extend(["-ss".into(), "0".into()]);
        }
        a.extend(["-t".into(), format!("{dur:.3}")]);
    }
    if container == "mp4" {
        a.extend(["-movflags".into(), "+faststart".into()]);
    }
    match shell_split(&cfg.output.extra_ffmpeg_args) {
        Ok(extra) => a.extend(extra),
        Err(e) => errors.push(format!("Extra ffmpeg arguments: {e}")),
    }
    a.extend(["-f".into(), muxer(container).into(), part.to_string_lossy().into_owned()]);

    Plan {
        final_path,
        part_path: part,
        container: container.into(),
        video: vp.video,
        crop,
        out_dims,
        audio,
        subs,
        ocr_tracks,
        args: a,
        est_bytes,
        expected_duration: dur,
        warnings,
        errors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> Caps {
        let mut c = Caps::default();
        for e in ["libx265", "libx264", "libsvtav1", "libopus", "aac", "ac3", "flac"] {
            c.encoders.insert(e.into(), true);
        }
        c.has_zscale = true;
        c.tools.insert("tesseract".into(), true);
        c.tools.insert("claude".into(), true);
        c
    }

    fn media() -> MediaInfo {
        MediaInfo {
            path: "/nonexistent/Movie (2020).mkv".into(),
            file_name: "Movie (2020).mkv".into(),
            size_bytes: 20_000_000_000,
            duration_sec: 6000.0,
            bitrate_bps: 26_000_000,
            format_name: "matroska".into(),
            video: Some(VideoStream {
                index: 0,
                codec: "h264".into(),
                width: 1920,
                height: 1080,
                fps: 23.976,
                pix_fmt: "yuv420p".into(),
                bit_depth: 8,
                bitrate_bps: 20_000_000,
                color_transfer: String::new(),
                color_primaries: String::new(),
                is_hdr: false,
                is_dolby_vision: false,
                dv_profile: None,
                is_interlaced: false,
            }),
            audio: vec![
                AudioStream { index: 1, codec: "dts".into(), language: "deu".into(), title: String::new(), channels: 6, channel_layout: "5.1(side)".into(), bitrate_bps: 1_509_000, estimated_bytes: 1_100_000_000, is_default: true },
                AudioStream { index: 2, codec: "ac3".into(), language: "eng".into(), title: String::new(), channels: 6, channel_layout: "5.1".into(), bitrate_bps: 448_000, estimated_bytes: 330_000_000, is_default: false },
                AudioStream { index: 3, codec: "ac3".into(), language: "fra".into(), title: String::new(), channels: 2, channel_layout: "stereo".into(), bitrate_bps: 192_000, estimated_bytes: 140_000_000, is_default: false },
            ],
            subtitles: vec![
                SubtitleStream { index: 4, order: 0, codec: "hdmv_pgs_subtitle".into(), language: "deu".into(), title: String::new(), is_bitmap: true, is_default: false, is_forced: false },
                SubtitleStream { index: 5, order: 1, codec: "subrip".into(), language: "eng".into(), title: String::new(), is_bitmap: false, is_default: false, is_forced: false },
            ],
            attachments: vec![Attachment { index: 6, filename: "font.ttf".into(), mimetype: "font/ttf".into() }],
            chapter_count: 12,
        }
    }

    fn job() -> JobSettings {
        JobSettings {
            preset_id: "x".into(),
            config: EncodingConfig::default(),
            audio_overrides: BTreeMap::new(),
            sub_overrides: BTreeMap::new(),
            trim: Trim::default(),
            detected_crop: None,
        }
    }

    fn has_pair(args: &[String], a: &str, b: &str) -> bool {
        args.windows(2).any(|w| w[0] == a && w[1] == b)
    }

    #[test]
    fn fit_inside_box() {
        assert_eq!(fit_dims(1920, 800, "720p"), (1280, 534));
        assert_eq!(fit_dims(3840, 1600, "1080p"), (1920, 800));
        assert_eq!(fit_dims(1280, 720, "1080p"), (1280, 720));
        assert_eq!(fit_dims(1440, 1080, "720p"), (960, 720));
        assert_eq!(res_label(1280, 534), "720p");
        assert_eq!(res_label(1920, 800), "1080p");
        assert_eq!(res_label(720, 576), "480p");
    }

    #[test]
    fn default_plan_is_sane() {
        let mut j = job();
        j.detected_crop = Some(CropRect { x: 0, y: 140, w: 1920, h: 800 });
        let p = build(&media(), &j, &caps(), &Default::default());
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.out_dims, Some((1920, 800)));
        let vf = p.args.iter().position(|a| a == "-vf").map(|i| p.args[i + 1].clone()).unwrap();
        assert_eq!(vf, "crop=1920:800:0:140");
        // French dropped, DTS transcoded, AC3 copied
        assert!(!p.args.iter().any(|a| a == "0:3"));
        assert!(has_pair(&p.args, "-c:a:0", "libopus"));
        assert!(has_pair(&p.args, "-filter:a:0", "aformat=channel_layouts=7.1|5.1|stereo"));
        assert!(has_pair(&p.args, "-c:a:1", "copy"));
        assert!(has_pair(&p.args, "-disposition:a:0", "default"));
        // OCR placeholder input and font attachments
        assert_eq!(p.ocr_tracks.len(), 1);
        assert!(p.args.iter().any(|a| a == "<ocr-track-4.srt>"));
        assert!(has_pair(&p.args, "-attach", "<attachment-6>"));
        assert!(has_pair(&p.args, "-metadata:s:t:0", "filename=font.ttf"));
        assert!(!p.args.iter().any(|a| a == "0:t?"), "attachments must not be stream-copied");
        // Writes to a hidden .part file with an explicit muxer
        assert!(has_pair(&p.args, "-f", "matroska"));
        assert!(p.args.last().unwrap().ends_with(".Movie (2020).1080p.x265.mkv.transcodr-part"));
        assert!(p.final_path.ends_with("Movie (2020).1080p.x265.mkv"));
    }

    #[test]
    fn mp4_converts_text_subs_and_blocks_bitmap_copy() {
        let mut j = job();
        j.config.output.container = "mp4".into();
        j.config.subtitles.policy = "copy_all".into();
        j.config.subtitles.ocr_bitmap = false;
        let p = build(&media(), &j, &caps(), &Default::default());
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert!(has_pair(&p.args, "-c:s:0", "mov_text"));
        assert!(!p.args.iter().any(|a| a == "0:4"), "bitmap sub must be dropped for mp4");
        assert!(has_pair(&p.args, "-tag:v", "hvc1"));
    }

    #[test]
    fn webm_requires_av1() {
        let mut j = job();
        j.config.output.container = "webm".into();
        let p = build(&media(), &j, &caps(), &Default::default());
        assert!(p.errors.iter().any(|e| e.contains("WebM")));
    }

    #[test]
    fn trim_uses_ss_and_t_and_shifts_text_burn() {
        let mut j = job();
        j.trim = Trim { start: Some(60.0), end: Some(120.0) };
        j.sub_overrides.insert(5, SubOverride { action: SubAction::Burn, is_default: false, is_forced: false });
        let p = build(&media(), &j, &caps(), &Default::default());
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert!(has_pair(&p.args, "-ss", "60.000"));
        assert!(has_pair(&p.args, "-t", "60.000"));
        let vf = p.args.iter().position(|a| a == "-vf").map(|i| p.args[i + 1].clone()).unwrap();
        assert!(vf.starts_with("setpts=PTS+60.000/TB,subtitles="), "{vf}");
        assert!((p.expected_duration - 60.0).abs() < 1e-6);
    }

    #[test]
    fn hdr_forces_ten_bit_or_tonemap() {
        let mut m = media();
        let v = m.video.as_mut().unwrap();
        v.is_hdr = true;
        let mut j = job();
        j.config.video.ten_bit = false;
        let p = build(&m, &j, &caps(), &Default::default());
        assert!(has_pair(&p.args, "-pix_fmt", "yuv420p10le"));
        j.config.video.codec = "libx264".into();
        let p = build(&m, &j, &caps(), &Default::default());
        assert!(p.args.iter().any(|a| a.contains("tonemap=")));
        m.video.as_mut().unwrap().dv_profile = Some(5);
        let p = build(&m, &j, &caps(), &Default::default());
        assert!(!p.errors.is_empty());
    }

    #[test]
    fn missing_encoder_is_an_error_not_a_silent_fallback() {
        let mut j = job();
        j.config.video.codec = "hevc_vaapi".into();
        let p = build(&media(), &j, &caps(), &Default::default());
        assert!(p.errors.iter().any(|e| e.contains("hevc_vaapi")));
    }

    #[test]
    fn shell_split_works() {
        assert_eq!(shell_split(r#"-x265-params "a=1:b=2" -foo 'x y' z\ w"#).unwrap(), vec!["-x265-params", "a=1:b=2", "-foo", "x y", "z w"]);
        assert!(shell_split("'oops").is_err());
    }
}

/// Runs real ffmpeg on a synthetic file: `cargo test -- --ignored plan_runs`
#[cfg(test)]
mod ffmpeg_integration {
    use super::*;
    use std::process::Command;

    fn sh(args: &[&str]) {
        let st = Command::new(args[0]).args(&args[1..]).output().unwrap();
        assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
    }

    #[test]
    #[ignore]
    fn plan_runs_against_real_ffmpeg() {
        let dir = std::env::temp_dir().join(format!("transcodr-plan-it-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let srt = dir.join("s.srt");
        std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:03,000\nHallo: Welt\n\n2\n00:00:05,000 --> 00:00:07,000\nzwei\n").unwrap();
        let font = dir.join("f.ttf");
        std::fs::write(&font, b"not really a font").unwrap();
        let src = dir.join("in: weird, [name].mkv");
        sh(&[
            "ffmpeg", "-y", "-v", "error",
            "-f", "lavfi", "-i", "testsrc2=d=8:s=1920x1080:r=24,drawbox=y=0:h=140:c=black:t=fill,drawbox=y=940:h=140:c=black:t=fill",
            "-f", "lavfi", "-i", "sine=d=8,aformat=channel_layouts=5.1(side)",
            "-i", srt.to_str().unwrap(),
            "-map", "0", "-map", "1", "-map", "2",
            "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "flac", "-c:s", "srt",
            "-metadata:s:a:0", "language=ger", "-metadata:s:s:0", "language=eng",
            "-attach", font.to_str().unwrap(), "-metadata:s:t", "mimetype=font/ttf",
            src.to_str().unwrap(),
        ]);
        let media = crate::probe::probe(src.to_str().unwrap()).unwrap();
        let caps = crate::caps::detect();
        let mut job = JobSettings {
            preset_id: "t".into(),
            config: EncodingConfig::default(),
            audio_overrides: BTreeMap::new(),
            sub_overrides: BTreeMap::new(),
            trim: Trim { start: Some(2.0), end: Some(6.0) },
            detected_crop: Some(CropRect { x: 0, y: 140, w: 1920, h: 800 }),
        };
        job.config.video.resolution_cap = "720p".into();
        job.config.video.encoder_preset = "ultrafast".into();
        job.config.audio.policy = "transcode_all".into();
        for (container, burn) in [("mkv", false), ("mkv", true), ("mp4", false)] {
            job.config.output.container = container.into();
            job.sub_overrides.clear();
            if burn {
                job.sub_overrides.insert(media.subtitles[0].index, SubOverride { action: SubAction::Burn, is_default: false, is_forced: false });
            }
            let attach_dir = dir.join("att");
            crate::encode::extract_attachments(&media, &attach_dir, &crate::proc::Cancel::new()).unwrap();
            let p = build(&media, &job, &caps, &ExtraInputs { attach_dir: Some(attach_dir), ..Default::default() });
            assert!(p.errors.is_empty(), "{:?}", p.errors);
            let out = Command::new(&p.args[0]).args(&p.args[1..]).output().unwrap();
            assert!(out.status.success(), "{container} burn={burn}\n{}\n{}", p.command_line(), String::from_utf8_lossy(&out.stderr));
            let probe = crate::probe::probe(p.part_path.to_str().unwrap()).unwrap();
            let v = probe.video.as_ref().unwrap();
            assert_eq!((v.width, v.height), (1280, 534));
            assert!(probe.duration_sec > 3.8 && probe.duration_sec < 5.2, "duration {} {}", probe.duration_sec, p.command_line());
            assert_eq!(probe.audio[0].codec, "opus");
            assert_eq!(probe.subtitles.len(), if burn { 0 } else { 1 });
            if container == "mkv" {
                assert_eq!(probe.attachments.len(), 1);
                assert_eq!(probe.attachments[0].filename, "f.ttf");
            }
            std::fs::remove_file(&p.part_path).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Regression test for subtitles written at the end of the file (unseekable in players)
/// when OCR'd SRT inputs were combined with stream-copied attachments.
#[cfg(test)]
mod interleave_regression {
    use super::*;
    use std::process::Command;

    #[test]
    #[ignore]
    fn ocr_subtitles_are_interleaved_with_video() {
        let dir = std::env::temp_dir().join(format!("transcodr-il-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let nfo = dir.join("x.nfo");
        std::fs::write(&nfo, "release info").unwrap();
        let src = dir.join("src.mkv");
        let st = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=d=90:s=640x360:r=24", "-c:v", "libx264", "-preset", "ultrafast", "-attach"])
            .arg(&nfo)
            .args(["-metadata:s:t", "mimetype=text/plain"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(st.success());
        let mut media = crate::probe::probe(&src.to_string_lossy()).unwrap();
        // Pretend the file has a picture subtitle that OCR turned into this SRT.
        media.subtitles.push(SubtitleStream { index: 99, order: 0, codec: "hdmv_pgs_subtitle".into(), language: "eng".into(), title: String::new(), is_bitmap: true, is_default: false, is_forced: false });
        let srt = dir.join("ocr.srt");
        let body: String = (1..44).map(|i| format!("{i}\n00:{:02}:{:02},000 --> 00:{:02}:{:02},500\nline {i}\n\n", i * 2 / 60, i * 2 % 60, i * 2 / 60, i * 2 % 60)).collect();
        std::fs::write(&srt, body).unwrap();

        let mut caps = crate::caps::detect();
        caps.tools.insert("tesseract".into(), true);
        let mut cfg = EncodingConfig::default();
        cfg.video.encoder_preset = "fast".into();
        cfg.subtitles.ocr.engine = OcrEngine::Tesseract;
        let job = JobSettings { preset_id: "t".into(), config: cfg, audio_overrides: BTreeMap::new(), sub_overrides: BTreeMap::new(), trim: Trim::default(), detected_crop: None };
        let attach_dir = dir.join("att");
        crate::encode::extract_attachments(&media, &attach_dir, &crate::proc::Cancel::new()).unwrap();
        let extra = ExtraInputs { ocr_srt: BTreeMap::from([(99, srt)]), attach_dir: Some(attach_dir) };
        let p = build(&media, &job, &caps, &extra);
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        let out = Command::new(&p.args[0]).args(&p.args[1..]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

        // Where is the 60 s subtitle stored, relative to the video?
        let packets = |sel: &str| -> Vec<(f64, u64)> {
            let o = Command::new("ffprobe").args(["-v", "error", "-select_streams", sel, "-show_entries", "packet=pts_time,pos", "-of", "csv=p=0"]).arg(&p.part_path).output().unwrap();
            String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| {
                let (t, pos) = l.split_once(',')?;
                Some((t.parse().ok()?, pos.trim().parse().ok()?))
            }).collect()
        };
        let sub_pos = packets("s").into_iter().find(|(t, _)| (*t - 60.0).abs() < 0.01).unwrap().1;
        let video_t_at_pos = packets("v").into_iter().filter(|(_, pos)| *pos < sub_pos).map(|(t, _)| t).fold(0.0, f64::max);
        assert!((video_t_at_pos - 60.0).abs() < 5.0, "60s subtitle stored next to video at {video_t_at_pos}s");
        let probe = crate::probe::probe(&p.part_path.to_string_lossy()).unwrap();
        assert_eq!(probe.attachments.len(), 1);
        assert_eq!(probe.attachments[0].filename, "x.nfo");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn movies_preset_opus_stereo_128_and_one_sub_per_lang_variant() {
        let presets = crate::store::builtin_presets();
        let movies = presets.iter().find(|p| p.id == "movies").expect("movies preset");
        let tv = presets.iter().find(|p| p.id == "tvshows").expect("tvshows preset");
        assert_eq!(movies.config.video.resolution_cap, "1080p");
        assert_eq!(tv.config.video.resolution_cap, "720p");
        assert_eq!(movies.config.audio.transcode_codec, "libopus");
        assert_eq!(movies.config.audio.stereo_kbps, 128);
        assert!(movies.config.audio.downmix_to_stereo);
        assert_eq!(movies.config.subtitles.ocr.engine, OcrEngine::Claude);
        assert!(movies.config.subtitles.convert_text_to_srt);
        assert!(movies.config.subtitles.one_per_language);

        let media = MediaInfo {
            path: "/tmp/test.mkv".into(),
            file_name: "test.mkv".into(),
            size_bytes: 8_000_000_000,
            duration_sec: 7200.0,
            bitrate_bps: 8_888_888,
            format_name: "matroska".into(),
            video: None,
            audio: vec![
                AudioStream { index: 1, codec: "eac3".into(), language: "deu".into(), title: "".into(), channels: 6, channel_layout: "5.1".into(), bitrate_bps: 640_000, estimated_bytes: 576_000_000, is_default: true },
                AudioStream { index: 2, codec: "dts".into(), language: "eng".into(), title: "".into(), channels: 6, channel_layout: "5.1".into(), bitrate_bps: 1_509_000, estimated_bytes: 1_358_000_000, is_default: false },
                AudioStream { index: 3, codec: "ac3".into(), language: "fra".into(), title: "".into(), channels: 6, channel_layout: "5.1".into(), bitrate_bps: 448_000, estimated_bytes: 400_000_000, is_default: false },
            ],
            subtitles: vec![
                SubtitleStream { index: 4, order: 0, codec: "hdmv_pgs_subtitle".into(), language: "deu".into(), title: "Forced".into(), is_bitmap: true, is_default: true, is_forced: true },
                SubtitleStream { index: 5, order: 1, codec: "hdmv_pgs_subtitle".into(), language: "deu".into(), title: "Forced Alt".into(), is_bitmap: true, is_default: false, is_forced: true },
                SubtitleStream { index: 6, order: 2, codec: "hdmv_pgs_subtitle".into(), language: "deu".into(), title: "SDH".into(), is_bitmap: true, is_default: false, is_forced: false },
                SubtitleStream { index: 7, order: 3, codec: "ass".into(), language: "deu".into(), title: "Full".into(), is_bitmap: false, is_default: false, is_forced: false },
                SubtitleStream { index: 8, order: 4, codec: "hdmv_pgs_subtitle".into(), language: "eng".into(), title: "Forced".into(), is_bitmap: true, is_default: false, is_forced: true },
                SubtitleStream { index: 9, order: 5, codec: "subrip".into(), language: "eng".into(), title: "Commentary".into(), is_bitmap: false, is_default: false, is_forced: false },
                SubtitleStream { index: 10, order: 6, codec: "hdmv_pgs_subtitle".into(), language: "eng".into(), title: "".into(), is_bitmap: true, is_default: false, is_forced: false },
                SubtitleStream { index: 11, order: 7, codec: "subrip".into(), language: "fra".into(), title: "".into(), is_bitmap: false, is_default: false, is_forced: false },
            ],
            attachments: vec![],
            chapter_count: 0,
        };

        let aud = resolve_audio(&media, &movies.config, "mkv", &BTreeMap::new(), 7200.0);
        let kept_aud: Vec<_> = aud.iter().filter(|a| a.ov.keep).collect();
        assert_eq!(kept_aud.len(), 2);
        for a in kept_aud {
            assert_eq!(a.ov.codec, "libopus");
            assert_eq!(a.ov.bitrate_kbps, 128);
            assert_eq!(a.ov.channels, Some(2));
        }

        let subs = resolve_subs(&media, &movies.config, "mkv", &BTreeMap::new());
        let kept_subs: Vec<_> = subs.iter().filter(|s| s.ov.action != SubAction::Drop).collect();
        assert_eq!(kept_subs.len(), 4, "expected 1 forced+1 full each for deu & eng: {kept_subs:?}");
        // Track 4 (deu forced PGS -> OCR), Track 7 (deu full ASS -> SRT), Track 8 (eng forced PGS -> OCR), Track 10 (eng full PGS -> OCR; Commentary track 9 dropped!)
        let ids: Vec<u32> = kept_subs.iter().map(|s| s.src.index).collect();
        assert_eq!(ids, vec![4, 7, 8, 10]);
        assert_eq!(kept_subs[0].ov.action, SubAction::OcrSrt);
        assert_eq!(kept_subs[1].ov.action, SubAction::ConvertSrt);
        assert_eq!(kept_subs[2].ov.action, SubAction::OcrSrt);
        assert_eq!(kept_subs[3].ov.action, SubAction::OcrSrt);
    }
}
