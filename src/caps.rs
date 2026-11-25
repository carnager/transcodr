//! What this machine can do: encoders, VAAPI, VMAF, OCR tools.

use crate::model::OcrEngine;
use crate::proc::{self, Cancel};
use std::collections::BTreeMap;
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct Caps {
    pub ffmpeg_version: String,
    pub encoders: BTreeMap<String, bool>,
    pub has_libvmaf: bool,
    pub has_zscale: bool,
    pub vaapi_device: Option<String>,
    pub tools: BTreeMap<String, bool>,
}

impl Caps {
    pub fn has_encoder(&self, e: &str) -> bool {
        self.encoders.get(e).copied().unwrap_or(false)
    }
    pub fn has_tool(&self, t: &str) -> bool {
        self.tools.get(t).copied().unwrap_or(false)
    }
    pub fn has_ocr_engine(&self, e: OcrEngine) -> bool {
        self.has_tool(e.id())
    }
}

const WANTED: &[&str] = &[
    "libsvtav1", "libx265", "libx264", "hevc_vaapi", "h264_vaapi", "av1_vaapi", "hevc_nvenc", "h264_nvenc",
    "libopus", "aac", "ac3", "flac",
];

fn quick(cmd: &mut Command) -> String {
    proc::run(cmd, &Cancel::new(), Some(Duration::from_secs(8)))
        .map(|o| o.stdout + "\n" + &o.stderr)
        .unwrap_or_default()
}

pub fn detect() -> Caps {
    let mut c = Caps::default();
    let ver = quick(Command::new("ffmpeg").arg("-version"));
    c.ffmpeg_version = ver
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("ffmpeg version "))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or("not found")
        .to_string();

    let enc = quick(Command::new("ffmpeg").args(["-hide_banner", "-encoders"]));
    let enc_names: Vec<&str> = enc.lines().filter_map(|l| l.split_whitespace().nth(1)).collect();
    for e in WANTED {
        c.encoders.insert(e.to_string(), enc_names.contains(e));
    }

    let flt = quick(Command::new("ffmpeg").args(["-hide_banner", "-filters"]));
    let flt_names: Vec<&str> = flt.lines().filter_map(|l| l.split_whitespace().nth(1)).collect();
    c.has_libvmaf = flt_names.contains(&"libvmaf");
    c.has_zscale = flt_names.contains(&"zscale");

    c.vaapi_device = ["/dev/dri/renderD128", "/dev/dri/renderD129"]
        .iter()
        .find(|d| std::fs::OpenOptions::new().read(true).write(true).open(d).is_ok())
        .map(|d| d.to_string());

    match &c.vaapi_device {
        None => {
            for e in ["hevc_vaapi", "h264_vaapi", "av1_vaapi"] {
                c.encoders.insert(e.into(), false);
            }
        }
        Some(dev) if proc::which("vainfo") => {
            let va = quick(Command::new("vainfo").args(["--display", "drm", "--device", dev]));
            for (enc, profile) in [("hevc_vaapi", "VAProfileHEVC"), ("h264_vaapi", "VAProfileH264"), ("av1_vaapi", "VAProfileAV1")] {
                let hw = va.lines().any(|l| l.contains(profile) && l.contains("VAEntrypointEnc"));
                let sw = c.has_encoder(enc);
                c.encoders.insert(enc.into(), sw && hw);
            }
        }
        Some(_) => {}
    }

    if !std::path::Path::new("/dev/nvidiactl").exists() {
        c.encoders.insert("hevc_nvenc".into(), false);
        c.encoders.insert("h264_nvenc".into(), false);
    }

    for t in ["ffmpeg", "ffprobe", "mkvextract", "codex", "claude", "gemini", "tesseract"] {
        c.tools.insert(t.into(), proc::which(t));
    }
    c
}
