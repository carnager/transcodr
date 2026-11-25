//! Bitmap subtitle OCR: extract cues (PGS / VobSub / DVB…) -> numbered contact sheets ->
//! vision LLM CLI (or tesseract) -> timed text cues -> SRT.
//!
//! Reliability: every requested cue ID is validated; incomplete batches are retried with
//! backoff, then split, then the still-missing cues fall back to tesseract. Finished
//! batches are cached on disk so a re-run reuses them.

mod bitmap;
mod cache;
mod engines;
mod extract;
mod pgs;
mod sheet;
mod vobsub;

use crate::model::{OcrEngine, OcrOptions, SubtitleStream, normalize_lang};
use crate::proc::{Cancel, is_cancelled};
use anyhow::{Context, Result, bail};
use engines::TextMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    pub id: u32,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    /// Normalised cue bitmap. Only valid while the work dir exists (i.e. for previews;
    /// `run_track` deletes its work dir before returning).
    pub image: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct OcrReport {
    pub cues: Vec<Cue>,
    /// Cues that ended up with no transcription at all (kept in `cues` with empty text).
    pub missing: usize,
    /// Batches where (some) cues had to be read by the tesseract fallback.
    pub fallback_batches: usize,
    /// Every batch came from the on-disk cache.
    pub from_cache: bool,
    /// Batches where the engine put rows under the wrong IDs and they were redone.
    pub realigned_batches: usize,
}

#[derive(Debug, Clone)]
pub struct OcrPreview {
    pub sheet: PathBuf,
    pub cues: Vec<Cue>,
    pub notice: Option<String>,
    pub work_dir: PathBuf,
}

/// A cue bitmap saved to disk, before OCR.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExtractedCue {
    pub id: u32,
    pub start_ms: i64,
    pub end_ms: i64,
    pub image: PathBuf,
}

/// Output of the bitmap decoders.
pub(crate) struct DecodedCue {
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    pub img: bitmap::Rgba,
}

fn clamp_batch(n: usize) -> usize {
    n.clamp(4, 40)
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Full track: extract cues -> contact sheets -> OCR -> cues with text.
pub fn run_track(
    video: &Path,
    stream: &SubtitleStream,
    opts: &OcrOptions,
    cancel: &Cancel,
    progress: &mut dyn FnMut(&str, f64),
) -> Result<OcrReport> {
    let lang = normalize_lang(&stream.language);
    let work = cache::new_work_dir("track")?;
    let _guard = cache::DirGuard(Some(work.clone()));

    progress(&format!("Extracting bitmap subtitles ({} #{})…", lang.to_uppercase(), stream.index), 1.0);
    let cues = extract::extract(video, stream, &work, None, cancel, &mut |m| progress(m, 5.0))?;
    if cues.is_empty() {
        bail!("no readable bitmap cues found in subtitle stream #{}", stream.index);
    }
    progress(&format!("Extracted {} subtitle bitmaps", cues.len()), 10.0);

    let cache = cache::BatchCache::for_track(&cache::cache_key(video, stream.index, &lang, opts));
    // One backend per parallel worker (Tesseract parallelises internally, so it gets one).
    let workers = if opts.engine == OcrEngine::Tesseract { 1 } else { opts.parallel.clamp(1, 8) };
    let mut backend_store: Vec<CliBackend> = (0..workers).map(|_| CliBackend { opts, lang: lang.clone(), work: work.clone(), cancel, batch_total: 0, batch_idx: 0 }).collect();
    let mut backends: Vec<&mut (dyn Backend + Send)> = backend_store.iter_mut().map(|b| b as &mut (dyn Backend + Send)).collect();
    let mut ocr_progress = |msg: &str, frac: f64| progress(msg, 10.0 + frac * 90.0);
    let report = ocr_all(&cues, opts, &cache, &mut backends, cancel, &mut ocr_progress)?;
    progress(&format!("OCR complete: {} cues", report.cues.len()), 100.0);
    Ok(report)
}

/// Quick test: first `max_cues` cues, one sheet, one OCR call. The caller deletes
/// `work_dir` when its dialog closes.
pub fn preview(
    video: &Path,
    stream: &SubtitleStream,
    opts: &OcrOptions,
    max_cues: usize,
    cancel: &Cancel,
    progress: &mut dyn FnMut(&str),
) -> Result<OcrPreview> {
    let lang = normalize_lang(&stream.language);
    let work = cache::new_work_dir("preview")?;
    let guard = cache::DirGuard(Some(work.clone()));
    let max_cues = max_cues.clamp(1, 40);

    let cues = extract::extract(video, stream, &work, Some(max_cues), cancel, progress)?;
    if cues.is_empty() {
        bail!("no bitmap subtitle cues found in stream #{}", stream.index);
    }
    let sheet_path = work.join("preview_sheet.png");
    sheet::build(&cues, &sheet_path, &sheet::SheetInfo { language: &lang, batch_idx: 1, batch_total: 1 })?;

    let mut notice = None;
    let map: TextMap = if opts.engine == OcrEngine::Tesseract {
        progress(&format!("Running Tesseract on {} cues…", cues.len()));
        engines::tesseract_batch(&cues, &lang, &work, cancel)?
    } else {
        progress(&format!("Sending {}-cue sheet to {}…", cues.len(), opts.engine.label()));
        match engines::ocr_sheet(opts.engine, &opts.model, &sheet_path, &cues, &lang, &[], cancel) {
            Ok(m) => {
                let missing = cues.iter().filter(|c| !m.contains_key(&c.id)).count();
                if missing > 0 {
                    notice = Some(format!(
                        "{} omitted {missing} of {} cues in this test (a full run retries those).",
                        opts.engine.label(),
                        cues.len()
                    ));
                }
                m
            }
            Err(e) if is_cancelled(&e) => return Err(e),
            Err(e) if engines::tesseract_available() => {
                notice = Some(format!("{} failed ({e:#}); showing the local Tesseract fallback instead.", opts.engine.label()));
                engines::tesseract_batch(&cues, &lang, &work, cancel)?
            }
            Err(e) => return Err(e),
        }
    };
    let cues = cues
        .into_iter()
        .map(|c| Cue { id: c.id, start_ms: c.start_ms, end_ms: c.end_ms, text: map.get(&c.id).cloned().unwrap_or_default(), image: c.image })
        .collect();
    Ok(OcrPreview { sheet: sheet_path, cues, notice, work_dir: guard.keep() })
}

fn srt_time(ms: i64) -> String {
    let ms = ms.max(0);
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// Write SRT. `window = Some((start_s, end_s))` keeps only cues overlapping the window and
/// shifts times so start_s becomes 0. Skips empty cues, renumbers. Returns number written.
pub fn write_srt(cues: &[Cue], path: &Path, window: Option<(f64, f64)>) -> Result<usize> {
    let (w0, w1) = match window {
        Some((s, e)) => ((s * 1000.0).round() as i64, (e * 1000.0).round() as i64),
        None => (0, i64::MAX),
    };
    let mut sorted: Vec<&Cue> = cues.iter().collect();
    sorted.sort_by_key(|c| c.start_ms);
    let mut out = String::new();
    let mut n = 0;
    for c in sorted {
        let text = c.text.trim();
        if text.is_empty() || c.end_ms <= w0 || c.start_ms >= w1 {
            continue;
        }
        let start = c.start_ms.max(w0) - w0;
        let end = c.end_ms.min(w1) - w0;
        if end <= start {
            continue;
        }
        n += 1;
        out.push_str(&format!("{n}\n{} --> {}\n{text}\n\n", srt_time(start), srt_time(end)));
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, out).with_context(|| format!("writing {}", path.display()))?;
    Ok(n)
}

/// Remove temp dirs this module created that are older than a day (and cache entries
/// untouched for 30 days).
pub fn cleanup_stale() {
    cache::cleanup_stale();
}

// ---------------------------------------------------------------------------
// Batch orchestration (engine calls injectable for tests)
// ---------------------------------------------------------------------------

pub(crate) trait Backend {
    /// Is the primary engine tesseract itself (no LLM, no retries)?
    fn is_tesseract(&self) -> bool;
    fn begin_batch(&mut self, idx: usize, total: usize);
    /// One LLM call for these cues; `attempt` is only used to name files.
    fn llm(&mut self, cues: &[ExtractedCue], context: &[String], attempt: usize) -> Result<TextMap>;
    /// Tesseract on these cues, or None if tesseract isn't installed.
    fn fallback(&mut self, cues: &[ExtractedCue]) -> Option<Result<TextMap>>;
    fn fallback_available(&self) -> bool;
    /// Wait before retry number `attempt` (1-based). Must honour cancel.
    fn backoff(&mut self, attempt: usize) -> Result<()>;
    /// A cheap independent reading (Tesseract) used to spot rows the LLM put under the
    /// wrong ID, and as context for batches that run in parallel. None = unavailable.
    fn reference(&mut self, _cues: &[ExtractedCue]) -> Option<TextMap> {
        None
    }
}

struct CliBackend<'a> {
    opts: &'a OcrOptions,
    lang: String,
    work: PathBuf,
    cancel: &'a Cancel,
    batch_idx: usize,
    batch_total: usize,
}

impl Backend for CliBackend<'_> {
    fn is_tesseract(&self) -> bool {
        self.opts.engine == OcrEngine::Tesseract
    }
    fn begin_batch(&mut self, idx: usize, total: usize) {
        self.batch_idx = idx;
        self.batch_total = total;
    }
    fn llm(&mut self, cues: &[ExtractedCue], context: &[String], attempt: usize) -> Result<TextMap> {
        let (first, last) = (cues[0].id, cues[cues.len() - 1].id);
        let sheet_path = self.work.join("sheets").join(format!("sheet_{first:05}_{last:05}_{attempt}.png"));
        let info = sheet::SheetInfo { language: &self.lang, batch_idx: self.batch_idx, batch_total: self.batch_total };
        sheet::build(cues, &sheet_path, &info)?;
        let r = engines::ocr_sheet(self.opts.engine, &self.opts.model, &sheet_path, cues, &self.lang, context, self.cancel);
        let _ = std::fs::remove_file(&sheet_path);
        r
    }
    fn fallback(&mut self, cues: &[ExtractedCue]) -> Option<Result<TextMap>> {
        engines::tesseract_available().then(|| engines::tesseract_batch(cues, &self.lang, &self.work, self.cancel))
    }
    fn fallback_available(&self) -> bool {
        engines::tesseract_available()
    }
    fn reference(&mut self, cues: &[ExtractedCue]) -> Option<TextMap> {
        if self.opts.engine == OcrEngine::Tesseract || !engines::tesseract_available() {
            return None;
        }
        engines::tesseract_batch(cues, &self.lang, &self.work, self.cancel).ok()
    }
    fn backoff(&mut self, attempt: usize) -> Result<()> {
        let wait = Duration::from_secs(3 * attempt as u64);
        let t0 = std::time::Instant::now();
        while t0.elapsed() < wait {
            self.cancel.check()?;
            std::thread::sleep(Duration::from_millis(100));
        }
        self.cancel.check()
    }
}

