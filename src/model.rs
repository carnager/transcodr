//! Core data types shared by probing, planning, encoding and the UI.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Probed media
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
#[allow(dead_code)] // full probe data, not every field is shown yet
pub struct VideoStream {
    pub index: u32,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub pix_fmt: String,
    pub bit_depth: u32,
    pub bitrate_bps: u64,
    pub color_transfer: String,
    pub color_primaries: String,
    pub is_hdr: bool,
    pub is_dolby_vision: bool,
    /// Dolby Vision profile 5 has no HDR10 base layer: re-encoding gives wrong colors.
    pub dv_profile: Option<u32>,
    pub is_interlaced: bool,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // full probe data, not every field is shown yet
pub struct AudioStream {
    pub index: u32,
    pub codec: String,
    pub language: String,
    pub title: String,
    pub channels: u32,
    pub channel_layout: String,
    pub bitrate_bps: u64,
    pub estimated_bytes: u64,
    pub is_default: bool,
}

#[derive(Debug, Clone)]
pub struct SubtitleStream {
    /// Absolute stream index in the container (`0:<index>`).
    pub index: u32,
    /// Position among subtitle streams only (`0:s:<order>`).
    pub order: u32,
    pub codec: String,
    pub language: String,
    pub title: String,
    pub is_bitmap: bool,
    pub is_default: bool,
    pub is_forced: bool,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // full probe data, not every field is shown yet
pub struct MediaInfo {
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub duration_sec: f64,
    pub bitrate_bps: u64,
    pub format_name: String,
    pub video: Option<VideoStream>,
    pub audio: Vec<AudioStream>,
    pub subtitles: Vec<SubtitleStream>,
    pub attachments: Vec<Attachment>,
    pub chapter_count: u32,
}

/// A file stored inside the container (fonts for styled subtitles, .nfo files, cover art...).
#[derive(Debug, Clone)]
pub struct Attachment {
    pub index: u32,
    pub filename: String,
    pub mimetype: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

// ---------------------------------------------------------------------------
// Encoding configuration (persisted in presets, so every field has a default)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSettings {
    /// copy | libsvtav1 | libx265 | libx264 | hevc_vaapi | h264_vaapi | av1_vaapi | hevc_nvenc | h264_nvenc
    pub codec: String,
    /// crf | bitrate | target_size
    pub rate_control: String,
    pub crf: u32,
    pub bitrate_kbps: u32,
    pub target_size_mb: u32,
    pub encoder_preset: String,
    /// original | 2160p | 1440p | 1080p | 720p | 480p
    pub resolution_cap: String,
    pub ten_bit: bool,
    /// preserve | tonemap_sdr
    pub hdr_mode: String,
    /// source | 23.976 | 24 | 25 | 30 | 60
    pub fps: String,
    /// none | film | animation | grain
    pub tune: String,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            codec: "libx265".into(),
            rate_control: "crf".into(),
            crf: 21,
            bitrate_kbps: 4500,
            target_size_mb: 1500,
            encoder_preset: "medium".into(),
            resolution_cap: "1080p".into(),
            ten_bit: true,
            hdr_mode: "preserve".into(),
            fps: "source".into(),
            tune: "none".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioRules {
    pub keep_languages: Vec<String>,
    pub keep_all_if_none_matched: bool,
    /// smart_compact | copy_all | transcode_all
    pub policy: String,
    /// libopus | aac | ac3 | flac
    pub transcode_codec: String,
    pub stereo_kbps: u32,
    pub surround_kbps: u32,
    pub huge_threshold_kbps: u32,
    pub downmix_to_stereo: bool,
}

impl Default for AudioRules {
    fn default() -> Self {
        Self {
            keep_languages: vec!["deu".into(), "eng".into()],
            keep_all_if_none_matched: true,
            policy: "smart_compact".into(),
            transcode_codec: "libopus".into(),
            stereo_kbps: 160,
            surround_kbps: 320,
            huge_threshold_kbps: 1000,
            downmix_to_stereo: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubtitleRules {
    pub keep_languages: Vec<String>,
    pub keep_forced_any_language: bool,
    /// smart_text | copy_all | drop_all
    pub policy: String,
    pub convert_text_to_srt: bool,
    pub ocr_bitmap: bool,
    pub ocr: OcrOptions,
    pub keep_original_on_ocr_fail: bool,
    /// Keep at most one forced and one full subtitle track per language.
    pub one_per_language: bool,
}

impl Default for SubtitleRules {
    fn default() -> Self {
        Self {
            keep_languages: vec!["deu".into(), "eng".into()],
            keep_forced_any_language: false,
            policy: "smart_text".into(),
            convert_text_to_srt: false,
            ocr_bitmap: true,
            ocr: OcrOptions::default(),
            keep_original_on_ocr_fail: true,
            one_per_language: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OcrEngine {
    Codex,
    Claude,
    Gemini,
    Tesseract,
}

impl OcrEngine {
    pub const ALL: [OcrEngine; 4] = [Self::Claude, Self::Codex, Self::Gemini, Self::Tesseract];
    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
            Self::Tesseract => "tesseract",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex CLI",
            Self::Claude => "Claude CLI",
            Self::Gemini => "Gemini CLI",
            Self::Tesseract => "Tesseract (offline)",
        }
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.id() == s)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrOptions {
    pub engine: OcrEngine,
    /// Optional model name passed to the CLI; empty = CLI default.
    pub model: String,
    pub batch_size: usize,
    pub context_lines: usize,
    /// How many batches are sent to the engine at the same time.
    pub parallel: usize,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self { engine: OcrEngine::Claude, model: String::new(), batch_size: 20, context_lines: 3, parallel: 4 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterSettings {
    pub auto_crop: bool,
    pub manual_crop: Option<CropRect>,
    /// off | auto | on
    pub deinterlace: String,
    /// off | light | medium
    pub denoise: String,
}

impl Default for FilterSettings {
    fn default() -> Self {
        Self { auto_crop: true, manual_crop: None, deinterlace: "auto".into(), denoise: "off".into() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSettings {
    /// mkv | mp4 | webm
    pub container: String,
    /// Empty = next to the source file.
    pub output_dir: String,
    /// Placeholders: {name} {res} {codec}
    pub filename_template: String,
    pub keep_chapters: bool,
    pub keep_metadata: bool,
    pub overwrite_existing: bool,
    pub extra_ffmpeg_args: String,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            container: "mkv".into(),
            output_dir: String::new(),
            filename_template: "{name}.{res}.{codec}".into(),
            keep_chapters: true,
            keep_metadata: true,
            overwrite_existing: false,
            extra_ffmpeg_args: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EncodingConfig {
    pub video: VideoSettings,
    pub audio: AudioRules,
    pub subtitles: SubtitleRules,
    pub filters: FilterSettings,
    pub output: OutputSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub built_in: bool,
    #[serde(default)]
    pub config: EncodingConfig,
}

// ---------------------------------------------------------------------------
// Per-job state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct AudioOverride {
    pub keep: bool,
    /// copy | libopus | aac | ac3 | flac
    pub codec: String,
    pub bitrate_kbps: u32,
    /// None = keep source channel count
    pub channels: Option<u32>,
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubAction {
    Copy,
    ConvertSrt,
    OcrSrt,
    Burn,
    Drop,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubOverride {
    pub action: SubAction,
    pub is_default: bool,
    pub is_forced: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Trim {
    pub start: Option<f64>,
    pub end: Option<f64>,
}

impl Trim {
    pub fn is_set(&self) -> bool {
        self.start.is_some_and(|s| s > 0.05) || self.end.is_some()
    }
    /// Resolved (start, end) in seconds for a given media duration.
    pub fn range(&self, duration: f64) -> (f64, f64) {
        let s = self.start.unwrap_or(0.0).clamp(0.0, duration.max(0.0));
        let e = self.end.unwrap_or(duration).clamp(s, duration.max(s));
        (s, e)
    }
}

/// Everything the planner needs for one file. A running job gets a frozen copy.
#[derive(Debug, Clone)]
pub struct JobSettings {
    pub preset_id: String,
    pub config: EncodingConfig,
    pub audio_overrides: BTreeMap<u32, AudioOverride>,
    pub sub_overrides: BTreeMap<u32, SubOverride>,
    pub trim: Trim,
    pub detected_crop: Option<CropRect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Ready,
    Ocr,
    Encoding,
    Verifying,
    Done,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Ocr | Self::Encoding | Self::Verifying)
    }
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

pub fn format_bytes(n: u64) -> String {
    let mut v = n as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if v < 1024.0 || unit == "TB" {
            return match unit {
                "B" | "KB" => format!("{v:.0} {unit}"),
                _ if v < 10.0 => format!("{v:.2} {unit}"),
                _ => format!("{v:.1} {unit}"),
            };
        }
        v /= 1024.0;
    }
    unreachable!()
}

pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".into();
    }
    let t = secs.round() as u64;
    let (h, m, s) = (t / 3600, (t % 3600) / 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// Normalise a language tag to ISO 639-2/B-ish three-letter codes used throughout the app.
/// Handles 2-letter codes, B/T variants, English names and BCP-47 tags like `en-US`.
pub fn normalize_lang(raw: &str) -> String {
    let v = raw.trim().to_lowercase();
    if v.is_empty() {
        return "und".into();
    }
    let primary = v.split(['-', '_']).next().unwrap_or(&v);
    let mapped = match primary {
        "de" | "ger" | "deu" | "german" | "deutsch" => "deu",
        "en" | "eng" | "english" => "eng",
        "fr" | "fre" | "fra" | "french" => "fra",
        "es" | "spa" | "spanish" => "spa",
        "it" | "ita" | "italian" => "ita",
        "ja" | "jpn" | "japanese" => "jpn",
        "ko" | "kor" | "korean" => "kor",
        "zh" | "chi" | "zho" | "chinese" => "zho",
        "ru" | "rus" | "russian" => "rus",
        "nl" | "dut" | "nld" | "dutch" => "nld",
        "pt" | "por" | "portuguese" => "por",
        "pl" | "pol" | "polish" => "pol",
        "tr" | "tur" | "turkish" => "tur",
        "sv" | "swe" | "swedish" => "swe",
        "da" | "dan" | "danish" => "dan",
        "no" | "nor" | "nb" | "nob" | "norwegian" => "nor",
        "fi" | "fin" | "finnish" => "fin",
        "cs" | "cze" | "ces" | "czech" => "cze",
        "el" | "gre" | "ell" | "greek" => "gre",
        "hu" | "hun" | "hungarian" => "hun",
        "ro" | "rum" | "ron" | "romanian" => "rum",
        "ar" | "ara" | "arabic" => "ara",
        "he" | "heb" | "hebrew" => "heb",
        "hi" | "hin" | "hindi" => "hin",
        "und" | "unknown" => "und",
        other if other.len() == 3 => return other.to_string(),
        _ => "und",
    };
    mapped.into()
}

pub fn lang_name(code: &str) -> String {
    let name = match code {
        "deu" => "German",
        "eng" => "English",
        "fra" => "French",
        "spa" => "Spanish",
        "ita" => "Italian",
        "jpn" => "Japanese",
        "kor" => "Korean",
        "zho" => "Chinese",
        "rus" => "Russian",
        "nld" => "Dutch",
        "por" => "Portuguese",
        "pol" => "Polish",
        "tur" => "Turkish",
        "swe" => "Swedish",
        "dan" => "Danish",
        "nor" => "Norwegian",
        "fin" => "Finnish",
        "cze" => "Czech",
        "gre" => "Greek",
        "hun" => "Hungarian",
        "rum" => "Romanian",
        "ara" => "Arabic",
        "heb" => "Hebrew",
        "hin" => "Hindi",
        "und" => "Unknown",
        other => return other.to_uppercase(),
    };
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lang_normalisation() {
        assert_eq!(normalize_lang("en-US"), "eng");
        assert_eq!(normalize_lang("ger"), "deu");
        assert_eq!(normalize_lang(""), "und");
        assert_eq!(normalize_lang("ces"), "cze");
        assert_eq!(normalize_lang("xx"), "und");
    }

    #[test]
    fn trim_range_clamps() {
        let t = Trim { start: Some(-3.0), end: Some(500.0) };
        assert_eq!(t.range(100.0), (0.0, 100.0));
        let t = Trim { start: Some(50.0), end: Some(20.0) };
        assert_eq!(t.range(100.0), (50.0, 50.0));
    }

    #[test]
    fn old_preset_json_still_loads() {
        let cfg: EncodingConfig = serde_json::from_str(r#"{"video":{"crf":18,"unknown_field":1}}"#).unwrap();
        assert_eq!(cfg.video.crf, 18);
        assert_eq!(cfg.video.codec, "libx265");
    }
}
