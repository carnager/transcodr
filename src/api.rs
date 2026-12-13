//! Headless HTTP API and watch-folder worker for `transcodr --serve`.
//!
//! Runs completely without GTK so it can execute as a systemd user service on a
//! desktop/workstation, accept jobs via REST or NAS watch-folder manifests
//! (`*.transcodr.json`), run `transcodr`'s own probe + analyze + OCR + encode +
//! verify pipeline, and deliver results atomically into Popcorn's `_incoming`.

use crate::analyze::{self, Verdict};
use crate::caps::{self, Caps};
use crate::encode::{self, Control, Event};
use crate::model::*;
use crate::plan;
use crate::probe;
use crate::store::PresetStore;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub listen: String,
    pub token: String,
    pub watch_dir: Option<PathBuf>,
    pub default_output_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitJobRequest {
    /// Video file or folder containing video files.
    pub input: String,
    /// Final destination directory (created atomically from a hidden staging dir).
    #[serde(default)]
    pub output_dir: String,
    /// Preset ID: "movies", "tvshows", or any built-in/custom preset ID.
    #[serde(default = "default_preset")]
    pub preset: String,
    /// Run transcodr's built-in analysis (crop detection + bpp/codec verdict).
    /// When true: CopyVideo copies video while still normalizing audio/subs;
    /// AlreadyGood skips re-encoding and moves/copies directly.
    #[serde(default = "default_true")]
    pub analyze: bool,
    /// Delete the source input (and manifest, if any) after verified delivery.
    #[serde(default)]
    pub delete_source: bool,
    /// Optional Popcorn `/api/acquisition/status` endpoint for live progress.
    #[serde(default)]
    pub progress_url: String,
    /// Optional Popcorn `/api/acquisition/arrived` endpoint called after delivery.
    #[serde(default)]
    pub arrived_url: String,
    /// Optional Bearer token for progress/arrived callbacks.
    #[serde(default)]
    pub callback_token: String,
    #[serde(default)]
    pub request_id: i64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub tmdb_id: i32,
    #[serde(default)]
    pub library_id: String,
    /// Internal: path to the `*.transcodr.json` manifest file when picked up from watch_dir.
    #[serde(skip)]
    pub manifest_path: Option<PathBuf>,
}