#[derive(Debug, Default)]
struct BatchOutcome {
    texts: TextMap,
    used_fallback: bool,
    /// No LLM call for this batch succeeded at all.
    llm_dead: bool,
    /// Rows came back under the wrong IDs and the batch was redone.
    realigned: bool,
    last_err: Option<String>,
}

const LLM_ATTEMPTS: usize = 3; // first try + 2 retries

/// Letters/digits only, lowercased; Tesseract's `|` for `I` is mapped back.
fn simplify(s: &str) -> Vec<char> {
    s.replace("<i>", "").replace("</i>", "").replace('|', "i").to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Character-bigram Dice similarity, 0.0..=1.0.
fn similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (simplify(a), simplify(b));
    if a.len() < 2 || b.len() < 2 {
        return if a == b { 1.0 } else { 0.0 };
    }
    let mut grams: std::collections::HashMap<(char, char), i32> = std::collections::HashMap::new();
    for w in a.windows(2) {
        *grams.entry((w[0], w[1])).or_default() += 1;
    }
    let mut shared = 0;
    for w in b.windows(2) {
        if let Some(n) = grams.get_mut(&(w[0], w[1]))
            && *n > 0
        {
            *n -= 1;
            shared += 1;
        }
    }
    2.0 * shared as f64 / (a.len() - 1 + b.len() - 1) as f64
}

/// Rows whose LLM text clearly belongs to a neighbouring row (per the reference reading)
/// rather than their own: the signature of the model shifting rows by one.
fn misaligned_rows(batch: &[ExtractedCue], llm: &TextMap, reference: &TextMap) -> Vec<u32> {
    let refs: Vec<Option<&String>> = batch.iter().map(|c| reference.get(&c.id)).collect();
    let mut out = Vec::new();
    for (i, c) in batch.iter().enumerate() {
        let Some(text) = llm.get(&c.id).filter(|t| !t.trim().is_empty()) else { continue };
        let own = refs[i].map(|r| similarity(text, r)).unwrap_or(0.0);
        let neighbour = [i.checked_sub(1), Some(i + 1)]
            .into_iter()
            .flatten()
            .filter_map(|j| refs.get(j).copied().flatten())
            .map(|r| similarity(text, r))
            .fold(0.0, f64::max);
        if neighbour > 0.6 && neighbour > own + 0.3 {
            out.push(c.id);
        }
    }
    out
}

