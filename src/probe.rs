//! ffprobe wrapper: turns a file into `MediaInfo`.

use crate::model::*;
use crate::proc::{self, Cancel};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "mov", "avi", "webm", "ts", "m2ts", "mts", "wmv", "flv", "mpg", "mpeg", "vob", "ogv",
];

const BITMAP_SUBS: &[&str] = &["hdmv_pgs_subtitle", "pgssub", "dvd_subtitle", "dvdsub", "dvb_subtitle", "dvbsub", "xsub"];

pub fn is_video_file(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Recursively collect video files below `dir`, sorted, skipping hidden entries.
pub fn scan_dir(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if is_video_file(&p) {
                out.push(p.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

fn s(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(x) => x.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn num<T: std::str::FromStr>(v: &Value, k: &str) -> Option<T> {
    s(v, k).parse().ok()
}

fn tag(v: &Value, k: &str) -> String {
    let tags = &v["tags"];
    if let Value::Object(m) = tags {
        for (key, val) in m {
            if key.eq_ignore_ascii_case(k) {
                return val.as_str().unwrap_or_default().to_string();
            }
        }
    }
    String::new()
}

/// mkvmerge writes statistics tags like `BPS` / `BPS-eng`.
fn tag_prefixed(v: &Value, prefix: &str) -> Option<u64> {
    if let Value::Object(m) = &v["tags"] {
        for (key, val) in m {
            let ku = key.to_ascii_uppercase();
            if (ku == prefix || ku.starts_with(&format!("{prefix}-")))
                && let Some(n) = val.as_str().and_then(|x| x.parse().ok()) {
                    return Some(n);
                }
        }
    }
    None
}

fn parse_rate(r: &str) -> Option<f64> {
    let (n, d) = r.split_once('/').unwrap_or((r, "1"));
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    (d > 0.0 && n > 0.0).then_some(n / d)
}

fn disp(v: &Value, k: &str) -> bool {
    v["disposition"][k].as_i64().unwrap_or(0) == 1
}

pub fn probe(path: &str) -> Result<MediaInfo> {
    let p = std::fs::canonicalize(path).with_context(|| format!("file not found: {path}"))?;
    if !p.is_file() {
        bail!("not a file: {}", p.display());
    }
    let out = proc::run(
        Command::new("ffprobe")
            .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams", "-show_chapters"])
            .arg(&p),
        &Cancel::new(),
        Some(Duration::from_secs(60)),
    )?;
    if !out.ok() || out.stdout.trim().is_empty() {
        bail!("ffprobe could not read the file: {}", out.tail(300));
    }
    let data: Value = serde_json::from_str(&out.stdout).context("ffprobe returned invalid JSON")?;
    parse_probe_json(&p.to_string_lossy(), &data, std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0))
}

pub fn parse_probe_json(path: &str, data: &Value, fs_size: u64) -> Result<MediaInfo> {
    let fmt = &data["format"];
    let size_bytes = num::<u64>(fmt, "size").unwrap_or(fs_size);
    let duration_sec = num::<f64>(fmt, "duration").unwrap_or(0.0);
    let mut bitrate_bps = num::<u64>(fmt, "bit_rate").unwrap_or(0);
    if bitrate_bps == 0 && duration_sec > 0.0 {
        bitrate_bps = (size_bytes as f64 * 8.0 / duration_sec) as u64;
    }

    let mut video: Option<VideoStream> = None;
    let mut audio = Vec::new();
    let mut subtitles = Vec::new();
    let mut attachments = Vec::new();
    let empty = vec![];
    let streams = data["streams"].as_array().unwrap_or(&empty);

    for st in streams {
        let index = st["index"].as_u64().unwrap_or(0) as u32;
        let codec = s(st, "codec_name").to_lowercase();
        match st["codec_type"].as_str().unwrap_or("") {
            "video" if !disp(st, "attached_pic") && video.is_none() => {
                let transfer = s(st, "color_transfer").to_lowercase();
                let primaries = s(st, "color_primaries").to_lowercase();
                let pix_fmt = s(st, "pix_fmt");
                let field_order = s(st, "field_order").to_lowercase();
                let mut dv_profile = None;
                if let Some(sd) = st["side_data_list"].as_array() {
                    for d in sd {
                        if s(d, "side_data_type").contains("DOVI") {
                            dv_profile = d["dv_profile"].as_u64().map(|x| x as u32);
                        }
                    }
                }
                let fps = parse_rate(&s(st, "avg_frame_rate"))
                    .filter(|f| *f <= 240.0)
                    .or_else(|| parse_rate(&s(st, "r_frame_rate")))
                    .unwrap_or(24.0);
                let bit_depth = num::<u32>(st, "bits_per_raw_sample").unwrap_or_else(|| {
                    if pix_fmt.contains("12") {
                        12
                    } else if pix_fmt.contains("10") || pix_fmt.contains("p010") {
                        10
                    } else {
                        8
                    }
                });
                video = Some(VideoStream {
                    index,
                    codec,
                    width: st["width"].as_u64().unwrap_or(0) as u32,
                    height: st["height"].as_u64().unwrap_or(0) as u32,
                    fps,
                    pix_fmt,
                    bit_depth,
                    bitrate_bps: num::<u64>(st, "bit_rate").or_else(|| tag_prefixed(st, "BPS")).unwrap_or(0),
                    is_hdr: matches!(transfer.as_str(), "smpte2084" | "arib-std-b67") || dv_profile.is_some(),
                    is_dolby_vision: dv_profile.is_some(),
                    dv_profile,
                    color_transfer: transfer,
                    color_primaries: primaries,
                    is_interlaced: !matches!(field_order.as_str(), "" | "progressive" | "unknown"),
                });
            }
            "audio" => {
                let channels = st["channels"].as_u64().unwrap_or(2) as u32;
                let mut bitrate = num::<u64>(st, "bit_rate").or_else(|| tag_prefixed(st, "BPS")).unwrap_or(0);
                let estimated_bytes = tag_prefixed(st, "NUMBER_OF_BYTES").unwrap_or_else(|| {
                    if bitrate == 0 {
                        bitrate = fallback_audio_kbps(&codec, channels) * 1000;
                    }
                    (bitrate as f64 / 8.0 * duration_sec) as u64
                });
                if bitrate == 0 && duration_sec > 0.0 {
                    bitrate = (estimated_bytes as f64 * 8.0 / duration_sec) as u64;
                }
                let layout = s(st, "channel_layout");
                audio.push(AudioStream {
                    index,
                    language: normalize_lang(&tag(st, "language")),
                    title: tag(st, "title"),
                    channels,
                    channel_layout: if layout.is_empty() { format!("{channels}ch") } else { layout },
                    bitrate_bps: bitrate,
                    estimated_bytes,
                    is_default: disp(st, "default"),
                    codec,
                });
            }
            "subtitle" => {
                let title = tag(st, "title");
                let is_forced = disp(st, "forced") || title.to_ascii_lowercase().contains("forced");
                subtitles.push(SubtitleStream {
                    index,
                    order: subtitles.len() as u32,
                    is_bitmap: BITMAP_SUBS.contains(&codec.as_str()),
                    language: normalize_lang(&tag(st, "language")),
                    title,
                    is_default: disp(st, "default"),
                    is_forced,
                    codec,
                });
            }
            "attachment" => attachments.push(Attachment { index, filename: tag(st, "filename"), mimetype: tag(st, "mimetype") }),
            _ => {}
        }
    }

    if let Some(v) = video.as_mut()
        && v.bitrate_bps == 0 && bitrate_bps > 0 {
            let a: u64 = audio.iter().map(|a| a.bitrate_bps).sum();
            v.bitrate_bps = bitrate_bps.saturating_sub(a).max(100_000);
        }

    let file_name = Path::new(path).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(MediaInfo {
        path: path.to_string(),
        file_name,
        size_bytes,
        duration_sec,
        bitrate_bps,
        format_name: s(fmt, "format_name"),
        video,
        audio,
        subtitles,
        attachments,
        chapter_count: data["chapters"].as_array().map(|c| c.len() as u32).unwrap_or(0),
    })
}

fn fallback_audio_kbps(codec: &str, ch: u32) -> u64 {
    let surround = ch > 2;
    match codec {
        "truehd" | "mlp" => 3200,
        "dts" | "dca" => 1509,
        "flac" => 1800,
        c if c.starts_with("pcm_") => 768 * ch as u64,
        "eac3" => if surround { 640 } else { 256 },
        "ac3" => if surround { 448 } else { 192 },
        "aac" => if surround { 256 } else { 160 },
        "opus" => if surround { 256 } else { 128 },
        _ => if surround { 384 } else { 160 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_streams() {
        let data = json!({
            "format": {"duration": "100.0", "size": "1000000", "bit_rate": "80000", "format_name": "matroska,webm"},
            "streams": [
                {"index": 0, "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160,
                 "avg_frame_rate": "24000/1001", "pix_fmt": "yuv420p10le", "color_transfer": "smpte2084",
                 "side_data_list": [{"side_data_type": "DOVI configuration record", "dv_profile": 8}]},
                {"index": 1, "codec_type": "audio", "codec_name": "truehd", "channels": 8,
                 "tags": {"language": "ger", "BPS-eng": "4000000"}},
                {"index": 2, "codec_type": "subtitle", "codec_name": "hdmv_pgs_subtitle",
                 "tags": {"language": "en-US"}, "disposition": {"forced": 1}},
                {"index": 3, "codec_type": "attachment", "codec_name": "ttf"},
                {"index": 4, "codec_type": "video", "codec_name": "mjpeg", "disposition": {"attached_pic": 1}}
            ]
        });
        let m = parse_probe_json("/x/a.mkv", &data, 0).unwrap();
        let v = m.video.unwrap();
        assert_eq!(v.index, 0);
        assert!(v.is_hdr && v.is_dolby_vision);
        assert_eq!(v.dv_profile, Some(8));
        assert_eq!(v.bit_depth, 10);
        assert!((v.fps - 23.976).abs() < 0.01);
        assert_eq!(m.audio[0].language, "deu");
        assert_eq!(m.audio[0].bitrate_bps, 4_000_000);
        assert!(m.subtitles[0].is_bitmap && m.subtitles[0].is_forced);
        assert_eq!(m.subtitles[0].language, "eng");
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.file_name, "a.mkv");
    }
}