fn default_preset() -> String {
    "movies".into()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSnapshot {
    pub id: String,
    pub input: String,
    pub output_dir: String,
    pub preset: String,
    pub status: String,
    pub stage: String,
    pub verdict: String,
    pub percent: f64,
    pub fps: f64,
    pub speed: String,
    pub eta_secs: Option<f64>,
    pub file_index: usize,
    pub file_total: usize,
    pub current_file: String,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub outputs: Vec<String>,
    pub warnings: Vec<String>,
    pub error: String,
    pub created_at: u64,
    pub finished_at: Option<u64>,
    pub paused: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnalyzeRequest {
    pub path: String,
    #[serde(default = "default_preset")]
    pub preset: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AnalyzeResponse {
    pub path: String,
    pub preset: String,
    pub verdict: String,
    pub headline: String,
    pub reasons: Vec<String>,
    pub size_bytes: u64,
    pub duration_sec: f64,
    pub bitrate_kbps: u64,
    pub est_savings_bytes: u64,
    pub width: u32,
    pub height: u32,
    pub video_codec: String,
    pub audio_tracks: usize,
    pub subtitle_tracks: usize,
    pub ocr_tracks: usize,
    pub crop: Option<CropRect>,
}

struct JobEntry {
    req: SubmitJobRequest,
    snap: JobSnapshot,
    control: Option<Arc<Control>>,
}

struct SharedState {
    next_id: u64,
    queue: VecDeque<String>,
    jobs: BTreeMap<String, JobEntry>,
    seen_manifests: HashSet<PathBuf>,
    active_id: Option<String>,
    caps: Caps,
    opts: ServeOptions,
}

struct Daemon {
    mu: Mutex<SharedState>,
    wake: Condvar,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn verdict_str(v: Verdict) -> &'static str {
    match v {
        Verdict::Transcode => "transcode",
        Verdict::CopyVideo => "copy_video",
        Verdict::AlreadyGood => "already_good",
    }
}

pub fn serve(opts: ServeOptions) -> Result<()> {
    let caps = caps::detect();
    let listener = TcpListener::bind(&opts.listen).with_context(|| format!("bind {}", opts.listen))?;
    eprintln!(
        "transcodr daemon listening on http://{} (watch={}, presets=movies,tvshows, encoders={})",
        opts.listen,
        opts.watch_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "none".into()),
        caps.encoders.len()
    );

    let daemon = Arc::new(Daemon {
        mu: Mutex::new(SharedState {
            next_id: 1,
            queue: VecDeque::new(),
            jobs: BTreeMap::new(),
            seen_manifests: HashSet::new(),
            active_id: None,
            caps,
            opts: opts.clone(),
        }),
        wake: Condvar::new(),
    });

    // Worker thread: processes queued jobs one at a time.
    {
        let d = daemon.clone();
        std::thread::Builder::new().name("transcodr-worker".into()).spawn(move || worker_loop(d))?;
    }

    // Watch-folder scanner thread: picks up *.transcodr.json manifests dropped while offline.
    if let Some(watch_dir) = opts.watch_dir.clone() {
        let d = daemon.clone();
        std::thread::Builder::new().name("transcodr-watch".into()).spawn(move || {
            let _ = std::fs::create_dir_all(&watch_dir);
            loop {
                scan_watch_dir(&d, &watch_dir);
                std::thread::sleep(Duration::from_secs(5));
            }
        })?;
    }

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let d = daemon.clone();
        std::thread::spawn(move || {
            let _ = handle_conn(stream, &d);
        });
    }
    Ok(())
}

fn scan_watch_dir(daemon: &Arc<Daemon>, dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with('.') && n.ends_with(".transcodr.json"))
        })
        .collect();
    paths.sort();

    for manifest in paths {
        {
            let st = daemon.mu.lock().unwrap();
            if st.seen_manifests.contains(&manifest) {
                continue;
            }
        }
        let Ok(raw) = std::fs::read_to_string(&manifest) else { continue };
        match serde_json::from_str::<SubmitJobRequest>(&raw) {
            Ok(mut req) => {
                req.manifest_path = Some(manifest.clone());
                if let Err(e) = enqueue_job(daemon, req) {
                    eprintln!("watch manifest {} rejected: {e}", manifest.display());
                    mark_manifest_failed(&manifest, &e.to_string());
                } else {
                    daemon.mu.lock().unwrap().seen_manifests.insert(manifest);
                }
            }
            Err(e) => {
                eprintln!("invalid manifest {}: {e}", manifest.display());
                mark_manifest_failed(&manifest, &format!("invalid json: {e}"));
            }
        }
    }
}

fn mark_manifest_failed(manifest: &Path, err: &str) {
    let failed = manifest.with_file_name(format!(
        "{}.failed.json",
        manifest.file_name().unwrap_or_default().to_string_lossy().trim_end_matches(".json")
    ));
    let note = serde_json::json!({ "error": err, "failedAt": unix_now() });
    let _ = std::fs::rename(manifest, &failed);
    let _ = std::fs::write(failed.with_extension("error.json"), serde_json::to_string_pretty(&note).unwrap_or_default());
}

