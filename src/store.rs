//! Persistent state: user presets and app settings, written atomically.

use crate::model::*;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"))
        .join("transcodr")
}

pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache"))
        .join("transcodr")
}

/// Write via temp file + fsync + rename so a crash never leaves a half-written file.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().context("path has no parent")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp", path.file_name().unwrap().to_string_lossy()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Load JSON; if it's corrupt, move it aside (never overwrite the user's data) and report.
fn load_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> (T, Option<String>) {
    let Ok(text) = std::fs::read_to_string(path) else { return (T::default(), None) };
    match serde_json::from_str(&text) {
        Ok(v) => (v, None),
        Err(e) => {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let aside = path.with_extension(format!("corrupt-{stamp}.json"));
            let _ = std::fs::rename(path, &aside);
            (T::default(), Some(format!("{} was unreadable ({e}); moved to {}", path.display(), aside.display())))
        }
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// system | light | dark
    pub theme: String,
    pub last_preset: String,
    pub last_dir: String,
    /// Output folder for newly added files; empty = next to the source.
    pub last_output_dir: String,
    pub window_width: i32,
    pub window_height: i32,
    pub notify_when_done: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            last_preset: "movies".into(),
            last_dir: String::new(),
            last_output_dir: String::new(),
            window_width: 1280,
            window_height: 820,
            notify_when_done: true,
        }
    }
}

impl Settings {
    fn path() -> PathBuf {
        config_dir().join("settings.json")
    }
    pub fn load() -> (Self, Option<String>) {
        load_json(&Self::path())
    }
    pub fn save(&self) -> Result<()> {
        write_atomic(&Self::path(), serde_json::to_string_pretty(self)?.as_bytes())
    }
}

// ---------------------------------------------------------------------------
// Presets
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
struct PresetFile {
    #[serde(default)]
    presets: Vec<Preset>,
}

pub struct PresetStore {
    presets: Vec<Preset>,
    path: PathBuf,
}

fn preset(id: &str, name: &str, desc: &str, f: impl FnOnce(&mut EncodingConfig)) -> Preset {
    let mut config = EncodingConfig::default();
    f(&mut config);
    Preset { id: id.into(), name: name.into(), description: desc.into(), built_in: true, config }
}

fn apply_popcorn_audio_subs(c: &mut EncodingConfig) {
    c.audio.keep_languages = vec!["deu".into(), "eng".into()];
    c.audio.policy = "transcode_all".into();
    c.audio.transcode_codec = "libopus".into();
    c.audio.downmix_to_stereo = true;
    c.audio.stereo_kbps = 128;

    c.subtitles.keep_languages = vec!["deu".into(), "eng".into()];
    c.subtitles.keep_forced_any_language = false;
    c.subtitles.policy = "smart_text".into();
    c.subtitles.convert_text_to_srt = true;
    c.subtitles.ocr_bitmap = true;
    c.subtitles.ocr.engine = OcrEngine::Claude;
    c.subtitles.one_per_language = true;
}

/// Built-ins live in code so improvements reach existing users; they're never written to disk.
pub fn builtin_presets() -> Vec<Preset> {
    vec![
        preset(
            "movies",
            "Movies · HEVC 1080p",
            "x265 10-bit 1080p CRF 21, DEU/ENG Opus stereo 128k, 1 forced + 1 full DEU/ENG SRT (Claude OCR)",
            |c| {
                c.video.codec = "libx265".into();
                c.video.resolution_cap = "1080p".into();
                c.video.crf = 21;
                c.video.ten_bit = true;
                apply_popcorn_audio_subs(c);
            },
        ),
        preset(
            "tvshows",
            "TV Shows · HEVC 720p",
            "x265 10-bit 720p CRF 22, DEU/ENG Opus stereo 128k, 1 forced + 1 full DEU/ENG SRT (Claude OCR)",
            |c| {
                c.video.codec = "libx265".into();
                c.video.resolution_cap = "720p".into();
                c.video.crf = 22;
                c.video.ten_bit = true;
                apply_popcorn_audio_subs(c);
            },
        ),
        preset("gpu-hevc", "Fast · GPU HEVC", "VAAPI hardware HEVC — much faster, somewhat larger files", |c| {
            c.video.codec = "hevc_vaapi".into();
            c.video.crf = 24;
        }),
        preset("archive-av1", "Archive · AV1 original res", "SVT-AV1 10-bit preset 4, CRF 24, no downscaling", |c| {
            c.video.codec = "libsvtav1".into();
            c.video.encoder_preset = "4".into();
            c.video.crf = 24;
            c.video.resolution_cap = "original".into();
            c.video.tune = "grain".into();
        }),
        preset("compat-h264", "Compatible · H.264 MP4", "Plays everywhere: 8-bit H.264, AAC, HDR tone-mapped, text subs", |c| {
            c.video.codec = "libx264".into();
            c.video.crf = 20;
            c.video.ten_bit = false;
            c.video.hdr_mode = "tonemap_sdr".into();
            c.audio.transcode_codec = "aac".into();
            c.output.container = "mp4".into();
        }),
        preset("remux", "Remux · clean up only", "Copy video; shrink huge audio, drop unwanted languages, OCR picture subs", |c| {
            c.video.codec = "copy".into();
            c.video.resolution_cap = "original".into();
            c.output.filename_template = "{name}.clean".into();
        }),
    ]
}

impl PresetStore {
    /// Returns the store and an optional warning to show the user.
    pub fn load() -> (Self, Option<String>) {
        let path = config_dir().join("user-presets.json");
        let (file, warn): (PresetFile, _) = load_json(&path);
        let mut presets = builtin_presets();
        for p in file.presets {
            if !presets.iter().any(|b| b.id == p.id) {
                presets.push(Preset { built_in: false, ..p });
            }
        }
        (Self { presets, path }, warn)
    }

    pub fn all(&self) -> &[Preset] {
        &self.presets
    }

    pub fn get(&self, id: &str) -> Option<&Preset> {
        let canonical = match id.trim().to_ascii_lowercase().as_str() {
            "library-hevc" | "movie" | "movies" => "movies",
            "tv-hevc-720" | "tv" | "tvshow" | "tvshows" | "show" | "shows" => "tvshows",
            _ => id,
        };
        self.presets.iter().find(|p| p.id == canonical || p.id == id)
    }

    fn save(&self) -> Result<()> {
        let file = PresetFile { presets: self.presets.iter().filter(|p| !p.built_in).cloned().collect() };
        write_atomic(&self.path, serde_json::to_string_pretty(&file)?.as_bytes())
    }

    pub fn create(&mut self, name: &str, config: EncodingConfig) -> Result<String> {
        let base: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let base = base.trim_matches('-').to_string();
        let base = if base.is_empty() { "preset".to_string() } else { base };
        let mut id = base.clone();
        let mut n = 2;
        while self.get(&id).is_some() {
            id = format!("{base}-{n}");
            n += 1;
        }
        self.presets.push(Preset { id: id.clone(), name: name.trim().into(), description: "Custom preset".into(), built_in: false, config });
        self.save()?;
        Ok(id)
    }

    pub fn update(&mut self, id: &str, config: EncodingConfig) -> Result<()> {
        let p = self.presets.iter_mut().find(|p| p.id == id && !p.built_in).context("built-in presets can't be changed")?;
        p.config = config;
        self.save()
    }

    pub fn delete(&mut self, id: &str) -> Result<()> {
        self.presets.retain(|p| p.id != id || p.built_in);
        self.save()
    }
}
