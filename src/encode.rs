//! Runs one job end to end: OCR → ffmpeg → verify → atomic rename. Runs on a worker
//! thread and reports to the UI through a channel.

use crate::caps::Caps;
use crate::model::*;
use crate::ocr;
use crate::plan::{self, Plan};
use crate::probe;
use crate::proc::{self, Cancel, ChildGuard};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub percent: f64,
    pub fps: f64,
    pub speed: String,
    pub eta_secs: Option<f64>,
    pub out_bytes: u64,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub enum Event {
    Status(JobStatus),
    Progress(Progress),
    Log(String),
    Warning(String),
    Done { path: PathBuf, bytes: u64 },
    Failed(String),
    Cancelled,
}

/// Shared between the UI (pause/stop buttons) and the worker thread.
#[derive(Default)]
pub struct Control {
    pub cancel: Cancel,
    paused: AtomicBool,
    ffmpeg_pid: AtomicI32,
}

impl Control {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn stop(&self) {
        self.cancel.cancel();
        let pid = self.ffmpeg_pid.load(Ordering::SeqCst);
        if pid > 0 {
            proc::signal_group(pid, libc::SIGCONT);
            proc::signal_group(pid, libc::SIGTERM);
        }
    }
    /// Pausing only works while ffmpeg runs; returns whether the request took effect.
    pub fn set_paused(&self, paused: bool) -> bool {
        let pid = self.ffmpeg_pid.load(Ordering::SeqCst);
        if pid <= 0 {
            return false;
        }
        proc::signal_group(pid, if paused { libc::SIGSTOP } else { libc::SIGCONT });
        self.paused.store(paused, Ordering::SeqCst);
        true
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }
}

pub fn run_job(media: &MediaInfo, job: &JobSettings, caps: &Caps, ctl: &Control, emit: &dyn Fn(Event)) {
    let res = run_inner(media, job, caps, ctl, emit);
    ctl.ffmpeg_pid.store(0, Ordering::SeqCst);
    match res {
        Ok((path, bytes)) => emit(Event::Done { path, bytes }),
        Err(e) if proc::is_cancelled(&e) => emit(Event::Cancelled),
        Err(e) => emit(Event::Failed(format!("{e:#}"))),
    }
}