fn enqueue_job(daemon: &Arc<Daemon>, mut req: SubmitJobRequest) -> Result<JobSnapshot> {
    let input = req.input.trim().to_string();
    if input.is_empty() {
        bail!("input path is required");
    }
    if !Path::new(&input).exists() {
        bail!("input path does not exist: {input}");
    }
    req.input = input.clone();
    if req.preset.trim().is_empty() {
        req.preset = "movies".into();
    }
    let (store, _) = PresetStore::load();
    let Some(preset) = store.get(&req.preset) else {
        bail!("unknown preset: {}", req.preset);
    };
    req.preset = preset.id.clone();

    let mut st = daemon.mu.lock().unwrap();
    if req.manifest_path.is_none()
        && let Some(watch_dir) = &st.opts.watch_dir
        && let Some(base) = Path::new(&req.input).file_name().and_then(|n| n.to_str())
    {
        let candidate = watch_dir.join(format!("{base}.transcodr.json"));
        if candidate.is_file() {
            st.seen_manifests.insert(candidate.clone());
            req.manifest_path = Some(candidate);
        }
    }
    if req.output_dir.trim().is_empty() {
        if let Some(def) = &st.opts.default_output_dir {
            let base = Path::new(&req.input).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "output".into());
            req.output_dir = def.join(base).to_string_lossy().into_owned();
        } else {
            let parent = Path::new(&req.input).parent().unwrap_or_else(|| Path::new("."));
            req.output_dir = parent.to_string_lossy().into_owned();
        }
    }

    // Avoid duplicate queueing for the exact same active/queued input path.
    for entry in st.jobs.values() {
        if entry.req.input == req.input && matches!(entry.snap.status.as_str(), "queued" | "probing" | "analyzing" | "ocr" | "encoding" | "verifying") {
            return Ok(entry.snap.clone());
        }
    }

    let id = format!("job-{}", st.next_id);
    st.next_id += 1;
    let snap = JobSnapshot {
        id: id.clone(),
        input: req.input.clone(),
        output_dir: req.output_dir.clone(),
        preset: req.preset.clone(),
        status: "queued".into(),
        stage: "Queued".into(),
        verdict: String::new(),
        percent: 0.0,
        fps: 0.0,
        speed: String::new(),
        eta_secs: None,
        file_index: 0,
        file_total: 0,
        current_file: String::new(),
        input_bytes: 0,
        output_bytes: 0,
        outputs: Vec::new(),
        warnings: Vec::new(),
        error: String::new(),
        created_at: unix_now(),
        finished_at: None,
        paused: false,
    };
    st.jobs.insert(id.clone(), JobEntry { req, snap: snap.clone(), control: None });
    st.queue.push_back(id);
    // Prune oldest finished jobs beyond 50.
    while st.jobs.len() > 50 {
        let oldest = st
            .jobs
            .iter()
            .filter(|(_, j)| matches!(j.snap.status.as_str(), "done" | "failed" | "cancelled"))
            .min_by_key(|(_, j)| j.snap.created_at)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                st.jobs.remove(&k);
            }
            None => break,
        }
    }
    daemon.wake.notify_all();
    Ok(snap)
}

fn worker_loop(daemon: Arc<Daemon>) {
    loop {
        let (job_id, req, caps, ctl) = {
            let mut st = daemon.mu.lock().unwrap();
            while st.queue.is_empty() {
                st = daemon.wake.wait(st).unwrap();
            }
            let id = st.queue.pop_front().unwrap();
            let Some(entry) = st.jobs.get_mut(&id) else { continue };
            if entry.snap.status == "cancelled" {
                continue;
            }
            let ctl = Control::new();
            entry.control = Some(ctl.clone());
            entry.snap.status = "probing".into();
            entry.snap.stage = "Probing media".into();
            let req = entry.req.clone();
            let caps = st.caps.clone();
            st.active_id = Some(id.clone());
            (id, req, caps, ctl)
        };

        eprintln!("transcodr job {} starting: input={} preset={}", job_id, req.input, req.preset);
        let res = execute_job(&daemon, &job_id, &req, &caps, &ctl);

        let mut st = daemon.mu.lock().unwrap();
        st.active_id = None;
        if let Some(entry) = st.jobs.get_mut(&job_id) {
            entry.control = None;
            entry.snap.paused = false;
            entry.snap.finished_at = Some(unix_now());
            match res {
                Ok((outputs, out_bytes)) => {
                    entry.snap.status = "done".into();
                    entry.snap.stage = "Done".into();
                    entry.snap.percent = 100.0;
                    entry.snap.outputs = outputs;
                    entry.snap.output_bytes = out_bytes;
                    eprintln!(
                        "transcodr job {} done: {} -> {} ({} files)",
                        job_id,
                        format_bytes(entry.snap.input_bytes),
                        format_bytes(out_bytes),
                        entry.snap.outputs.len()
                    );
                }
                Err(e) if crate::proc::is_cancelled(&e) => {
                    entry.snap.status = "cancelled".into();
                    entry.snap.stage = "Cancelled".into();
                    eprintln!("transcodr job {} cancelled", job_id);
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    entry.snap.status = "failed".into();
                    entry.snap.stage = "Failed".into();
                    entry.snap.error = msg.clone();
                    eprintln!("transcodr job {} failed: {msg}", job_id);
                    if let Some(manifest) = &req.manifest_path {
                        mark_manifest_failed(manifest, &msg);
                    }
                    post_progress(&req, "failed", 0.0, &format!("Transcode failed: {msg}"));
                }
            }
        }
    }
}