/// An LLM answer where every text is empty is almost always "I couldn't see the image".
fn suspicious(map: &TextMap, asked: usize) -> bool {
    asked > 1 && !map.is_empty() && map.values().all(|t| t.trim().is_empty())
}

fn ocr_batch_reliable(batch: &[ExtractedCue], context: &[String], backend: &mut dyn Backend, skip_llm: bool, cancel: &Cancel) -> Result<BatchOutcome> {
    let mut out = BatchOutcome::default();
    let mut pending: Vec<ExtractedCue> = batch.to_vec();
    let mut any_ok = false;
    let mut attempt_no = 0;

    let call = |cues: &[ExtractedCue], backend: &mut dyn Backend, out: &mut BatchOutcome, attempt_no: &mut usize| -> Result<bool> {
        cancel.check()?;
        let r = backend.llm(cues, context, *attempt_no);
        *attempt_no += 1;
        match r {
            Ok(m) if !suspicious(&m, cues.len()) => {
                let m = engines::restrict(m, cues);
                out.texts.extend(m);
                Ok(true)
            }
            Ok(_) => {
                out.last_err = Some("engine returned only empty texts".into());
                Ok(false)
            }
            Err(e) if is_cancelled(&e) => Err(e),
            Err(e) => {
                out.last_err = Some(format!("{e:#}"));
                Ok(false)
            }
        }
    };

    if !skip_llm && !backend.is_tesseract() {
        for attempt in 0..LLM_ATTEMPTS {
            if attempt > 0 {
                backend.backoff(attempt)?;
            }
            any_ok |= call(&pending, backend, &mut out, &mut attempt_no)?;
            pending.retain(|c| !out.texts.contains_key(&c.id));
            if pending.is_empty() {
                break;
            }
        }
        if pending.len() > 1 {
            let mid = pending.len() / 2;
            let halves = [pending[..mid].to_vec(), pending[mid..].to_vec()];
            for half in halves {
                any_ok |= call(&half, backend, &mut out, &mut attempt_no)?;
            }
            pending.retain(|c| !out.texts.contains_key(&c.id));
        }
        out.llm_dead = !any_ok;

        // Row-shift check against an independent reading.
        if any_ok
            && let Some(reference) = backend.reference(batch)
        {
            let bad = misaligned_rows(batch, &out.texts, &reference);
            if bad.len() >= 2 {
                out.realigned = true;
                // Retry in halves: fewer rows per sheet is the usual cure.
                let mid = batch.len() / 2;
                for half in [&batch[..mid], &batch[mid..]] {
                    if !half.is_empty() {
                        call(half, backend, &mut out, &mut attempt_no)?;
                    }
                }
                // Still shifted: trust the reference for the rows that disagree.
                let still = misaligned_rows(batch, &out.texts, &reference);
                if still.len() >= 2 {
                    for id in still {
                        if let Some(r) = reference.get(&id) {
                            out.texts.insert(id, r.clone());
                        }
                    }
                    out.used_fallback = true;
                }
            }
        }
    }

    if !pending.is_empty() {
        match backend.fallback(&pending) {
            Some(Ok(m)) => {
                let m = engines::restrict(m, &pending);
                out.used_fallback = !backend.is_tesseract();
                out.texts.extend(m);
            }
            Some(Err(e)) if is_cancelled(&e) => return Err(e),
            Some(Err(e)) => out.last_err = Some(format!("{e:#}")),
            None => {}
        }
    }
    Ok(out)
}

/// Give up on the LLM after this many consecutive batches where every call failed.
const DEAD_STREAK: usize = 2;