fn run_inner(media: &MediaInfo, job: &JobSettings, caps: &Caps, ctl: &Control, emit: &dyn Fn(Event)) -> Result<(PathBuf, u64)> {
    // Make sure the source hasn't changed since it was added to the queue.
    let now = std::fs::metadata(&media.path).with_context(|| format!("source file is gone: {}", media.path))?;
    if now.len() != media.size_bytes && media.size_bytes > 0 {
        bail!("source file changed size since it was added — re-add it");
    }

    let first = plan::build(media, job, caps, &Default::default());
    if !first.errors.is_empty() {
        bail!("{}", first.errors.join("\n"));
    }
    for w in &first.warnings {
        emit(Event::Warning(w.clone()));
    }

    let tmp = TempDir::new()?;
    let mut job = job.clone();
    let mut srt_files = BTreeMap::new();
    if !first.ocr_tracks.is_empty() {
        emit(Event::Status(JobStatus::Ocr));
        let opts = &job.config.subtitles.ocr;
        let n = first.ocr_tracks.len();
        let (t0, t1) = job.trim.range(media.duration_sec);
        let window = job.trim.is_set().then_some((t0, t1));
        for (i, track) in first.ocr_tracks.iter().enumerate() {
            ctl.cancel.check()?;
            emit(Event::Log(format!("OCR {}/{n}: track #{} ({} {}) with {}", i + 1, track.index, lang_name(&track.language), track.codec, opts.engine.label())));
            let mut prog = |msg: &str, pct: f64| {
                emit(Event::Progress(Progress { percent: (i as f64 + pct / 100.0) / n as f64 * 100.0, detail: msg.to_string(), ..Default::default() }));
            };
            match ocr::run_track(Path::new(&media.path), track, opts, &ctl.cancel, &mut prog) {
                Ok(report) => {
                    let srt = tmp.0.join(format!("ocr-{}.srt", track.index));
                    let written = ocr::write_srt(&report.cues, &srt, window)?;
                    if report.missing > 0 {
                        emit(Event::Warning(format!("Track #{}: {} of {} subtitle lines could not be read.", track.index, report.missing, report.cues.len())));
                    }
                    if report.fallback_batches > 0 {
                        emit(Event::Warning(format!("Track #{}: {} batch(es) fell back to Tesseract.", track.index, report.fallback_batches)));
                    }
                    if report.realigned_batches > 0 {
                        emit(Event::Log(format!("OCR track #{}: {} batch(es) had lines under the wrong number and were redone", track.index, report.realigned_batches)));
                    }
                    emit(Event::Log(format!("OCR track #{}: {written} lines{}", track.index, if report.from_cache { " (from cache)" } else { "" })));
                    srt_files.insert(track.index, srt);
                }
                Err(e) if proc::is_cancelled(&e) => return Err(e),
                Err(e) => {
                    let keep = job.config.subtitles.keep_original_on_ocr_fail && job.config.output.container == "mkv";
                    emit(Event::Warning(format!("OCR failed for track #{} ({e:#}) — {}", track.index, if keep { "keeping the picture subtitle" } else { "dropping it" })));
                    job.sub_overrides.insert(
                        track.index,
                        SubOverride { action: if keep { SubAction::Copy } else { SubAction::Drop }, is_default: track.is_default, is_forced: track.is_forced },
                    );
                }
            }
        }
    }
    ctl.cancel.check()?;

    let mut extra = plan::ExtraInputs { ocr_srt: srt_files, attach_dir: None };
    if job.config.output.container == "mkv" && !media.attachments.is_empty() {
        let dir = tmp.0.join("attachments");
        match extract_attachments(media, &dir, &ctl.cancel) {
            Ok(missing) if missing > 0 => emit(Event::Warning(format!("{missing} attachment(s) couldn't be read and were left out."))),
            Ok(_) => {}
            Err(e) if proc::is_cancelled(&e) => return Err(e),
            Err(e) => emit(Event::Warning(format!("Attachments left out: {e:#}"))),
        }
        extra.attach_dir = Some(dir);
    }
    let plan = plan::build(media, &job, caps, &extra);
    if !plan.errors.is_empty() {
        bail!("{}", plan.errors.join("\n"));
    }
    std::fs::create_dir_all(plan.final_path.parent().context("bad output path")?)?;
    check_free_space(&plan, emit);

    emit(Event::Status(JobStatus::Encoding));
    emit(Event::Log(format!("$ {}", plan.command_line())));
    let _part_guard = PartGuard::new(&plan.part_path);
    let result = run_ffmpeg(&plan, ctl, emit);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&plan.part_path);
        return Err(e);
    }

    emit(Event::Status(JobStatus::Verifying));
    if let Err(e) = verify(&plan) {
        let bad = plan.part_path.with_file_name(format!("{}.failed-check", plan.final_path.file_name().unwrap().to_string_lossy()));
        let _ = std::fs::rename(&plan.part_path, &bad);
        return Err(e.context(format!("output failed verification (kept for inspection as {})", bad.display())));
    }

    let final_path = free_name(&plan.final_path, job.config.output.overwrite_existing);
    std::fs::rename(&plan.part_path, &final_path).context("couldn't move the finished file into place")?;
    let bytes = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    Ok((final_path, bytes))
}

/// Unfinished outputs currently being written; removed on shutdown if a worker never got to it.
static LIVE_PARTS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

struct PartGuard(PathBuf);
impl PartGuard {
    fn new(p: &Path) -> Self {
        LIVE_PARTS.lock().unwrap().push(p.to_path_buf());
        Self(p.to_path_buf())
    }
}
impl Drop for PartGuard {
    fn drop(&mut self) {
        LIVE_PARTS.lock().unwrap().retain(|p| p != &self.0);
    }
}

/// Called at shutdown after children are killed.
pub fn remove_live_parts() {
    for p in LIVE_PARTS.lock().unwrap().drain(..) {
        let _ = std::fs::remove_file(p);
    }
}

