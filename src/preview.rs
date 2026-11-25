//! Frame grabs for the scrubber and the before/after quality comparison.

use crate::caps::Caps;
use crate::model::*;
use crate::plan;
use crate::proc::{self, Cancel};
use crate::store::cache_dir;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

fn frames_dir() -> PathBuf {
    cache_dir().join("frames")
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

fn mtime(p: &str) -> u64 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// Grab one frame as JPEG (cached by path + mtime + timestamp).
pub fn frame(path: &str, ts: f64, max_w: u32, cancel: &Cancel) -> Result<PathBuf> {
    let key = fnv(&format!("{path}|{}|{ts:.2}|{max_w}", mtime(path)));
    let out = frames_dir().join(format!("{key:016x}.jpg"));
    if out.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        return Ok(out);
    }
    std::fs::create_dir_all(frames_dir())?;
    let tmp = out.with_extension("tmp.jpg");
    let res = proc::run(
        Command::new("ffmpeg")
            .args(["-hide_banner", "-nostdin", "-y", "-ss", &format!("{:.3}", ts.max(0.0)), "-i", path])
            .args(["-map", "0:v:0", "-frames:v", "1", "-vf", &format!("scale='min({max_w},iw)':-2"), "-q:v", "3"])
            .arg(&tmp),
        cancel,
        Some(Duration::from_secs(20)),
    )?;
    if !res.ok() || !tmp.exists() {
        bail!("couldn't grab a frame: {}", res.tail(200));
    }
    std::fs::rename(&tmp, &out)?;
    Ok(out)
}

