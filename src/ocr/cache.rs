//! Per-batch OCR result cache under `$XDG_CACHE_HOME/transcodr/ocr/<key>/`, plus temp
//! work-dir helpers.

use super::ExtractedCue;
use crate::model::OcrOptions;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 64-bit FNV-1a. Stable across runs and Rust versions (unlike DefaultHasher).
pub struct Fnv(u64);

impl Fnv {
    pub fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    pub fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    /// Field separator so ("ab","c") and ("a","bc") hash differently.
    pub fn field(&mut self, bytes: &[u8]) {
        self.write(&(bytes.len() as u64).to_le_bytes());
        self.write(bytes);
    }
    pub fn finish(&self) -> u64 {
        self.0
    }
}

pub fn cache_root() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("transcodr").join("ocr")
}

/// Cache key: canonical path + size + mtime + stream index + language + engine + model.
pub fn cache_key(video: &Path, stream_index: u32, language: &str, opts: &OcrOptions) -> String {
    let canon = std::fs::canonicalize(video).unwrap_or_else(|_| video.to_path_buf());
    let (size, mtime) = std::fs::metadata(&canon)
        .map(|m| {
            let mt = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
            (m.len(), mt.as_nanos())
        })
        .unwrap_or((0, 0));
    let mut h = Fnv::new();
    h.field(canon.as_os_str().as_encoded_bytes());
    h.field(&size.to_le_bytes());
    h.field(&mtime.to_le_bytes());
    h.field(&stream_index.to_le_bytes());
    h.field(language.as_bytes());
    h.field(opts.engine.id().as_bytes());
    h.field(opts.model.trim().as_bytes());
    format!("{:016x}", h.finish())
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct CachedBatch {
    /// (id, start_ms) of every cue in the batch, to detect a changed extraction.
    pub cues: Vec<(u32, i64)>,
    pub texts: BTreeMap<u32, String>,
    #[serde(default)]
    pub fallback: bool,
}

pub struct BatchCache {
    dir: Option<PathBuf>,
}

impl BatchCache {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { dir }
    }

    pub fn for_track(key: &str) -> Self {
        Self::new(Some(cache_root().join(key)))
    }

    fn file(&self, batch: &[ExtractedCue]) -> Option<PathBuf> {
        let d = self.dir.as_ref()?;
        let (first, last) = (batch.first()?.id, batch.last()?.id);
        Some(d.join(format!("batch_{first:05}_{last:05}.json")))
    }

    /// Returns the cached texts if present and they belong to exactly these cues.
    pub fn load(&self, batch: &[ExtractedCue]) -> Option<CachedBatch> {
        let path = self.file(batch)?;
        let raw = std::fs::read(&path).ok()?;
        let cb: CachedBatch = serde_json::from_slice(&raw).ok()?;
        let want: Vec<(u32, i64)> = batch.iter().map(|c| (c.id, c.start_ms)).collect();
        (cb.cues == want && batch.iter().all(|c| cb.texts.contains_key(&c.id))).then_some(cb)
    }

    pub fn store(&self, batch: &[ExtractedCue], texts: &BTreeMap<u32, String>, fallback: bool) -> Result<()> {
        let Some(path) = self.file(batch) else { return Ok(()) };
        let cb = CachedBatch { cues: batch.iter().map(|c| (c.id, c.start_ms)).collect(), texts: texts.clone(), fallback };
        write_atomic(&path, &serde_json::to_vec_pretty(&cb)?)
    }
}

/// Write via a temp file in the same directory + rename, so readers never see a partial file.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().context("cache path has no parent")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().subsec_nanos();
    let tmp = dir.join(format!(".{}.{}.{nanos}.tmp", path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    std::fs::write(&tmp, data).with_context(|| format!("writing {}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("renaming to {}", path.display()));
    }
    Ok(())
}

pub const WORK_PREFIX: &str = "transcodr-ocr-";

/// Fresh, uniquely named temp work dir.
pub fn new_work_dir(kind: &str) -> Result<PathBuf> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    for n in 0..100u32 {
        let d = std::env::temp_dir().join(format!("{WORK_PREFIX}{kind}-{}-{nanos:x}-{n}", std::process::id()));
        match std::fs::create_dir(&d) {
            Ok(()) => return Ok(d),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", d.display())),
        }
    }
    anyhow::bail!("could not create a temp work dir")
}

/// Removes the directory when dropped (unless disarmed).
pub struct DirGuard(pub Option<PathBuf>);

impl DirGuard {
    pub fn keep(mut self) -> PathBuf {
        self.0.take().unwrap_or_default()
    }
}

impl Drop for DirGuard {
    fn drop(&mut self) {
        if let Some(d) = self.0.take() {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

fn older_than(p: &Path, age: Duration) -> bool {
    std::fs::symlink_metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|d| d > age)
}

/// Remove stale temp work dirs (> 1 day) and cache entries unused for 30 days.
pub fn cleanup_stale() {
    if let Ok(rd) = std::fs::read_dir(std::env::temp_dir()) {
        for e in rd.flatten() {
            let name = e.file_name();
            let is_ours = name.to_string_lossy().starts_with(WORK_PREFIX);
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_ours && is_dir && older_than(&e.path(), Duration::from_secs(86_400)) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(cache_root()) {
        for e in rd.flatten() {
            if older_than(&e.path(), Duration::from_secs(30 * 86_400)) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_known_vectors() {
        let h = |s: &str| {
            let mut f = Fnv::new();
            f.write(s.as_bytes());
            f.finish()
        };
        assert_eq!(h(""), 0xcbf29ce484222325);
        assert_eq!(h("a"), 0xaf63dc4c8601ec8c);
        assert_eq!(h("foobar"), 0x85944171f73967e8);
    }

    #[test]
    fn cache_roundtrip_and_mismatch() {
        let dir = new_work_dir("test-cache").unwrap();
        let _g = DirGuard(Some(dir.clone()));
        let cache = BatchCache::new(Some(dir.join("k")));
        let cue = |id, start| ExtractedCue { id, start_ms: start, end_ms: start + 1000, image: PathBuf::new() };
        let batch = vec![cue(1, 0), cue(2, 2000)];
        let texts: BTreeMap<u32, String> = [(1, "a".to_string()), (2, "b".to_string())].into();
        assert!(cache.load(&batch).is_none());
        cache.store(&batch, &texts, false).unwrap();
        assert_eq!(cache.load(&batch).unwrap().texts, texts);
        // Different timing -> stale entry is ignored.
        let other = vec![cue(1, 0), cue(2, 2500)];
        assert!(cache.load(&other).is_none());
        // No stray temp files.
        let n = std::fs::read_dir(dir.join("k")).unwrap().count();
        assert_eq!(n, 1);
    }
}