fn collect_videos(input: &Path) -> Result<Vec<PathBuf>> {
    if input.is_file() {
        if !probe::is_video_file(input) {
            bail!("not a supported video file: {}", input.display());
        }
        return Ok(vec![input.to_path_buf()]);
    }
    if !input.is_dir() {
        bail!("input path is neither file nor directory: {}", input.display());
    }
    let all: Vec<PathBuf> = probe::scan_dir(input).into_iter().map(PathBuf::from).collect();
    if all.is_empty() {
        bail!("no video files found in {}", input.display());
    }
    // Filter out tiny sample clips when real videos (>= 40 MB) exist alongside them.
    let big: Vec<PathBuf> = all
        .iter()
        .filter(|p| {
            let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            let name = p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            size >= 40 * 1024 * 1024 && !name.contains("sample")
        })
        .cloned()
        .collect();
    if !big.is_empty() { Ok(big) } else { Ok(all) }
}

fn execute_job(daemon: &Arc<Daemon>, job_id: &str, req: &SubmitJobRequest, caps: &Caps, ctl: &Control) -> Result<(Vec<String>, u64)> {
    let input_path = Path::new(&req.input);
    let files = collect_videos(input_path)?;
    let (store, _) = PresetStore::load();
    let preset = store.get(&req.preset).with_context(|| format!("unknown preset {}", req.preset))?.clone();

    let total_input_bytes: u64 = files.iter().filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len())).sum();
    let file_total = files.len();
    update_job(daemon, job_id, |s| {
        s.file_total = file_total;
        s.input_bytes = total_input_bytes;
    });

    let out_dir = PathBuf::from(&req.output_dir);
    let stage_parent = out_dir.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(stage_parent)?;
    let stage_dir = stage_parent.join(format!(".transcodr-stage-{job_id}-{}", unix_now()));
    std::fs::create_dir_all(&stage_dir)?;
    let _stage_cleanup = DirCleanup(stage_dir.clone());

    post_progress(req, "copying", 1.0, "Analyzing media on desktop transcoder…");

    let mut staged_outputs: Vec<PathBuf> = Vec::new();
    let mut total_out_bytes: u64 = 0;

    for (idx, file) in files.iter().enumerate() {
        ctl.cancel.check()?;
        let fname = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        update_job(daemon, job_id, |s| {
            s.file_index = idx + 1;
            s.current_file = fname.clone();
            s.status = "probing".into();
            s.stage = format!("Probing {}/{file_total}", idx + 1);
        });

        let media = probe::probe(&file.to_string_lossy())?;
        let mut cfg = preset.config.clone();
        let mut detected_crop = None;

        // Preserve relative subfolder structure when transcoding a multi-file TV folder.
        let rel_dir = if input_path.is_dir() {
            file.parent().and_then(|p| p.strip_prefix(input_path).ok()).unwrap_or_else(|| Path::new(""))
        } else {
            Path::new("")
        };
        let target_subdir = stage_dir.join(rel_dir);
        std::fs::create_dir_all(&target_subdir)?;

        let mut verdict = Verdict::Transcode;
        if req.analyze {
            update_job(daemon, job_id, |s| {
                s.status = "analyzing".into();
                s.stage = format!("Analyzing {}/{file_total}", idx + 1);
            });
            let mut on_analyze = |msg: &str| {
                update_job(daemon, job_id, |s| s.stage = msg.to_string());
            };
            let analysis = analyze::analyze(&media, &cfg, caps, &ctl.cancel, &mut on_analyze)?;
            verdict = analysis.verdict;
            detected_crop = analysis.crop;
            update_job(daemon, job_id, |s| {
                s.verdict = verdict_str(verdict).into();
            });
            eprintln!("transcodr job {} [{}/{file_total}] {}: verdict={} ({})", job_id, idx + 1, fname, verdict_str(verdict), analysis.headline);
        }

        if req.analyze && verdict == Verdict::AlreadyGood {
            let dest = target_subdir.join(&fname);
            copy_file_fast(file, &dest)?;
            let sz = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            total_out_bytes += sz;
            staged_outputs.push(dest);
            let overall_pct = ((idx + 1) as f64 / file_total as f64) * 100.0;
            update_job(daemon, job_id, |s| s.percent = overall_pct);
            post_progress(req, "copying", overall_pct, &format!("Already optimal ({}/{file_total}) — copied", idx + 1));
            continue;
        }

        if req.analyze && verdict == Verdict::CopyVideo {
            cfg.video.codec = "copy".into();
            cfg.filters.auto_crop = false;
            detected_crop = None;
        }
        cfg.output.output_dir = target_subdir.to_string_lossy().into_owned();
        cfg.output.filename_template = "{name}".into();
        cfg.output.overwrite_existing = true;

        let job_settings = JobSettings {
            preset_id: preset.id.clone(),
            config: cfg,
            audio_overrides: BTreeMap::new(),
            sub_overrides: BTreeMap::new(),
            trim: Trim::default(),
            detected_crop,
        };

        let last_push = Mutex::new(Instant::now() - Duration::from_secs(10));
        let done_path: Mutex<Option<(PathBuf, u64)>> = Mutex::new(None);
        let run_err: Mutex<Option<String>> = Mutex::new(None);
        let was_cancelled: Mutex<bool> = Mutex::new(false);

        encode::run_job(&media, &job_settings, caps, ctl, &|ev| match ev {
            Event::Status(st) => {
                let (status_s, stage_s) = match st {
                    JobStatus::Ocr => ("ocr", "OCR subtitles (Claude)"),
                    JobStatus::Encoding => ("encoding", "Transcoding"),
                    JobStatus::Verifying => ("verifying", "Verifying output"),
                    _ => ("encoding", "Working"),
                };
                update_job(daemon, job_id, |s| {
                    s.status = status_s.into();
                    s.stage = stage_s.into();
                });
                let base_pct = (idx as f64 / file_total as f64) * 100.0;
                post_progress(req, "copying", base_pct.max(1.0), &format!("{stage_s} ({}/{file_total})…", idx + 1));
            }
            Event::Progress(p) => {
                let overall = ((idx as f64 + (p.percent / 100.0).clamp(0.0, 1.0)) / file_total as f64) * 100.0;
                update_job(daemon, job_id, |s| {
                    s.percent = overall;
                    s.fps = p.fps;
                    s.speed = p.speed.clone();
                    s.eta_secs = p.eta_secs;
                    if !p.detail.is_empty() {
                        s.stage = p.detail.clone();
                    }
                });
                let mut lp = last_push.lock().unwrap();
                if lp.elapsed() >= Duration::from_secs(2) {
                    *lp = Instant::now();
                    let label = if !p.speed.is_empty() {
                        let eta = p.eta_secs.map(|e| format!(" · ETA {}", format_duration(e))).unwrap_or_default();
                        format!("Transcoding {:.0}% ({}{eta})", overall, p.speed)
                    } else if !p.detail.is_empty() {
                        format!("{} ({:.0}%)", p.detail, overall)
                    } else {
                        format!("Transcoding {:.0}%", overall)
                    };
                    post_progress(req, "copying", overall, &label);
                }
            }
            Event::Warning(w) => {
                update_job(daemon, job_id, |s| s.warnings.push(w));
            }
            Event::Done { path, bytes } => {
                *done_path.lock().unwrap() = Some((path, bytes));
            }
            Event::Failed(msg) => {
                *run_err.lock().unwrap() = Some(msg);
            }
            Event::Cancelled => {
                *was_cancelled.lock().unwrap() = true;
            }
            Event::Log(_) => {}
        });

        if *was_cancelled.lock().unwrap() {
            return Err(anyhow::Error::new(crate::proc::Cancelled));
        }
        if let Some(err) = run_err.lock().unwrap().take() {
            bail!("{err}");
        }
        let Some((out_file, out_bytes)) = done_path.lock().unwrap().take() else {
            bail!("encode finished without output path");
        };
        total_out_bytes += out_bytes;
        staged_outputs.push(out_file);
    }

    // Atomically move staged folder into final output_dir so Popcorn sees a complete release.
    let final_dir = unique_dir(&out_dir);
    std::fs::rename(&stage_dir, &final_dir).with_context(|| format!("atomic rename {} -> {}", stage_dir.display(), final_dir.display()))?;

    let final_outputs: Vec<String> = staged_outputs
        .iter()
        .map(|p| {
            let rel = p.strip_prefix(&stage_dir).unwrap_or(p);
            final_dir.join(rel).to_string_lossy().into_owned()
        })
        .collect();

    if req.delete_source {
        if input_path.is_dir() {
            let _ = std::fs::remove_dir_all(input_path);
        } else {
            let _ = std::fs::remove_file(input_path);
        }
        if let Some(manifest) = &req.manifest_path {
            let _ = std::fs::remove_file(manifest);
        }
    } else if let Some(manifest) = &req.manifest_path {
        let _ = std::fs::remove_file(manifest);
    }

    // Notify Popcorn that the finished release has arrived in _incoming!
    if !req.arrived_url.trim().is_empty() {
        let payload = serde_json::json!({
            "path": final_dir.to_string_lossy(),
            "requestId": req.request_id,
            "kind": req.kind,
            "tmdbId": req.tmdb_id,
            "libraryId": req.library_id,
            "autoImport": false,
        });
        if let Err(e) = http_post_json(&req.arrived_url, &req.callback_token, &payload) {
            eprintln!("transcodr job {} arrived callback failed: {e}", job_id);
        }
    }

    Ok((final_outputs, total_out_bytes))
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn unique_dir(base: &Path) -> PathBuf {
    if !base.exists() {
        return base.to_path_buf();
    }
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    let name = base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "release".into());
    for i in 2..1000 {
        let cand = parent.join(format!("{name}-{i}"));
        if !cand.exists() {
            return cand;
        }
    }
    parent.join(format!("{name}-{}", unix_now()))
}

