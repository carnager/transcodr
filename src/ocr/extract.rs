//! Bitmap cue extraction: PGS (native parser), VobSub (native SPU decoder fed by one
//! ffprobe pass), anything else (transcode to dvdsub with ffmpeg, then the VobSub path;
//! last resort: per-packet ffmpeg overlay rendering).

use super::bitmap::{Rgba, normalize};
use super::vobsub::{self, IdxHeader};
use super::{DecodedCue, ExtractedCue, pgs};
use crate::model::SubtitleStream;
use crate::proc::{Cancel, run, which};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const EXTRACT_TIMEOUT: Duration = Duration::from_secs(3 * 3600);
const MAX_CUE_MS: i64 = 10_000;
const MIN_CUE_MS: i64 = 300;
const DEFAULT_CUE_MS: i64 = 3_500;

/// Collects decoded cues: normalises each bitmap onto a plate, saves it as PNG and keeps
/// only metadata in memory.
pub struct CueWriter<'a> {
    dir: PathBuf,
    max: Option<usize>,
    pub cues: Vec<ExtractedCue>,
    progress: &'a mut dyn FnMut(&str),
    cancel: &'a Cancel,
}

impl<'a> CueWriter<'a> {
    pub fn new(dir: &Path, max: Option<usize>, cancel: &'a Cancel, progress: &'a mut dyn FnMut(&str)) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Self { dir: dir.to_path_buf(), max, cues: Vec::new(), progress, cancel })
    }

    /// Returns Ok(false) once `max` cues have been collected.
    pub fn push(&mut self, c: DecodedCue) -> Result<bool> {
        self.cancel.check()?;
        if self.max.is_some_and(|m| self.cues.len() >= m) {
            return Ok(false);
        }
        let Some(plate) = normalize(&c.img) else { return Ok(true) };
        let id = self.cues.len() as u32 + 1;
        let image = self.dir.join(format!("cue_{id:05}.png"));
        plate.save_png(&image)?;
        self.cues.push(ExtractedCue { id, start_ms: c.start_ms, end_ms: c.end_ms.unwrap_or(-1), image });
        if id.is_multiple_of(50) {
            (self.progress)(&format!("Decoded {id} subtitle bitmaps…"));
        }
        Ok(self.max.is_none_or(|m| self.cues.len() < m))
    }

    pub fn finish(mut self) -> Vec<ExtractedCue> {
        self.cues.sort_by_key(|c| c.start_ms);
        for (i, c) in self.cues.iter_mut().enumerate() {
            c.id = i as u32 + 1;
        }
        fix_end_times(&mut self.cues);
        self.cues
    }
}

/// Fill unknown end times, clamp absurd durations and avoid overlapping the next cue.
pub fn fix_end_times(cues: &mut [ExtractedCue]) {
    for i in 0..cues.len() {
        let next = cues.get(i + 1).map(|n| n.start_ms);
        let c = &mut cues[i];
        if c.end_ms <= c.start_ms {
            c.end_ms = match next {
                Some(n) if n > c.start_ms => n.min(c.start_ms + 4_000),
                _ => c.start_ms + DEFAULT_CUE_MS,
            };
        }
        if let Some(n) = next
            && n > c.start_ms && c.end_ms > n {
                c.end_ms = n;
            }
        c.end_ms = c.end_ms.clamp(c.start_ms + MIN_CUE_MS, c.start_ms + MAX_CUE_MS);
    }
}

fn is_pgs(codec: &str) -> bool {
    matches!(codec, "hdmv_pgs_subtitle" | "pgssub" | "pgs")
}

fn is_vobsub(codec: &str) -> bool {
    matches!(codec, "dvd_subtitle" | "dvdsub" | "vobsub")
}