/// Delete cached frames and compare runs older than a week.
pub fn cleanup_cache() {
    let week = Duration::from_secs(7 * 86400);
    for dir in [frames_dir(), cache_dir().join("compare")] {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > week);
            if old {
                let p = e.path();
                let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            }
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Comparison {
    pub start: f64,
    pub duration: f64,
    pub before_png: PathBuf,
    pub after_png: PathBuf,
    pub clip: PathBuf,
    pub vmaf: Option<f64>,
    pub ssim: Option<f64>,
    pub projected_video_bytes: u64,
    pub source_video_bytes: u64,
    pub encode_secs: f64,
    pub work_dir: PathBuf,
}

/// Encode a short sample with the job's real video pipeline and measure it.
pub fn compare(media: &MediaInfo, job: &JobSettings, caps: &Caps, at: f64, secs: f64, cancel: &Cancel, progress: &mut dyn FnMut(&str)) -> Result<Comparison> {
    let v = media.video.as_ref().context("no video stream")?;
    if job.config.video.codec == "copy" {
        bail!("Video is set to Copy — there's nothing to compare.");
    }
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    let crop = plan::effective_crop(media, &job.config, job.detected_crop);
    // The sample is always written as MKV so any codec fits.
    let vp = plan::video_pipeline(media, &job.config, "mkv", crop, caps, &mut warnings, &mut errors);
    if let Some(e) = errors.first() {
        bail!("{e}");
    }

    let dur = secs.min((media.duration_sec - 0.5).max(1.0));
    let start = at.clamp(0.0, (media.duration_sec - dur).max(0.0));
    let work = cache_dir().join("compare").join(format!("{:016x}", fnv(&format!("{}|{start}|{:?}", media.path, Instant::now()))));
    std::fs::create_dir_all(&work)?;
    let reference = work.join("reference.mkv");
    let clip = work.join("encoded.mkv");
    let ss = format!("{start:.3}");
    let t = format!("{dur:.3}");
    let map = format!("0:{}", v.index);

    // Reference: same crop/deinterlace/tonemap as the encode (no scaling), near-lossless.
    progress("Cutting the reference sample");
    let mut ref_filters: Vec<String> = vp.filters.iter().filter(|f| !f.starts_with("scale=") && !f.starts_with("hqdn3d")).cloned().collect();
    ref_filters.push("format=yuv420p".into());
    let r = proc::run(
        Command::new("ffmpeg")
            .args(["-hide_banner", "-nostdin", "-y", "-ss", &ss, "-i", &media.path, "-t", &t, "-map", &map, "-an", "-sn"])
            .args(["-vf", &ref_filters.join(","), "-c:v", "libx264", "-preset", "ultrafast", "-qp", "0"])
            .arg(&reference),
        cancel,
        Some(Duration::from_secs(300)),
    )?;
    if !r.ok() {
        bail!("reference sample failed: {}", r.tail(300));
    }

    progress(&format!("Encoding {dur:.0}s with {} — this is the slow part", plan::codec_short(&vp.video.codec)));
    let t_enc = Instant::now();
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-y"]).args(&vp.pre_input).args(["-ss", &ss, "-i", &media.path, "-t", &t, "-map", &map, "-an", "-sn"]);
    let chain: Vec<String> = vp.filters.iter().cloned().chain(vp.hw_upload.iter().cloned()).collect();
    if !chain.is_empty() {
        cmd.args(["-vf", &chain.join(",")]);
    }
    let mut codec_args = vp.codec_args.clone();
    if vp.video.rate_control == "target_size" {
        let kbps = (vp.video.target_size_mb as f64 * 8388.608 * 0.9 / media.duration_sec.max(1.0)).max(200.0) as u64;
        codec_args.extend(["-b:v".into(), format!("{kbps}k")]);
    }
    cmd.args(&codec_args).arg(&clip);
    let e = proc::run(&mut cmd, cancel, Some(Duration::from_secs(900)))?;
    if !e.ok() {
        bail!("sample encode failed: {}", e.tail(400));
    }
    let encode_secs = t_enc.elapsed().as_secs_f64();

    progress("Grabbing matching frames");
    let before_png = work.join("before.png");
    let after_png = work.join("after.png");
    let mid = format!("{:.3}", dur / 2.0);
    for (src, dst, scale) in [(&reference, &before_png, "scale='min(1920,iw)':-2".to_string()), (&clip, &after_png, String::new())] {
        let scale = if scale.is_empty() {
            // Match the before frame exactly so the split view lines up pixel for pixel.
            let (bw, bh) = png_size(&before_png).unwrap_or((1280, 720));
            format!("scale={bw}:{bh}:flags=bicubic")
        } else {
            scale
        };
        proc::run(
            Command::new("ffmpeg").args(["-hide_banner", "-nostdin", "-y", "-ss", &mid, "-i"]).arg(src).args(["-frames:v", "1", "-vf", &scale]).arg(dst),
            cancel,
            Some(Duration::from_secs(30)),
        )?;
    }

    progress("Measuring quality (VMAF / SSIM)");
    let graph = if caps.has_libvmaf {
        "[1:v]split[r1][r2];[0:v][r1]scale=rw:rh:flags=bicubic,format=yuv420p,split[d1][d2];[r2]split[r3][r4];[d1][r3]libvmaf=n_subsample=2;[d2][r4]ssim"
    } else {
        "[1:v]split[r1][r2];[0:v][r1]scale=rw:rh:flags=bicubic,format=yuv420p[d];[d][r2]ssim"
    };
    let q = proc::run(
        Command::new("ffmpeg").args(["-hide_banner", "-nostdin", "-i"]).arg(&clip).arg("-i").arg(&reference).args(["-lavfi", graph, "-f", "null", "-"]),
        cancel,
        Some(Duration::from_secs(600)),
    )?;
    let vmaf = q.stderr.split("VMAF score:").nth(1).and_then(|s| s.split_whitespace().next()).and_then(|s| s.parse().ok());
    let ssim = q.stderr.rsplit("All:").next().filter(|_| q.stderr.contains("All:")).and_then(|s| s.split_whitespace().next()).and_then(|s| s.parse().ok());

    let sample_bytes = std::fs::metadata(&clip)?.len();
    let src_bps = if v.bitrate_bps > 0 { v.bitrate_bps } else { media.bitrate_bps };
    let source_video_bytes = (src_bps as f64 / 8.0 * media.duration_sec) as u64;
    let projected_video_bytes = (sample_bytes as f64 / dur * media.duration_sec) as u64;
    let _ = std::fs::remove_file(&reference);

    Ok(Comparison { start, duration: dur, before_png, after_png, clip, vmaf, ssim, projected_video_bytes, source_video_bytes, encode_secs, work_dir: work })
}

fn png_size(p: &Path) -> Option<(u32, u32)> {
    let b = std::fs::read(p).ok()?;
    (b.len() >= 24 && &b[1..4] == b"PNG").then(|| (u32::from_be_bytes(b[16..20].try_into().unwrap()), u32::from_be_bytes(b[20..24].try_into().unwrap())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn compare_produces_scores() {
        let dir = std::env::temp_dir().join(format!("transcodr-cmp-it-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.mkv");
        assert!(Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=d=12:s=1280x720:r=24", "-c:v", "libx264", "-preset", "ultrafast"]).arg(&src).status().unwrap().success());
        let media = crate::probe::probe(&src.to_string_lossy()).unwrap();
        let caps = crate::caps::detect();
        let mut cfg = EncodingConfig::default();
        cfg.video.encoder_preset = "ultrafast".into();
        cfg.video.resolution_cap = "480p".into();
        let job = JobSettings { preset_id: "t".into(), config: cfg, audio_overrides: Default::default(), sub_overrides: Default::default(), trim: Trim::default(), detected_crop: None };
        let c = compare(&media, &job, &caps, 3.0, 4.0, &Cancel::new(), &mut |_| {}).unwrap();
        assert!(c.before_png.exists() && c.after_png.exists() && c.clip.exists());
        assert_eq!(png_size(&c.before_png), png_size(&c.after_png));
        assert!(c.ssim.unwrap() > 0.8, "{:?}", c.ssim);
        if caps.has_libvmaf {
            assert!(c.vmaf.unwrap() > 50.0, "{:?}", c.vmaf);
        }
        std::fs::remove_dir_all(&c.work_dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