fn copy_file_fast(src: &Path, dst: &Path) -> Result<()> {
    let tmp = dst.with_file_name(format!(".{}.part", dst.file_name().unwrap_or_default().to_string_lossy()));
    std::fs::copy(src, &tmp).with_context(|| format!("copy {} -> {}", src.display(), tmp.display()))?;
    std::fs::rename(&tmp, dst)?;
    Ok(())
}

fn update_job(daemon: &Arc<Daemon>, job_id: &str, f: impl FnOnce(&mut JobSnapshot)) {
    let mut st = daemon.mu.lock().unwrap();
    if let Some(e) = st.jobs.get_mut(job_id) {
        f(&mut e.snap);
    }
}

fn post_progress(req: &SubmitJobRequest, status: &str, progress: f64, message: &str) {
    if req.progress_url.trim().is_empty() || (req.request_id <= 0 && req.tmdb_id <= 0) {
        return;
    }
    let payload = serde_json::json!({
        "requestId": req.request_id,
        "kind": req.kind,
        "tmdbId": req.tmdb_id,
        "status": status,
        "progress": progress.clamp(0.0, 100.0),
        "message": message,
    });
    let _ = http_post_json(&req.progress_url, &req.callback_token, &payload);
}

// ---------------------------------------------------------------------------
// Minimal zero-dep HTTP/1.1 server & client for LAN JSON API
// ---------------------------------------------------------------------------