pub fn extract(
    video: &Path,
    stream: &SubtitleStream,
    work: &Path,
    max: Option<usize>,
    cancel: &Cancel,
    progress: &mut dyn FnMut(&str),
) -> Result<Vec<ExtractedCue>> {
    let cues_dir = work.join("cues");
    let lang = stream.language.to_uppercase();
    if is_pgs(&stream.codec) {
        progress(&format!("Extracting PGS subtitle stream #{} ({lang})…", stream.index));
        let sup = work.join("track.sup");
        extract_sup(video, stream.index, &sup, max, cancel)?;
        let raw = std::fs::read(&sup).context("reading extracted .sup")?;
        progress("Decoding PGS bitmaps…");
        let mut w = CueWriter::new(&cues_dir, max, cancel, progress)?;
        pgs::parse(&raw, &mut |c| w.push(c))?;
        let _ = std::fs::remove_file(&sup);
        return Ok(w.finish());
    }
    if is_vobsub(&stream.codec) {
        progress(&format!("Reading VobSub stream #{} ({lang})…", stream.index));
        return vobsub_from_file(video, stream.index, &cues_dir, max, cancel, progress);
    }

    // DVB and other bitmap formats: let ffmpeg re-encode to dvdsub, then decode natively.
    progress(&format!("Converting {} stream #{} ({lang}) for decoding…", stream.codec, stream.index));
    let tmp = work.join("converted.mkv");
    let converted = transcode_to_dvdsub(video, stream.index, &tmp, max, cancel);
    if let Err(e) = &converted
        && crate::proc::is_cancelled(e) {
            return Err(converted.unwrap_err());
        }
    if converted.is_ok() {
        let cues = vobsub_from_file(&tmp, 0, &cues_dir, max, cancel, progress);
        let _ = std::fs::remove_file(&tmp);
        match cues {
            Ok(mut c) if !c.is_empty() => {
                // The dvdsub encoder drops "clear screen" events, so take end times from
                // the source packet times (a light ffprobe pass, no payloads).
                if let Ok(events) = source_events(video, stream.index, max, cancel) {
                    apply_clear_events(&mut c, &events.into_iter().map(|e| e.0).collect::<Vec<_>>());
                }
                return Ok(c);
            }
            Err(e) if crate::proc::is_cancelled(&e) => return Err(e),
            _ => {}
        }
    }
    progress("Falling back to frame rendering…");
    let cues = overlay_fallback(video, stream, &cues_dir, max, cancel, progress)?;
    if cues.is_empty() {
        bail!(
            "could not decode any subtitle bitmaps from stream #{} ({}); the format may be unsupported",
            stream.index,
            stream.codec
        );
    }
    Ok(cues)
}

fn extract_sup(video: &Path, index: u32, sup: &Path, max: Option<usize>, cancel: &Cancel) -> Result<()> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i"]).arg(video);
    cmd.args(["-map", &format!("0:{index}"), "-c:s", "copy"]);
    if let Some(m) = max {
        // A cue is usually two display sets (show + clear); leave headroom.
        cmd.args(["-frames:s", &(m * 3 + 10).to_string()]);
    }
    cmd.args(["-f", "sup"]).arg(sup);
    let out = run(&mut cmd, cancel, Some(EXTRACT_TIMEOUT))?;
    let ok = |p: &Path| std::fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false);
    if out.ok() && ok(sup) {
        return Ok(());
    }
    let ff_err = out.tail(300);
    let ext = video.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if which("mkvextract") && matches!(ext.as_str(), "mkv" | "mks" | "mka" | "webm") {
        let mut cmd = Command::new("mkvextract");
        cmd.arg(video).arg("tracks").arg(format!("{index}:{}", sup.display()));
        let out = run(&mut cmd, cancel, Some(EXTRACT_TIMEOUT))?;
        if out.ok() && ok(sup) {
            return Ok(());
        }
    }
    bail!("could not extract PGS stream #{index}: {ff_err}")
}

fn transcode_to_dvdsub(video: &Path, index: u32, out: &Path, max: Option<usize>, cancel: &Cancel) -> Result<()> {
    let mut cmd = Command::new("ffmpeg");
    // Not using -fix_sub_duration: it drops the final cue. End times are repaired from
    // the source packet times instead (see apply_clear_events).
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i"]).arg(video);
    cmd.args(["-map", &format!("0:{index}"), "-c:s", "dvdsub"]);
    if let Some(m) = max {
        cmd.args(["-frames:s", &(m * 3 + 10).to_string()]);
    }
    cmd.args(["-f", "matroska"]).arg(out);
    let o = run(&mut cmd, cancel, Some(EXTRACT_TIMEOUT))?;
    if !o.ok() {
        bail!("ffmpeg could not convert stream #{index} to dvdsub: {}", o.tail(300));
    }
    Ok(())
}