fn ocr_all(
    cues: &[ExtractedCue],
    opts: &OcrOptions,
    cache: &cache::BatchCache,
    backends: &mut [&mut (dyn Backend + Send)],
    cancel: &Cancel,
    progress: &mut dyn FnMut(&str, f64),
) -> Result<OcrReport> {
    anyhow::ensure!(!backends.is_empty(), "no OCR backend");
    let batches: Vec<&[ExtractedCue]> = cues.chunks(clamp_batch(opts.batch_size)).collect();
    let total = batches.len();
    let mut report = OcrReport::default();
    let mut context: Vec<String> = Vec::new();
    let mut cached = 0;
    let mut dead_streak = 0;
    let mut skip_llm = false;
    let engine = opts.engine.label();
    let workers = backends.len();

    let mut bi = 0;
    while bi < total {
        cancel.check()?;
        // Next round: up to `workers` consecutive batches. Cached batches are taken as-is.
        let mut round: Vec<(usize, Option<TextMap>)> = Vec::new();
        let mut uncached = 0;
        while bi < total && uncached < workers {
            let hit = cache.load(batches[bi]).map(|h| h.texts);
            if hit.is_none() {
                uncached += 1;
            }
            round.push((bi, hit));
            bi += 1;
        }
        let first_id = batches[round[0].0][0].id;
        let last_id = *batches[round[round.len() - 1].0].last().map(|c| &c.id).unwrap();
        let who = if skip_llm { "Tesseract (fallback)" } else { engine };
        let frac = round[0].0 as f64 / total as f64;
        if uncached > 0 {
            let par = if uncached > 1 { format!(", {uncached} at once") } else { String::new() };
            progress(&format!("OCR with {who}: batches {}–{} of {total}{par} (cues {first_id}–{last_id} of {})…", round[0].0 + 1, round[round.len() - 1].0 + 1, cues.len()), frac);
        } else {
            progress(&format!("Batches {}–{} of {total} from cache", round[0].0 + 1, round[round.len() - 1].0 + 1), frac);
        }

        // Run the uncached batches of this round in parallel, one backend per worker.
        let jobs: Vec<usize> = round.iter().filter(|(_, hit)| hit.is_none()).map(|(i, _)| *i).collect();
        let start_context = context.clone();
        let ctx_lines = opts.context_lines;
        let outcomes: Vec<(usize, Result<BatchOutcome>)> = std::thread::scope(|s| {
            let handles: Vec<_> = jobs
                .iter()
                .zip(backends.iter_mut())
                .enumerate()
                .map(|(k, (&b, backend))| {
                    let batch = batches[b];
                    let start_context = &start_context;
                    let prev: Vec<ExtractedCue> = if k > 0 && ctx_lines > 0 {
                        // Not the first batch of the round: the real preceding lines aren't known
                        // yet, so use a quick independent reading of them as context.
                        let first = batch[0].id;
                        let before: Vec<&ExtractedCue> = cues.iter().filter(|c| c.id < first).collect();
                        before[before.len().saturating_sub(ctx_lines)..].iter().map(|c| (*c).clone()).collect()
                    } else {
                        Vec::new()
                    };
                    s.spawn(move || {
                        backend.begin_batch(b + 1, total);
                        let ctx: Vec<String> = if k == 0 {
                            start_context.clone()
                        } else if prev.is_empty() {
                            Vec::new()
                        } else {
                            let r = backend.reference(&prev).unwrap_or_default();
                            prev.iter().filter_map(|c| r.get(&c.id)).filter(|t| !t.trim().is_empty()).map(|t| t.replace('\n', " / ")).collect()
                        };
                        (b, ocr_batch_reliable(batch, &ctx, &mut **backend, skip_llm, cancel))
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("OCR worker panicked")).collect()
        });
        let mut fresh: std::collections::HashMap<usize, BatchOutcome> = std::collections::HashMap::new();
        for (b, r) in outcomes {
            fresh.insert(b, r?);
        }

        // Fold the round in, in order.
        for (b, hit) in round {
            let batch = batches[b];
            let texts = match hit {
                Some(t) => {
                    cached += 1;
                    t
                }
                None => {
                    let out = fresh.remove(&b).expect("missing batch outcome");
                    if out.used_fallback || skip_llm {
                        report.fallback_batches += 1;
                    }
                    if out.realigned {
                        report.realigned_batches += 1;
                    }
                    if out.llm_dead {
                        dead_streak += 1;
                        if dead_streak >= DEAD_STREAK && !skip_llm {
                            let why = out.last_err.clone().unwrap_or_default();
                            if !backends[0].fallback_available() {
                                bail!("{engine} failed on {dead_streak} batches in a row; giving up: {why}");
                            }
                            skip_llm = true;
                            progress(&format!("{engine} keeps failing ({why}); using Tesseract for the rest"), frac);
                        }
                    } else {
                        dead_streak = 0;
                    }
                    let complete = batch.iter().all(|c| out.texts.contains_key(&c.id));
                    if complete
                        && let Err(e) = cache.store(batch, &out.texts, out.used_fallback || skip_llm)
                    {
                        eprintln!("transcodr: could not write OCR cache: {e:#}");
                    }
                    out.texts
                }
            };
            for c in batch.iter() {
                let text = match texts.get(&c.id) {
                    Some(t) => t.clone(),
                    None => {
                        report.missing += 1;
                        String::new()
                    }
                };
                if !text.is_empty() && opts.context_lines > 0 {
                    context.push(text.replace('\n', " / "));
                    if context.len() > opts.context_lines {
                        context.remove(0);
                    }
                }
                report.cues.push(Cue { id: c.id, start_ms: c.start_ms, end_ms: c.end_ms, text, image: c.image.clone() });
            }
        }
    }
    report.from_cache = cached == total && total > 0;
    progress("OCR finished", 1.0);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn mk_cues(n: u32) -> Vec<ExtractedCue> {
        (1..=n).map(|id| ExtractedCue { id, start_ms: id as i64 * 1000, end_ms: id as i64 * 1000 + 800, image: PathBuf::new() }).collect()
    }

    /// Scriptable fake engine.
    #[derive(Default)]
    struct Fake {
        /// IDs the LLM never returns.
        never: HashSet<u32>,
        /// Fail the first N calls with an error.
        fail_first: usize,
        /// Drop these IDs only on the first call.
        drop_once: HashSet<u32>,
        /// LLM always errors.
        broken: bool,
        /// Refuse batches larger than this (simulates "too many rows, I skipped some").
        max_ok: usize,
        has_tess: bool,
        tess_skips: HashSet<u32>,
        calls: Vec<Vec<u32>>,
        contexts: Vec<Vec<String>>,
        tess_calls: Vec<Vec<u32>>,
        backoffs: usize,
    }

    impl Backend for Fake {
        fn is_tesseract(&self) -> bool {
            false
        }
        fn begin_batch(&mut self, _: usize, _: usize) {}
        fn llm(&mut self, cues: &[ExtractedCue], ctx: &[String], _attempt: usize) -> Result<TextMap> {
            let n = self.calls.len();
            self.calls.push(cues.iter().map(|c| c.id).collect());
            self.contexts.push(ctx.to_vec());
            if self.broken || n < self.fail_first {
                bail!("simulated CLI failure");
            }
            let mut m = TextMap::new();
            for c in cues {
                if self.never.contains(&c.id) || (n == 0 && self.drop_once.contains(&c.id)) {
                    continue;
                }
                if self.max_ok > 0 && cues.len() > self.max_ok && c.id % 2 == 0 {
                    continue;
                }
                m.insert(c.id, format!("line {}", c.id));
            }
            m.insert(9999, "hallucinated".into());
            Ok(m)
        }
        fn fallback(&mut self, cues: &[ExtractedCue]) -> Option<Result<TextMap>> {
            if !self.has_tess {
                return None;
            }
            self.tess_calls.push(cues.iter().map(|c| c.id).collect());
            Some(Ok(cues.iter().filter(|c| !self.tess_skips.contains(&c.id)).map(|c| (c.id, format!("tess {}", c.id))).collect()))
        }
        fn fallback_available(&self) -> bool {
            self.has_tess
        }
        fn backoff(&mut self, _: usize) -> Result<()> {
            self.backoffs += 1;
            Ok(())
        }
    }

    #[test]
    fn happy_path_single_call() {
        let cues = mk_cues(5);
        let mut f = Fake::default();
        let out = ocr_batch_reliable(&cues, &[], &mut f, false, &Cancel::new()).unwrap();
        assert_eq!(f.calls.len(), 1);
        assert_eq!(out.texts.len(), 5, "hallucinated id must be dropped");
        assert!(!out.used_fallback && !out.llm_dead);
    }

    #[test]
    fn retries_only_missing_ids() {
        let cues = mk_cues(6);
        let mut f = Fake { drop_once: [2, 5].into(), ..Default::default() };
        let out = ocr_batch_reliable(&cues, &[], &mut f, false, &Cancel::new()).unwrap();
        assert_eq!(f.calls, vec![vec![1, 2, 3, 4, 5, 6], vec![2, 5]]);
        assert_eq!(f.backoffs, 1);
        assert_eq!(out.texts[&5], "line 5");
    }

    #[test]
    fn transient_errors_then_success() {
        let cues = mk_cues(4);
        let mut f = Fake { fail_first: 2, ..Default::default() };
        let out = ocr_batch_reliable(&cues, &[], &mut f, false, &Cancel::new()).unwrap();
        assert_eq!(f.calls.len(), 3);
        assert_eq!(out.texts.len(), 4);
        assert!(!out.llm_dead);
    }

    #[test]
    fn split_recovers_large_batch() {
        // Engine drops even IDs whenever it's given more than 3 rows.
        let cues = mk_cues(6);
        let mut f = Fake { max_ok: 3, ..Default::default() };
        let out = ocr_batch_reliable(&cues, &[], &mut f, false, &Cancel::new()).unwrap();
        // 1 full call + 2 retries of [2,4,6] (3 rows: ok on first retry) -> no split needed
        assert_eq!(f.calls[1], vec![2, 4, 6]);
        assert_eq!(out.texts.len(), 6);

        let cues = mk_cues(12);
        let mut f = Fake { max_ok: 3, ..Default::default() };
        let out = ocr_batch_reliable(&cues, &[], &mut f, false, &Cancel::new()).unwrap();
        // 12 -> evens missing (6 rows, still >3) x2 retries -> split into [2,4,6] and [8,10,12].
        assert_eq!(f.calls.len(), 5);
        assert_eq!(f.calls[3], vec![2, 4, 6]);
        assert_eq!(f.calls[4], vec![8, 10, 12]);
        assert_eq!(out.texts.len(), 12);
        assert!(!out.used_fallback);
    }

    #[test]
    fn tesseract_fills_only_the_gaps() {
        let cues = mk_cues(5);
        let mut f = Fake { never: [3].into(), has_tess: true, ..Default::default() };
        let out = ocr_batch_reliable(&cues, &[], &mut f, false, &Cancel::new()).unwrap();
        // 1 + 2 retries for [3]; single pending cue -> no split.
        assert_eq!(f.calls.len(), 3);
        assert_eq!(f.tess_calls, vec![vec![3]]);
        assert_eq!(out.texts[&3], "tess 3");
        assert_eq!(out.texts[&1], "line 1");
        assert!(out.used_fallback);
    }

    #[test]
    fn missing_is_counted_not_dropped() {
        let cues = mk_cues(8);
        let mut f = Fake { never: [2, 7].into(), has_tess: true, tess_skips: [7].into(), ..Default::default() };
        let opts = OcrOptions { batch_size: 4, ..Default::default() };
        let cache = cache::BatchCache::new(None);
        let r = ocr_all(&cues, &opts, &cache, &mut [&mut f], &Cancel::new(), &mut |_, _| {}).unwrap();
        assert_eq!(r.cues.len(), 8);
        assert_eq!(r.missing, 1);
        assert_eq!(r.cues[6].text, "");
        assert_eq!(r.cues[1].text, "tess 2");
        assert_eq!(r.fallback_batches, 2);
        assert!(!r.from_cache);
    }

    #[test]
    fn dead_engine_switches_to_tesseract() {
        let cues = mk_cues(20);
        let mut f = Fake { broken: true, has_tess: true, ..Default::default() };
        let opts = OcrOptions { batch_size: 4, ..Default::default() };
        let r = ocr_all(&cues, &opts, &cache::BatchCache::new(None), &mut [&mut f], &Cancel::new(), &mut |_, _| {}).unwrap();
        // 2 batches x (3 attempts + 2 halves), then LLM is skipped.
        assert_eq!(f.calls.len(), 10);
        assert_eq!(r.missing, 0);
        assert_eq!(r.fallback_batches, 5);

        let mut f = Fake { broken: true, has_tess: false, ..Default::default() };
        let err = ocr_all(&cues, &opts, &cache::BatchCache::new(None), &mut [&mut f], &Cancel::new(), &mut |_, _| {}).unwrap_err();
        assert!(err.to_string().contains("giving up"), "{err}");
    }

    #[test]
    fn context_lines_roll() {
        let cues = mk_cues(12);
        let mut f = Fake::default();
        let opts = OcrOptions { batch_size: 4, context_lines: 3, ..Default::default() };
        ocr_all(&cues, &opts, &cache::BatchCache::new(None), &mut [&mut f], &Cancel::new(), &mut |_, _| {}).unwrap();
        assert!(f.contexts[0].is_empty());
        assert_eq!(f.contexts[1], vec!["line 2", "line 3", "line 4"]);
        assert_eq!(f.contexts[2], vec!["line 6", "line 7", "line 8"]);
    }

    #[test]
    fn cache_reuse_after_failure() {
        let dir = cache::new_work_dir("test-ocrall").unwrap();
        let _g = cache::DirGuard(Some(dir.clone()));
        let cache = cache::BatchCache::new(Some(dir.join("key")));
        let cues = mk_cues(8);
        let opts = OcrOptions { batch_size: 4, ..Default::default() };

        // First run: cancelled after the first batch.
        let cancel = Cancel::new();
        let c2 = cancel.clone();
        let mut f = Fake::default();
        let mut seen = 0;
        let err = ocr_all(&cues, &opts, &cache, &mut [&mut f], &cancel, &mut |_, _| {
            seen += 1;
            if seen == 2 {
                c2.cancel();
            }
        })
        .unwrap_err();
        assert!(is_cancelled(&err));
        assert_eq!(f.calls.len(), 1);

        // Second run: batch 1 from cache, batch 2 via the engine.
        let mut f = Fake::default();
        let r = ocr_all(&cues, &opts, &cache, &mut [&mut f], &Cancel::new(), &mut |_, _| {}).unwrap();
        assert_eq!(f.calls, vec![vec![5, 6, 7, 8]]);
        assert!(!r.from_cache);
        assert_eq!(r.cues[0].text, "line 1");

        // Third run: everything cached.
        let mut f = Fake::default();
        let r = ocr_all(&cues, &opts, &cache, &mut [&mut f], &Cancel::new(), &mut |_, _| {}).unwrap();
        assert!(f.calls.is_empty());
        assert!(r.from_cache);

        // Incomplete batches are not cached.
        let cache2 = cache::BatchCache::new(Some(dir.join("key2")));
        let mut f = Fake { never: [1].into(), ..Default::default() };
        ocr_all(&cues, &opts, &cache2, &mut [&mut f], &Cancel::new(), &mut |_, _| {}).unwrap();
        assert!(cache2.load(&cues[..4]).is_none());
        assert!(cache2.load(&cues[4..]).is_some());
    }

    #[test]
    fn empty_answers_are_treated_as_failure() {
        struct Blank(usize);
        impl Backend for Blank {
            fn is_tesseract(&self) -> bool {
                false
            }
            fn begin_batch(&mut self, _: usize, _: usize) {}
            fn llm(&mut self, cues: &[ExtractedCue], _: &[String], _: usize) -> Result<TextMap> {
                self.0 += 1;
                Ok(cues.iter().map(|c| (c.id, String::new())).collect())
            }
            fn fallback(&mut self, _: &[ExtractedCue]) -> Option<Result<TextMap>> {
                None
            }
            fn fallback_available(&self) -> bool {
                false
            }
            fn backoff(&mut self, _: usize) -> Result<()> {
                Ok(())
            }
        }
        let mut b = Blank(0);
        let out = ocr_batch_reliable(&mk_cues(4), &[], &mut b, false, &Cancel::new()).unwrap();
        assert!(out.llm_dead);
        assert!(out.texts.is_empty());
        assert_eq!(b.0, 5);
    }

    fn cue(id: u32, s: i64, e: i64, t: &str) -> Cue {
        Cue { id, start_ms: s, end_ms: e, text: t.into(), image: PathBuf::new() }
    }

    #[test]
    fn srt_plain_and_windowed() {
        let dir = cache::new_work_dir("test-srt").unwrap();
        let _g = cache::DirGuard(Some(dir.clone()));
        let cues = vec![
            cue(1, 1000, 2500, "One"),
            cue(2, 3000, 4000, "  "),
            cue(3, 9_500, 11_000, "Two\nlines"),
            cue(4, 12_000, 13_000, "Three"),
            cue(5, 3_725_042, 3_726_000, "Late"),
        ];
        let p = dir.join("sub/a.srt");
        assert_eq!(write_srt(&cues, &p, None).unwrap(), 4);
        let s = std::fs::read_to_string(&p).unwrap();
        assert!(s.starts_with("1\n00:00:01,000 --> 00:00:02,500\nOne\n\n2\n00:00:09,500 --> 00:00:11,000\nTwo\nlines\n\n"));
        assert!(s.contains("4\n01:02:05,042 --> 01:02:06,000\nLate\n"));

        // Window 10s..12.5s: cue 3 overlaps (clipped to start at 0), cue 4 clipped at end.
        assert_eq!(write_srt(&cues, &p, Some((10.0, 12.5))).unwrap(), 2);
        let s = std::fs::read_to_string(&p).unwrap();
        assert_eq!(s, "1\n00:00:00,000 --> 00:00:01,000\nTwo\nlines\n\n2\n00:00:02,000 --> 00:00:02,500\nThree\n\n");
        // Window with nothing in it.
        assert_eq!(write_srt(&cues, &p, Some((20.0, 30.0))).unwrap(), 0);
    }
}

/// Manual benchmark (real Claude calls): `OCR_BENCH_VIDEO=… OCR_BENCH_STREAM=5 OCR_BENCH_REF=ref.srt
/// cargo test --release bench_claude -- --ignored --nocapture`
#[cfg(test)]
mod bench {
    use super::*;
    use std::time::Instant;

    fn reference(path: &str) -> Vec<String> {
        let txt = std::fs::read_to_string(path).unwrap();
        txt.split("\n\n").filter_map(|b| {
            let lines: Vec<&str> = b.lines().collect();
            (lines.len() >= 3).then(|| lines[2..].join("\n"))
        }).collect()
    }

    fn norm(s: &str) -> String {
        s.replace("<i>", "").replace("</i>", "").split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
    }

    #[test]
    #[ignore]
    fn bench_claude() {
        let video = std::env::var("OCR_BENCH_VIDEO").expect("OCR_BENCH_VIDEO");
        let index: u32 = std::env::var("OCR_BENCH_STREAM").unwrap().parse().unwrap();
        let refs = reference(&std::env::var("OCR_BENCH_REF").unwrap());
        let variants = std::env::var("OCR_BENCH_VARIANTS").unwrap_or_else(|_| "A20,B20,C20,C40".into());
        let stream = SubtitleStream { index, order: 0, codec: "hdmv_pgs_subtitle".into(), language: "eng".into(), title: String::new(), is_bitmap: true, is_default: false, is_forced: false };
        let work = std::env::temp_dir().join("transcodr-ocr-bench");
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        let cancel = Cancel::new();
        let cues = extract::extract(Path::new(&video), &stream, &work, Some(80), &cancel, &mut |_| {}).unwrap();
        println!("extracted {} cues", cues.len());
        if variants == "P4" {
            let t = Instant::now();
            let handles: Vec<_> = (0..4).map(|k| {
                let batch: Vec<ExtractedCue> = cues[k * 20..(k + 1) * 20].to_vec();
                let sheet_path = work.join(format!("par{k}.png"));
                sheet::build(&batch, &sheet_path, &sheet::SheetInfo { language: "eng", batch_idx: k + 1, batch_total: 4 }).unwrap();
                let prompt = engines::build_prompt(&batch, "eng", &[]);
                let refs = refs.clone();
                std::thread::spawn(move || {
                    let t0 = Instant::now();
                    let r = engines::run_claude_inline("", &sheet_path, &prompt, Some(engines::CLAUDE_OCR_SYSTEM), &Cancel::new());
                    let map = engines::restrict(r.ok().and_then(|raw| engines::extract_cues(&raw)).unwrap_or_default(), &batch);
                    let exact = batch.iter().enumerate().filter(|(i, c)| map.get(&c.id).map(|t| norm(t)) == refs.get(k * 20 + i).map(|r| norm(r))).count();
                    (k, t0.elapsed().as_secs_f64(), map.len(), exact)
                })
            }).collect();
            for h in handles {
                let (k, s, n, exact) = h.join().unwrap();
                println!("P4 batch {}: {s:.1}s | {n} of 20 returned | {exact} of 20 identical", k + 1);
            }
            println!("P4 wall time for 80 lines: {:.1}s", t.elapsed().as_secs_f64());
            return;
        }
        for v in variants.split(',') {
            let n: usize = v[1..].parse().unwrap();
            let batch = &cues[..n.min(cues.len())];
            let sheet_path = work.join(format!("sheet{n}.png"));
            sheet::build(batch, &sheet_path, &sheet::SheetInfo { language: "eng", batch_idx: 1, batch_total: 1 }).unwrap();
            let png = std::fs::read(&sheet_path).unwrap();
            let (w, h) = (u32::from_be_bytes(png[16..20].try_into().unwrap()), u32::from_be_bytes(png[20..24].try_into().unwrap()));
            let prompt = engines::build_prompt(batch, "eng", &[]);
            let t = Instant::now();
            let raw = match &v[..1] {
                "A" => engines::run_llm(OcrEngine::Claude, "", &sheet_path, &prompt, &cancel),
                "B" => engines::run_claude_inline("", &sheet_path, &prompt, None, &cancel),
                _ => engines::run_claude_inline("", &sheet_path, &prompt, Some(engines::CLAUDE_OCR_SYSTEM), &cancel),
            };
            let secs = t.elapsed().as_secs_f64();
            match raw {
                Ok(raw) => {
                    let map = engines::restrict(engines::extract_cues(&raw).unwrap_or_default(), batch);
                    let exact = batch.iter().enumerate().filter(|(i, c)| map.get(&c.id).map(|t| norm(t)) == refs.get(*i).map(|r| norm(r))).count();
                    println!("{v}: sheet {w}x{h} | {secs:.1}s | {} of {n} returned | {exact} of {n} identical to reference", map.len());
                    for (i, c) in batch.iter().enumerate() {
                        let got = map.get(&c.id).map(|t| norm(t)).unwrap_or_default();
                        let want = refs.get(i).map(|r| norm(r)).unwrap_or_default();
                        if got != want {
                            println!("    #{}: got {got:?} / ref {want:?}", c.id);
                        }
                    }
                }
                Err(e) => println!("{v}: FAILED after {secs:.1}s: {e:#}"),
            }
        }
    }
}

#[cfg(test)]
mod tess_timing {
    use super::*;
    #[test]
    #[ignore]
    fn tesseract_batch_time() {
        let video = std::env::var("OCR_BENCH_VIDEO").unwrap();
        let stream = SubtitleStream { index: 5, order: 0, codec: "hdmv_pgs_subtitle".into(), language: "eng".into(), title: String::new(), is_bitmap: true, is_default: false, is_forced: false };
        let work = std::env::temp_dir().join("transcodr-tess-timing");
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        let cues = extract::extract(Path::new(&video), &stream, &work, Some(20), &Cancel::new(), &mut |_| {}).unwrap();
        let t = std::time::Instant::now();
        let m = engines::tesseract_batch(&cues, "eng", &work, &Cancel::new()).unwrap();
        println!("tesseract: {} lines in {:.2}s", m.len(), t.elapsed().as_secs_f64());
        for c in cues.iter().take(6) {
            println!("  #{}: {:?}", c.id, m.get(&c.id));
        }
    }
}

#[cfg(test)]
mod parallel_and_shift_tests {
    use super::*;

    fn mk(n: u32) -> Vec<ExtractedCue> {
        (1..=n).map(|id| ExtractedCue { id, start_ms: id as i64 * 1000, end_ms: id as i64 * 1000 + 800, image: PathBuf::new() }).collect()
    }
    fn truth(id: u32) -> String {
        const W: [&str; 8] = ["Where were you last night?", "I was at home, honestly.", "I don't believe you.", "Sounds like something I might teach a puppy.", "Is that so bad?", "The arson investigator said", "somewhere in the middle of the church.", "I was also able to get one fingerprint"];
        format!("{} {id}", W[id as usize % W.len()])
    }

    /// LLM that shifts rows by one when given more than `shift_over` rows; Tesseract-like reference is correct.
    struct Shifty {
        shift_over: usize,
        calls: Vec<usize>,
        refs: usize,
    }
    impl Backend for Shifty {
        fn is_tesseract(&self) -> bool {
            false
        }
        fn begin_batch(&mut self, _: usize, _: usize) {}
        fn llm(&mut self, cues: &[ExtractedCue], _: &[String], _: usize) -> Result<TextMap> {
            self.calls.push(cues.len());
            let shifted = cues.len() > self.shift_over;
            Ok(cues.iter().enumerate().map(|(i, c)| {
                let src = if shifted { cues.get(i + 1).unwrap_or(c).id } else { c.id };
                (c.id, truth(src))
            }).collect())
        }
        fn fallback(&mut self, _: &[ExtractedCue]) -> Option<Result<TextMap>> {
            None
        }
        fn fallback_available(&self) -> bool {
            false
        }
        fn backoff(&mut self, _: usize) -> Result<()> {
            Ok(())
        }
        fn reference(&mut self, cues: &[ExtractedCue]) -> Option<TextMap> {
            self.refs += 1;
            Some(cues.iter().map(|c| (c.id, truth(c.id).replace('I', "|"))).collect())
        }
    }

    #[test]
    fn similarity_basics() {
        assert!(similarity("I was at home.", "| was at home") > 0.95);
        assert!(similarity("<i>Previously on Dexter...</i>", "Previously on Dexter...") > 0.99);
        assert!(similarity("Where were you?", "Is that so bad?") < 0.3);
    }

    #[test]
    fn shifted_rows_are_detected_and_redone() {
        let cues = mk(8);
        let mut b = Shifty { shift_over: 4, calls: vec![], refs: 0 };
        let out = ocr_batch_reliable(&cues, &[], &mut b, false, &Cancel::new()).unwrap();
        assert!(out.realigned);
        assert_eq!(b.calls, vec![8, 4, 4], "one full call, then two halves");
        for c in &cues {
            assert_eq!(out.texts[&c.id], truth(c.id), "cue {}", c.id);
        }
        assert!(!out.used_fallback);
    }

    #[test]
    fn unfixable_shift_falls_back_to_reference_rows() {
        let cues = mk(8);
        let mut b = Shifty { shift_over: 1, calls: vec![], refs: 0 };
        let out = ocr_batch_reliable(&cues, &[], &mut b, false, &Cancel::new()).unwrap();
        assert!(out.realigned && out.used_fallback);
        // Every row now matches its own reference reading.
        assert!(misaligned_rows(&cues, &out.texts, &b.reference(&cues).unwrap()).len() < 2);
    }

    #[test]
    fn correct_answers_are_left_alone() {
        let cues = mk(8);
        let mut b = Shifty { shift_over: 100, calls: vec![], refs: 0 };
        let out = ocr_batch_reliable(&cues, &[], &mut b, false, &Cancel::new()).unwrap();
        assert!(!out.realigned);
        assert_eq!(b.calls, vec![8]);
    }

    #[test]
    fn parallel_workers_keep_order_and_share_the_work() {
        let cues = mk(40);
        let opts = OcrOptions { batch_size: 4, context_lines: 2, ..Default::default() };
        let mut w: Vec<Shifty> = (0..4).map(|_| Shifty { shift_over: 100, calls: vec![], refs: 0 }).collect();
        let mut backends: Vec<&mut (dyn Backend + Send)> = w.iter_mut().map(|b| b as &mut (dyn Backend + Send)).collect();
        let r = ocr_all(&cues, &opts, &cache::BatchCache::new(None), &mut backends, &Cancel::new(), &mut |_, _| {}).unwrap();
        assert_eq!(r.cues.len(), 40);
        for (i, c) in r.cues.iter().enumerate() {
            assert_eq!(c.id, i as u32 + 1);
            assert_eq!(c.text, truth(c.id));
        }
        // 10 batches over 4 workers: 3 rounds (4+4+2).
        let per_worker: Vec<usize> = w.iter().map(|b| b.calls.len()).collect();
        assert_eq!(per_worker, vec![3, 3, 2, 2]);
        assert_eq!(r.missing, 0);
    }
}

#[cfg(test)]
mod full_track_bench {
    use super::*;

    /// `OCR_BENCH_VIDEO=… OCR_BENCH_STREAM=5 OCR_BENCH_REF=ref.srt XDG_CACHE_HOME=<empty dir>
    ///  cargo test --release full_track -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn full_track() {
        let video = std::env::var("OCR_BENCH_VIDEO").unwrap();
        let index: u32 = std::env::var("OCR_BENCH_STREAM").unwrap().parse().unwrap();
        let reference = std::fs::read_to_string(std::env::var("OCR_BENCH_REF").unwrap()).unwrap();
        let refs: Vec<(i64, String)> = reference.split("\n\n").filter_map(|b| {
            let l: Vec<&str> = b.lines().collect();
            if l.len() < 3 { return None; }
            let t = l[1].split(" --> ").next()?;
            let p: Vec<i64> = t.split([':', ',']).filter_map(|x| x.parse().ok()).collect();
            Some((((p[0] * 60 + p[1]) * 60 + p[2]) * 1000 + p[3], l[2..].join("\n")))
        }).collect();
        let stream = SubtitleStream { index, order: 0, codec: "hdmv_pgs_subtitle".into(), language: "eng".into(), title: String::new(), is_bitmap: true, is_default: false, is_forced: false };
        let mut opts = OcrOptions::default();
        if std::env::var("OCR_BENCH_ENGINE").as_deref() == Ok("tesseract") {
            opts.engine = OcrEngine::Tesseract;
        }
        let t = std::time::Instant::now();
        let mut last = String::new();
        let r = run_track(Path::new(&video), &stream, &opts, &Cancel::new(), &mut |m, _| {
            if m != last { last = m.to_string(); }
        }).unwrap();
        let secs = t.elapsed().as_secs_f64();
        let norm = |s: &str| s.replace("<i>", "").replace("</i>", "").split_whitespace().collect::<Vec<_>>().join(" ");
        let mut same = 0;
        let mut diffs = Vec::new();
        for c in &r.cues {
            match refs.iter().find(|(ms, _)| (*ms - c.start_ms).abs() < 50) {
                Some((_, want)) if norm(want) == norm(&c.text) => same += 1,
                Some((_, want)) => diffs.push(format!("#{} got {:?} / before {:?}", c.id, norm(&c.text), norm(want))),
                None => diffs.push(format!("#{} no earlier line at this time: {:?}", c.id, c.text)),
            }
        }
        println!("{} lines in {secs:.0}s | identical to earlier run: {same} | missing {} | fallback batches {} | realigned batches {} | from cache {}",
            r.cues.len(), r.missing, r.fallback_batches, r.realigned_batches, r.from_cache);
        for d in diffs.iter().take(25) {
            println!("  {d}");
        }
        if diffs.len() > 25 {
            println!("  … {} more", diffs.len() - 25);
        }
    }
}

#[cfg(test)]
mod method_bench {
    use super::*;
    use std::time::Instant;

    fn norm(s: &str) -> String {
        s.replace("<i>", "").replace("</i>", "").split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// OCR_BENCH_SET="path|stream|lang;…"  cargo test --release bench_methods -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_methods() {
        let set = std::env::var("OCR_BENCH_SET").unwrap();
        let n_cues: usize = std::env::var("OCR_BENCH_N").ok().and_then(|s| s.parse().ok()).unwrap_or(40);
        let cancel = Cancel::new();
        let mut totals = [0usize; 4];
        let mut all = 0;
        for (k, entry) in set.split(';').filter(|e| !e.is_empty()).enumerate() {
            let p: Vec<&str> = entry.split('|').collect();
            let (video, index, lang) = (p[0], p[1].parse::<u32>().unwrap(), p[2]);
            let stream = SubtitleStream { index, order: 0, codec: "hdmv_pgs_subtitle".into(), language: lang.into(), title: String::new(), is_bitmap: true, is_default: false, is_forced: false };
            let work = std::env::temp_dir().join(format!("transcodr-method-bench-{k}"));
            let _ = std::fs::remove_dir_all(&work);
            std::fs::create_dir_all(&work).unwrap();
            let cues = match extract::extract(Path::new(video), &stream, &work, Some(n_cues), &cancel, &mut |_| {}) {
                Ok(c) if !c.is_empty() => c,
                other => {
                    println!("{video}#{index}: extraction failed: {:?}", other.err());
                    continue;
                }
            };
            // 1. reference: Claude on the image, 20-row sheets
            let mut reference = TextMap::new();
            let t = Instant::now();
            for (b, batch) in cues.chunks(20).enumerate() {
                let sheet = work.join(format!("s{b}.png"));
                sheet::build(batch, &sheet, &sheet::SheetInfo { language: lang, batch_idx: b + 1, batch_total: 2 }).unwrap();
                let raw = engines::run_claude_inline("", &sheet, &engines::build_prompt(batch, lang, &[]), Some(engines::CLAUDE_OCR_SYSTEM), &cancel).unwrap();
                reference.extend(engines::restrict(engines::extract_cues(&raw).unwrap_or_default(), batch));
            }
            let t_img = t.elapsed().as_secs_f64();
            // 2. raw tesseract, 3. with rules
            unsafe { std::env::set_var("TRANSCODR_TESS_NOFIX", "1") };
            let raw = engines::tesseract_batch(&cues, lang, &work, &cancel).unwrap();
            unsafe { std::env::remove_var("TRANSCODR_TESS_NOFIX") };
            let fixed = engines::tesseract_batch(&cues, lang, &work, &cancel).unwrap();
            // 4. raw tesseract text cleaned by Claude (text only)
            let t = Instant::now();
            let lines: Vec<(u32, String)> = cues.iter().map(|c| (c.id, raw.get(&c.id).cloned().unwrap_or_default())).collect();
            let ai = engines::claude_cleanup_text(&lines, lang, &cancel).unwrap_or_default();
            let t_ai = t.elapsed().as_secs_f64();

            let score = |m: &TextMap| cues.iter().filter(|c| reference.get(&c.id).map(|r| norm(r)) == m.get(&c.id).map(|t| norm(t))).count();
            let s = [cues.len(), score(&raw), score(&fixed), score(&ai)];
            let name = Path::new(video).file_name().unwrap().to_string_lossy().chars().take(48).collect::<String>();
            println!("{name} #{index} {lang}: {} lines | tesseract {} | +rules {} | +AI text cleanup {} ({t_ai:.0}s) | image OCR {t_img:.0}s", s[0], s[1], s[2], s[3]);
            for c in cues.iter().filter(|c| reference.get(&c.id).map(|r| norm(r)) != ai.get(&c.id).map(|t| norm(t))).take(4) {
                println!("     AI-cleanup #{}: {:?}  vs image: {:?}", c.id, ai.get(&c.id).map(|t| norm(t)).unwrap_or_default(), reference.get(&c.id).map(|t| norm(t)).unwrap_or_default());
            }
            for i in 0..4 {
                totals[i] += s[i];
            }
            all += 1;
        }
        println!("TOTAL over {all} tracks: {} lines | tesseract {:.0}% | +rules {:.0}% | +AI text cleanup {:.0}%",
            totals[0], 100.0 * totals[1] as f64 / totals[0] as f64, 100.0 * totals[2] as f64 / totals[0] as f64, 100.0 * totals[3] as f64 / totals[0] as f64);
    }
}