fn handle_conn(mut stream: TcpStream, daemon: &Arc<Daemon>) -> Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or("/");

    let mut content_len: usize = 0;
    let mut auth_header = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("authorization") {
                auth_header = v.trim().to_string();
            }
        }
    }
    if content_len > 2 * 1024 * 1024 {
        return write_json(&mut stream, 413, &serde_json::json!({"error": "request too large"}));
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }

    // Auth check (skip for /api/health).
    if path != "/api/health" {
        let token = daemon.mu.lock().unwrap().opts.token.clone();
        if !token.is_empty() {
            let expected = format!("Bearer {token}");
            if auth_header != expected {
                return write_json(&mut stream, 401, &serde_json::json!({"error": "unauthorized"}));
            }
        }
    }

    match (method, path) {
        ("GET", "/api/health") => {
            let st = daemon.mu.lock().unwrap();
            let (store, _) = PresetStore::load();
            let preset_ids: Vec<&str> = store.all().iter().map(|p| p.id.as_str()).collect();
            let mut encoders: Vec<&str> = st.caps.encoders.iter().filter(|(_, ok)| **ok).map(|(k, _)| k.as_str()).collect();
            encoders.sort();
            write_json(
                &mut stream,
                200,
                &serde_json::json!({
                    "ok": true,
                    "busy": st.active_id.is_some(),
                    "activeJobId": st.active_id,
                    "queued": st.queue.len(),
                    "presets": preset_ids,
                    "encoders": encoders,
                }),
            )
        }
        ("GET", "/api/presets") => {
            let (store, _) = PresetStore::load();
            write_json(&mut stream, 200, store.all())
        }
        ("POST", "/api/analyze") => {
            let req: AnalyzeRequest = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => return write_json(&mut stream, 400, &serde_json::json!({"error": format!("invalid json: {e}")})),
            };
            let (store, _) = PresetStore::load();
            let Some(preset) = store.get(&req.preset) else {
                return write_json(&mut stream, 400, &serde_json::json!({"error": format!("unknown preset: {}", req.preset)}));
            };
            let caps = daemon.mu.lock().unwrap().caps.clone();
            let media = match probe::probe(&req.path) {
                Ok(m) => m,
                Err(e) => return write_json(&mut stream, 400, &serde_json::json!({"error": format!("{e:#}")})),
            };
            let mut noop = |_: &str| {};
            let analysis = match analyze::analyze(&media, &preset.config, &caps, &crate::proc::Cancel::new(), &mut noop) {
                Ok(a) => a,
                Err(e) => return write_json(&mut stream, 500, &serde_json::json!({"error": format!("{e:#}")})),
            };
            let subs = plan::resolve_subs(&media, &preset.config, &preset.config.output.container, &BTreeMap::new());
            let ocr_tracks = subs.iter().filter(|s| s.ov.action == SubAction::OcrSrt).count();
            let (w, h, vcodec) = media
                .video
                .as_ref()
                .map(|v| (v.width, v.height, v.codec.clone()))
                .unwrap_or_default();
            let resp = AnalyzeResponse {
                path: media.path,
                preset: preset.id.clone(),
                verdict: verdict_str(analysis.verdict).into(),
                headline: analysis.headline,
                reasons: analysis.reasons,
                size_bytes: media.size_bytes,
                duration_sec: media.duration_sec,
                bitrate_kbps: media.bitrate_bps / 1000,
                est_savings_bytes: analysis.est_savings_bytes,
                width: w,
                height: h,
                video_codec: vcodec,
                audio_tracks: media.audio.len(),
                subtitle_tracks: media.subtitles.len(),
                ocr_tracks,
                crop: analysis.crop,
            };
            write_json(&mut stream, 200, &resp)
        }
        ("GET", "/api/jobs") => {
            let st = daemon.mu.lock().unwrap();
            let mut list: Vec<JobSnapshot> = st.jobs.values().map(|e| e.snap.clone()).collect();
            list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
            write_json(&mut stream, 200, &list)
        }
        ("POST", "/api/jobs") => {
            let req: SubmitJobRequest = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => return write_json(&mut stream, 400, &serde_json::json!({"error": format!("invalid json: {e}")})),
            };
            match enqueue_job(daemon, req) {
                Ok(snap) => write_json(&mut stream, 202, &snap),
                Err(e) => write_json(&mut stream, 400, &serde_json::json!({"error": format!("{e:#}")})),
            }
        }
        _ if path.starts_with("/api/jobs/") => {
            let rest = &path["/api/jobs/".len()..];
            let (id, action) = match rest.split_once('/') {
                Some((id, act)) => (id, Some(act)),
                None => (rest, None),
            };
            match (method, action) {
                ("GET", None) => {
                    let st = daemon.mu.lock().unwrap();
                    match st.jobs.get(id) {
                        Some(e) => write_json(&mut stream, 200, &e.snap),
                        None => write_json(&mut stream, 404, &serde_json::json!({"error": "job not found"})),
                    }
                }
                ("POST", Some("pause")) => {
                    let mut st = daemon.mu.lock().unwrap();
                    let Some(e) = st.jobs.get_mut(id) else {
                        return write_json(&mut stream, 404, &serde_json::json!({"error": "job not found"}));
                    };
                    let ok = e.control.as_ref().is_some_and(|c| c.set_paused(true));
                    if ok {
                        e.snap.paused = true;
                    }
                    write_json(&mut stream, 200, &serde_json::json!({"paused": ok}))
                }
                ("POST", Some("resume")) => {
                    let mut st = daemon.mu.lock().unwrap();
                    let Some(e) = st.jobs.get_mut(id) else {
                        return write_json(&mut stream, 404, &serde_json::json!({"error": "job not found"}));
                    };
                    let ok = e.control.as_ref().is_some_and(|c| c.set_paused(false));
                    if ok {
                        e.snap.paused = false;
                    }
                    write_json(&mut stream, 200, &serde_json::json!({"resumed": ok}))
                }
                ("DELETE", None) => {
                    let mut st = daemon.mu.lock().unwrap();
                    let Some(e) = st.jobs.get_mut(id) else {
                        return write_json(&mut stream, 404, &serde_json::json!({"error": "job not found"}));
                    };
                    if let Some(ctl) = &e.control {
                        ctl.stop();
                    }
                    if e.snap.status == "queued" {
                        e.snap.status = "cancelled".into();
                        e.snap.stage = "Cancelled".into();
                        e.snap.finished_at = Some(unix_now());
                    }
                    write_json(&mut stream, 200, &serde_json::json!({"ok": true}))
                }
                _ => write_json(&mut stream, 404, &serde_json::json!({"error": "not found"})),
            }
        }
        _ => write_json(&mut stream, 404, &serde_json::json!({"error": "not found"})),
    }
}

fn write_json<T: Serialize + ?Sized>(stream: &mut TcpStream, status: u16, value: &T) -> Result<()> {
    let body = serde_json::to_vec(value)?;
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}

fn http_post_json<T: Serialize>(url: &str, bearer: &str, payload: &T) -> Result<()> {
    let rest = url.strip_prefix("http://").context("only http:// callback URLs are supported")?;
    let (host_port, path) = match rest.split_once('/') {
        Some((hp, p)) => (hp, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };
    let body = serde_json::to_vec(payload)?;
    let mut stream = TcpStream::connect(&addr)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let auth_line = if bearer.trim().is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {}\r\n", bearer.trim())
    };
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\n{auth_line}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(req.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    let mut resp = [0u8; 256];
    let n = stream.read(&mut resp).unwrap_or(0);
    let first = String::from_utf8_lossy(&resp[..n]);
    if let Some(line) = first.lines().next()
        && !line.contains(" 2")
    {
        bail!("callback returned: {line}");
    }
    Ok(())
}