fn ffprobe_json(args: &[&str], file: &Path, cancel: &Cancel) -> Result<Value> {
    let mut cmd = Command::new("ffprobe");
    cmd.args(["-v", "error", "-of", "json"]).args(args).arg(file);
    let o = run(&mut cmd, cancel, Some(EXTRACT_TIMEOUT))?;
    if !o.ok() {
        bail!("ffprobe failed: {}", o.tail(300));
    }
    serde_json::from_str(&o.stdout).context("parsing ffprobe JSON")
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Container start time in ms. ffmpeg outputs (and therefore the encode and its trim
/// window) count from here, so native timestamps are made relative to it.
fn start_offset_ms(info: &Value) -> i64 {
    num(&info["format"]["start_time"]).map_or(0, |s| (s * 1000.0).round() as i64)
}

fn packet_limit(max: Option<usize>) -> Option<String> {
    max.map(|m| format!("%+#{}", m * 3 + 10))
}

/// Packet times (relative to the container start, ms), durations (s) and sizes.
fn source_events(video: &Path, index: u32, max: Option<usize>, cancel: &Cancel) -> Result<Vec<(i64, f64, u64)>> {
    let sel = index.to_string();
    let limit = packet_limit(max);
    let mut args = vec!["-select_streams", &sel, "-show_entries", "packet=pts_time,duration_time,size:format=start_time"];
    if let Some(l) = &limit {
        args.extend(["-read_intervals", l]);
    }
    let pk = ffprobe_json(&args, video, cancel)?;
    let off = start_offset_ms(&pk);
    Ok(pk["packets"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let t = num(&p["pts_time"])?;
                    let d = num(&p["duration_time"]).filter(|d| *d < 86_400.0).unwrap_or(0.0);
                    Some(((t * 1000.0).round() as i64 - off, d, num(&p["size"]).unwrap_or(0.0) as u64))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// End each cue at the first source event after its start if that comes earlier.
pub fn apply_clear_events(cues: &mut [ExtractedCue], events: &[i64]) {
    for c in cues.iter_mut() {
        if let Some(&e) = events.iter().find(|&&e| e > c.start_ms + 50)
            && e < c.end_ms {
                c.end_ms = e.max(c.start_ms + MIN_CUE_MS);
            }
    }
}

/// One ffprobe pass for stream extradata (palette) + all packets with payload, then
/// native SPU decoding.
pub fn vobsub_from_file(
    file: &Path,
    index: u32,
    cues_dir: &Path,
    max: Option<usize>,
    cancel: &Cancel,
    progress: &mut dyn FnMut(&str),
) -> Result<Vec<ExtractedCue>> {
    let sel = index.to_string();
    let info = ffprobe_json(&["-select_streams", &sel, "-show_streams", "-show_format", "-show_data"], file, cancel)?;
    let st = info["streams"].get(0).context("subtitle stream not found")?;
    let header = st["extradata"]
        .as_str()
        .map(|d| vobsub::parse_idx_header(&String::from_utf8_lossy(&vobsub::parse_hex_dump(d))))
        .unwrap_or_default();
    let off = start_offset_ms(&info);

    let mut args = vec!["-select_streams", &sel, "-show_entries", "packet=pts_time,data", "-show_data"];
    let limit = packet_limit(max);
    if let Some(l) = &limit {
        args.extend(["-read_intervals", l]);
    }
    progress("Reading subtitle packets…");
    let pk = ffprobe_json(&args, file, cancel)?;
    let packets: Vec<(i64, Vec<u8>)> = pk["packets"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let t = num(&p["pts_time"])?;
                    let d = vobsub::parse_hex_dump(p["data"].as_str()?);
                    Some(((t * 1000.0).round() as i64 - off, d))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut w = CueWriter::new(cues_dir, max, cancel, progress)?;
    decode_vobsub_packets(&packets, &header, &mut |c| w.push(c))?;
    Ok(w.finish())
}

/// Reassemble fragmented SPUs, decode, and emit cues. Empty/clear packets close the
/// previous cue if it had no explicit stop time.
pub fn decode_vobsub_packets(packets: &[(i64, Vec<u8>)], header: &IdxHeader, sink: &mut dyn FnMut(DecodedCue) -> Result<bool>) -> Result<()> {
    let mut pending: Option<DecodedCue> = None;
    let mut i = 0;
    while i < packets.len() {
        let (pts, first) = &packets[i];
        i += 1;
        let mut buf = first.clone();
        if let Some(want) = vobsub::spu_len(&buf) {
            while buf.len() < want && i < packets.len() {
                buf.extend_from_slice(&packets[i].1);
                i += 1;
            }
        }
        let Some(spu) = vobsub::decode_spu(&buf, header.palette.as_ref()) else { continue };
        let start = pts + spu.start_ms.unwrap_or(0);
        if let Some(mut p) = pending.take() {
            if p.end_ms.is_none_or(|e| e > start) {
                p.end_ms = Some(start.max(p.start_ms));
            }
            if !sink(p)? {
                return Ok(());
            }
        }
        if let Some(img) = spu.img {
            let end = spu.stop_ms.map(|s| pts + s).filter(|&e| e > start);
            pending = Some(DecodedCue { start_ms: start, end_ms: end, img });
        }
    }
    if let Some(p) = pending {
        sink(p)?;
    }
    Ok(())
}

/// Last resort: render each non-trivial packet with ffmpeg's sub2video and crop it.
fn overlay_fallback(
    video: &Path,
    stream: &SubtitleStream,
    cues_dir: &Path,
    max: Option<usize>,
    cancel: &Cancel,
    progress: &mut dyn FnMut(&str),
) -> Result<Vec<ExtractedCue>> {
    // (relative ms, duration s, size); -ss below is relative to the container start too.
    let packets = source_events(video, stream.index, None, cancel)?;
    // Tiny packets are "clear screen" events, not pictures.
    let shown: Vec<usize> = (0..packets.len()).filter(|&i| packets[i].2 >= 64).collect();
    let total = max.map_or(shown.len(), |m| shown.len().min(m));
    let tmp = cues_dir.join("frame.png");
    let mut w = CueWriter::new(cues_dir, max, cancel, progress)?;
    let mut n = 0;
    for &i in &shown {
        cancel.check()?;
        let (t_ms, dur, _) = packets[i];
        let t = t_ms as f64 / 1000.0;
        let next = packets.get(i + 1).map(|p| p.0 as f64 / 1000.0);
        let end = if dur > 0.1 { t + dur } else { next.map_or(t + 3.0, |n| n.min(t + 6.0)) };
        let sample = t + ((end - t) * 0.25).min(0.15);
        let pre = (sample - 2.0).max(0.0);
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-ss", &format!("{pre:.3}"), "-i"]).arg(video);
        cmd.args(["-ss", &format!("{:.3}", sample - pre), "-filter_complex", &format!("[0:{}]format=rgba[s]", stream.index)]);
        cmd.args(["-map", "[s]", "-frames:v", "1", "-update", "1"]).arg(&tmp);
        let _ = std::fs::remove_file(&tmp);
        let o = run(&mut cmd, cancel, Some(Duration::from_secs(60)))?;
        n += 1;
        if n % 20 == 0 {
            (w.progress)(&format!("Rendered {n}/{total} bitmap cues…"));
        }
        if !o.ok() {
            continue;
        }
        let Ok(img) = Rgba::load_png(&tmp) else { continue };
        if !w.push(DecodedCue { start_ms: t_ms, end_ms: Some((end * 1000.0).round() as i64), img })? {
            break;
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Ok(w.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::vobsub::tests::{build_spu, glyphs};

    #[test]
    fn end_time_fixing() {
        let c = |id, s, e| ExtractedCue { id, start_ms: s, end_ms: e, image: PathBuf::new() };
        let mut v = vec![c(1, 0, -1), c(2, 2000, 60_000), c(3, 70_000, 69_000), c(4, 80_000, 80_100)];
        fix_end_times(&mut v);
        let ends: Vec<_> = v.iter().map(|c| c.end_ms).collect();
        assert_eq!(ends, vec![2000, 12_000, 74_000, 80_300]);
    }

    #[test]
    fn vobsub_packet_stream() {
        let (w, h) = (80, 20);
        let img = glyphs(w, h);
        let a = build_spu(&img, w, h, 10, 10, 0, Some(176)); // 0..2002 ms
        let b = build_spu(&img, w, h, 10, 10, 0, None); // no stop: closed by next packet
        let mut clear = vec![0, 0, 0, 4, 0, 0, 0, 4, 0x02, 0xFF];
        clear[1] = clear.len() as u8;
        // Split packet `a` in two fragments to exercise reassembly.
        let packets = vec![
            (1000, a[..10].to_vec()),
            (1000, a[10..].to_vec()),
            (5000, b.clone()),
            (7500, clear),
            (9000, b),
        ];
        let mut got = Vec::new();
        decode_vobsub_packets(&packets, &IdxHeader::default(), &mut |c| {
            got.push((c.start_ms, c.end_ms, c.img.w));
            Ok(true)
        })
        .unwrap();
        assert_eq!(got, vec![(1000, Some(3002), 80), (5000, Some(7500), 80), (9000, None, 80)]);
    }
}