fn run_ffmpeg(plan: &Plan, ctl: &Control, emit: &dyn Fn(Event)) -> Result<()> {
    let mut args = plan.args.clone();
    args.splice(1..1, ["-progress".to_string(), "pipe:1".into(), "-nostats".into(), "-loglevel".into(), "warning".into()]);
    let mut cmd = Command::new(&args[0]);
    cmd.args(&args[1..]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = ChildGuard::spawn(&mut cmd)?;
    ctl.ffmpeg_pid.store(child.pid(), Ordering::SeqCst);

    let stderr = child.child.stderr.take().unwrap();
    let tail = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let tail2 = tail.clone();
    let (log_tx, log_rx) = std::sync::mpsc::channel::<String>();
    let err_thread = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let line = line.trim_end().to_string();
            if line.is_empty() {
                continue;
            }
            let mut t = tail2.lock().unwrap();
            t.push(line.clone());
            if t.len() > 40 {
                t.remove(0);
            }
            let _ = log_tx.send(line);
        }
    });

    let stdout = child.child.stdout.take().unwrap();
    let mut prog = Progress::default();
    let started = Instant::now();
    let mut paused_for = Duration::ZERO;
    let mut paused_at: Option<Instant> = None;
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        while let Ok(l) = log_rx.try_recv() {
            emit(Event::Log(l));
        }
        if ctl.cancel.is_cancelled() {
            break;
        }
        // Don't count paused time in the ETA.
        match (ctl.is_paused(), paused_at) {
            (true, None) => paused_at = Some(Instant::now()),
            (false, Some(t)) => {
                paused_for += t.elapsed();
                paused_at = None;
            }
            _ => {}
        }
        let Some((k, v)) = line.trim().split_once('=') else { continue };
        match k {
            "fps" => prog.fps = v.parse().unwrap_or(prog.fps),
            "speed" => prog.speed = v.trim().to_string(),
            "total_size" => prog.out_bytes = v.parse().unwrap_or(prog.out_bytes),
            "out_time_us" | "out_time_ms" => {
                // ffmpeg reports microseconds under both names
                if let Ok(us) = v.parse::<i64>() {
                    let secs = us.max(0) as f64 / 1e6;
                    prog.percent = (secs / plan.expected_duration.max(0.5) * 100.0).clamp(0.0, 99.5);
                    let el = (started.elapsed() - paused_for).as_secs_f64();
                    if prog.percent > 1.0 && el > 2.0 {
                        prog.eta_secs = Some(el / (prog.percent / 100.0) - el);
                    }
                }
            }
            "progress" => emit(Event::Progress(prog.clone())),
            _ => {}
        }
    }
    if ctl.cancel.is_cancelled() {
        child.terminate(Duration::from_secs(3));
        let _ = err_thread.join();
        bail!(proc::Cancelled);
    }
    let status = child.child.wait()?;
    let _ = err_thread.join();
    while let Ok(l) = log_rx.try_recv() {
        emit(Event::Log(l));
    }
    if ctl.cancel.is_cancelled() {
        bail!(proc::Cancelled);
    }
    if !status.success() {
        let t = tail.lock().unwrap();
        let last: Vec<&String> = t.iter().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect();
        bail!("ffmpeg failed ({status}):\n{}", last.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n"));
    }
    Ok(())
}

/// Probe the finished file and make sure it's what we asked for.
fn verify(plan: &Plan) -> Result<()> {
    let m = probe::probe(&plan.part_path.to_string_lossy()).context("output can't be read back")?;
    let exp = plan.expected_duration;
    let tolerance = (exp * 0.01).max(2.0);
    if exp > 0.0 && m.duration_sec + tolerance < exp {
        bail!("output is {:.1}s long, expected {:.1}s — it looks truncated", m.duration_sec, exp);
    }
    if plan.out_dims.is_some() && m.video.is_none() {
        bail!("output has no video stream");
    }
    if let (Some((w, h)), Some(v)) = (plan.out_dims, m.video.as_ref())
        && plan.video.codec != "copy" && (v.width, v.height) != (w, h) {
            bail!("output is {}×{}, expected {w}×{h}", v.width, v.height);
        }
    let want_audio = plan.audio.iter().filter(|a| a.ov.keep).count();
    if m.audio.len() != want_audio {
        bail!("output has {} audio tracks, expected {want_audio}", m.audio.len());
    }
    Ok(())
}

fn free_name(p: &Path, overwrite: bool) -> PathBuf {
    if overwrite || !p.exists() {
        return p.to_path_buf();
    }
    let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
    let ext = p.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    (2..).map(|n| p.with_file_name(format!("{stem}_{n}.{ext}"))).find(|c| !c.exists()).unwrap()
}

fn check_free_space(plan: &Plan, emit: &dyn Fn(Event)) {
    let dir = plan.final_path.parent().unwrap_or(Path::new("/"));
    let Ok(c) = std::ffi::CString::new(dir.to_string_lossy().as_bytes()) else { return };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0 {
        let free = st.f_bavail as u64 * st.f_frsize as u64;
        if free < plan.est_bytes + plan.est_bytes / 5 {
            emit(Event::Warning(format!("Only {} free on the output drive; the file may need ~{}.", format_bytes(free), format_bytes(plan.est_bytes))));
        }
    }
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Result<Self> {
        let p = std::env::temp_dir().join(format!("transcodr-job-{}-{}", std::process::id(), Instant::now().elapsed().as_nanos() ^ rand_seed()));
        std::fs::create_dir_all(&p)?;
        Ok(Self(p))
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn rand_seed() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

/// Our in-progress output files: `.<name>.transcodr-part`.
pub fn is_part_file(p: &Path) -> bool {
    p.file_name().map(|n| n.to_string_lossy()).is_some_and(|n| n.starts_with('.') && n.ends_with(".transcodr-part"))
}

/// Delete part files in `dir` left by a crash (untouched for 10+ minutes, so not a live encode).
pub fn clean_stale_parts(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let idle = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > Duration::from_secs(600));
        if is_part_file(&p) && idle {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// Dump every attachment to `dir/att<index>` (fixed names, so odd filenames inside the
/// container can't escape the folder). Returns how many could not be extracted.
pub fn extract_attachments(media: &MediaInfo, dir: &Path, cancel: &Cancel) -> Result<usize> {
    std::fs::create_dir_all(dir)?;
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-y"]);
    for att in &media.attachments {
        cmd.arg(format!("-dump_attachment:{}", att.index)).arg(dir.join(format!("att{}", att.index)));
    }
    cmd.args(["-i", &media.path, "-t", "0", "-f", "null", "-"]);
    proc::run(&mut cmd, cancel, Some(Duration::from_secs(120)))?;
    Ok(media.attachments.iter().filter(|a| !dir.join(format!("att{}", a.index)).exists()).count())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_source(dir: &Path) -> String {
        let src = dir.join("src.mkv");
        let st = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=d=20:s=640x360:r=24", "-f", "lavfi", "-i", "sine=d=20"])
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "flac", "-metadata:s:a:0", "language=eng"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(st.success());
        src.to_string_lossy().into_owned()
    }

    fn job(cfg: EncodingConfig) -> JobSettings {
        JobSettings { preset_id: "t".into(), config: cfg, audio_overrides: Default::default(), sub_overrides: Default::default(), trim: Trim { start: Some(3.0), end: Some(13.0) }, detected_crop: None }
    }

    #[test]
    #[ignore]
    fn encode_verify_rename_and_cancel() {
        let dir = std::env::temp_dir().join(format!("transcodr-enc-it-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let media = probe::probe(&make_source(&dir)).unwrap();
        let caps = crate::caps::detect();
        let mut cfg = EncodingConfig::default();
        cfg.video.encoder_preset = "ultrafast".into();
        cfg.video.resolution_cap = "480p".into();

        // 1. normal run
        let events = std::sync::Mutex::new(Vec::new());
        run_job(&media, &job(cfg.clone()), &caps, &Control::default(), &|e| events.lock().unwrap().push(e));
        let ev = events.into_inner().unwrap();
        let done = ev.iter().find_map(|e| if let Event::Done { path, .. } = e { Some(path.clone()) } else { None });
        let path = done.unwrap_or_else(|| panic!("no Done event: {:?}", ev.iter().filter(|e| matches!(e, Event::Failed(_))).collect::<Vec<_>>()));
        assert!(path.ends_with("src.480p.x265.mkv"));
        let out = probe::probe(&path.to_string_lossy()).unwrap();
        assert!((out.duration_sec - 10.0).abs() < 0.5, "{}", out.duration_sec);
        assert!(ev.iter().any(|e| matches!(e, Event::Progress(p) if p.percent > 0.0)));

        // 2. second run must not overwrite the first
        let events = std::sync::Mutex::new(Vec::new());
        run_job(&media, &job(cfg.clone()), &caps, &Control::default(), &|e| events.lock().unwrap().push(e));
        let second = events.into_inner().unwrap().into_iter().find_map(|e| if let Event::Done { path, .. } = e { Some(path) } else { None }).unwrap();
        assert!(second.ends_with("src.480p.x265_2.mkv"), "{second:?}");

        // 3. cancel mid-encode leaves nothing behind
        cfg.video.encoder_preset = "veryslow".into();
        cfg.video.resolution_cap = "original".into();
        let ctl = Control::default();
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let ctl_ref = &ctl;
        run_job(&media, &job(cfg), &caps, ctl_ref, &|e| match e {
            Event::Progress(_) => ctl_ref.stop(),
            Event::Cancelled => cancelled.store(true, Ordering::SeqCst),
            _ => {}
        });
        assert!(cancelled.load(Ordering::SeqCst));
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| is_part_file(&e.path())).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
