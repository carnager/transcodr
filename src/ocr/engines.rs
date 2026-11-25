//! OCR backends: Codex / Claude / Gemini CLIs (vision on a contact sheet) and Tesseract
//! (per cue), plus prompt building and robust JSON extraction from chatty CLI output.

use super::ExtractedCue;
use super::bitmap::{Rgba, tesseract_input};
use crate::model::{OcrEngine, lang_name};
use crate::proc::{Cancel, run, which};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

/// Set once the inline-image Claude call has failed while the Read-tool path worked.
static CLAUDE_INLINE_BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub const LLM_TIMEOUT: Duration = Duration::from_secs(180);
const TESS_TIMEOUT: Duration = Duration::from_secs(30);

pub const OCR_JSON_SCHEMA: &str = r#"{"type":"object","properties":{"cues":{"type":"array","items":{"type":"object","properties":{"id":{"type":"integer"},"text":{"type":"string"}},"required":["id","text"],"additionalProperties":false}}},"required":["cues"],"additionalProperties":false}"#;

pub type TextMap = BTreeMap<u32, String>;

pub fn build_prompt(batch: &[ExtractedCue], language: &str, context: &[String]) -> String {
    let ids: Vec<String> = batch.iter().map(|c| c.id.to_string()).collect();
    let mut ctx = String::new();
    if !context.is_empty() {
        ctx.push_str(
            "\nPreceding dialogue lines (context only - do NOT include these in the output; \
             use them for names, tone and sentence continuation):\n",
        );
        for l in context {
            ctx.push_str(&format!("  - {l}\n"));
        }
    }
    format!(
        "Transcribe every subtitle row in the contact-sheet image.\n\
         Language: {name} ({language}).\n\
         Each row is labeled on the left with a bracketed integer ID. The IDs on this sheet are exactly: {idlist} \
         ({n} rows).\n{ctx}\n\
         Rules:\n\
         1. Return an entry for EVERY ID listed above, in order. If a row is unreadable, still return its ID with your best guess.\n\
         2. Preserve line breaks inside a single subtitle using \\n.\n\
         3. Keep exact spelling, umlauts/diacritics, punctuation, leading dashes for two speakers, and <i>...</i> if clearly italic.\n\
         4. Fix obvious bitmap/anti-aliasing artifacts using dialogue context, without inventing words.\n\
         5. Output ONLY this JSON object, no commentary and no code fences:\n\
         {{\"cues\": [{{\"id\": {first}, \"text\": \"...\"}}, ...]}}",
        name = lang_name(language),
        idlist = ids.join(", "),
        n = batch.len(),
        first = batch.first().map(|c| c.id).unwrap_or(1),
    )
}

/// Normalise a transcription: literal "\n" escapes -> newlines, trim lines, drop blank lines.
pub fn clean_text(s: &str) -> String {
    s.replace("\\n", "\n")
        .replace("\r\n", "\n")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn as_id(v: &Value) -> Option<u32> {
    match v {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.trim().trim_matches(['[', ']', '#']).trim().parse().ok(),
        _ => None,
    }
}

fn as_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Null => Some(String::new()),
        Value::Array(a) => Some(a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("\n")),
        _ => None,
    }
}

/// Interpret one JSON value as an id -> text mapping, if it has a recognisable shape.
fn cues_from_value(v: &Value, depth: u32) -> Option<TextMap> {
    if depth > 4 {
        return None;
    }
    let from_items = |arr: &Vec<Value>| -> Option<TextMap> {
        let mut m = TextMap::new();
        for it in arr {
            let o = it.as_object()?;
            let id = o.get("id").or_else(|| o.get("ID")).and_then(as_id)?;
            let t = o.get("text").or_else(|| o.get("Text")).and_then(as_text).unwrap_or_default();
            m.insert(id, clean_text(&t));
        }
        (!m.is_empty()).then_some(m)
    };
    match v {
        Value::Object(o) => {
            for key in ["cues", "subtitles", "items", "rows"] {
                if let Some(Value::Array(a)) = o.get(key) {
                    return from_items(a);
                }
            }
            // Wrappers: {"result": "<json string>"} (claude --output-format json) and friends.
            for key in ["result", "response", "output", "structured_output", "content"] {
                match o.get(key) {
                    Some(Value::String(s)) => {
                        if let Some(m) = extract_cues(s) {
                            return Some(m);
                        }
                    }
                    Some(inner @ (Value::Object(_) | Value::Array(_))) => {
                        if let Some(m) = cues_from_value(inner, depth + 1) {
                            return Some(m);
                        }
                    }
                    _ => {}
                }
            }
            // {"1": "text", "2": "text"}
            if !o.is_empty() && o.iter().all(|(k, v)| k.trim().parse::<u32>().is_ok() && v.is_string()) {
                return Some(o.iter().map(|(k, v)| (k.trim().parse().unwrap(), clean_text(v.as_str().unwrap()))).collect());
            }
            None
        }
        Value::Array(a) => from_items(a),
        _ => None,
    }
}

/// Find the id -> text mapping in arbitrary CLI output: plain JSON, fenced code blocks,
/// JSON preceded/followed by prose, or wrapped in a result envelope. When several JSON
/// values qualify, the one covering the most IDs wins (later wins ties, since models
/// tend to put the final answer last).
pub fn extract_cues(raw: &str) -> Option<TextMap> {
    let raw = raw.trim().trim_start_matches('\u{feff}');
    if let Ok(v) = serde_json::from_str::<Value>(raw)
        && let Some(m) = cues_from_value(&v, 0) {
            return Some(m);
        }
    let mut best: Option<TextMap> = None;
    let mut i = 0;
    while i < raw.len() {
        let Some(off) = raw[i..].find(['{', '[']) else { break };
        let start = i + off;
        let mut it = serde_json::Deserializer::from_str(&raw[start..]).into_iter::<Value>();
        match it.next() {
            Some(Ok(v)) => {
                let consumed = it.byte_offset();
                if let Some(m) = cues_from_value(&v, 0)
                    && best.as_ref().is_none_or(|b| m.len() >= b.len()) {
                        best = Some(m);
                    }
                i = start + consumed.max(1);
            }
            _ => i = start + 1,
        }
    }
    best
}

fn engine_err(name: &str, out: &crate::proc::Output) -> anyhow::Error {
    anyhow::anyhow!("{name} exited with {}: {}", out.status, out.tail(400))
}

/// Run one vision CLI on a contact sheet and return the raw text it produced.
pub fn run_llm(engine: OcrEngine, model: &str, sheet: &Path, prompt: &str, cancel: &Cancel) -> Result<String> {
    let dir = sheet.parent().context("sheet has no parent directory")?;
    let file = sheet.file_name().context("sheet has no file name")?.to_string_lossy().into_owned();
    let model = model.trim();
    match engine {
        OcrEngine::Codex => {
            let schema = dir.join("ocr-schema.json");
            std::fs::write(&schema, OCR_JSON_SCHEMA)?;
            let out = dir.join(format!("{file}.codex-out.txt"));
            let _ = std::fs::remove_file(&out);
            let mut cmd = Command::new("codex");
            cmd.current_dir(dir).arg("exec");
            // --image takes multiple values: use `=` so it can't swallow the prompt.
            cmd.arg(format!("--image={}", sheet.display()));
            cmd.args(["--skip-git-repo-check", "--ephemeral", "--sandbox", "read-only", "--color", "never"]);
            cmd.arg("--cd").arg(dir);
            cmd.arg("--output-schema").arg(&schema);
            cmd.arg("--output-last-message").arg(&out);
            if !model.is_empty() {
                cmd.args(["--model", model]);
            }
            cmd.arg("--").arg(prompt);
            let o = run(&mut cmd, cancel, Some(LLM_TIMEOUT))?;
            if !o.ok() {
                return Err(engine_err("codex", &o));
            }
            // Prefer the last-message file; fall back to stdout.
            Ok(std::fs::read_to_string(&out).ok().filter(|s| !s.trim().is_empty()).unwrap_or(o.stdout))
        }
        OcrEngine::Claude => {
            // Fast path: image inline, no tools, minimal system prompt (one model turn).
            // Benchmarked at ~6s per 20-row sheet vs ~9s for the Read-tool path.
            if !CLAUDE_INLINE_BROKEN.load(std::sync::atomic::Ordering::Relaxed) {
                match run_claude_inline(model, sheet, prompt, Some(CLAUDE_OCR_SYSTEM), cancel) {
                    Ok(s) => return Ok(s),
                    Err(e) if crate::proc::is_cancelled(&e) => return Err(e),
                    Err(e) => eprintln!("transcodr: inline Claude call failed ({e:#}); trying the Read-tool path"),
                }
            }
            let full = format!("Use the Read tool to view the image file `{file}` in the current directory.\n\n{prompt}");
            let mut cmd = Command::new("claude");
            cmd.current_dir(dir);
            cmd.args(["-p", "--output-format", "text", "--no-session-persistence"]);
            // Variadic options: `=` form so they can't swallow the prompt.
            cmd.args(["--tools=Read", "--allowedTools=Read"]);
            if !model.is_empty() {
                cmd.args(["--model", model]);
            }
            cmd.arg("--").arg(full);
            let o = run(&mut cmd, cancel, Some(LLM_TIMEOUT))?;
            if !o.ok() {
                return Err(engine_err("claude", &o));
            }
            // The slow path works but the fast one didn't: stop trying the fast one.
            CLAUDE_INLINE_BROKEN.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(o.stdout)
        }
        OcrEngine::Gemini => {
            // Newer gemini-cli expands @file in -p prompts; older ones (0.1.x) don't, so also
            // tell the model to load it with its read_file tool (which handles PNG images).
            let full = format!(
                "@{file}\nThe image to transcribe is `{file}` (absolute path: {}). If it is not already \
                 attached, load it with the read_file tool first.\n\n{prompt}",
                sheet.display()
            );
            let mut cmd = Command::new("gemini");
            cmd.current_dir(dir);
            if !model.is_empty() {
                cmd.args(["-m", model]);
            }
            cmd.arg("-p").arg(full);
            let o = run(&mut cmd, cancel, Some(LLM_TIMEOUT))?;
            if !o.ok() {
                return Err(engine_err("gemini", &o));
            }
            Ok(o.stdout)
        }
        OcrEngine::Tesseract => bail!("tesseract is not a vision CLI"),
    }
}

/// One LLM call: sheet -> validated mapping restricted to the requested IDs.
pub fn ocr_sheet(engine: OcrEngine, model: &str, sheet: &Path, batch: &[ExtractedCue], language: &str, context: &[String], cancel: &Cancel) -> Result<TextMap> {
    let prompt = build_prompt(batch, language, context);
    let raw = run_llm(engine, model, sheet, &prompt, cancel)?;
    let map = extract_cues(&raw).with_context(|| {
        let snippet: String = raw.trim().chars().take(300).collect();
        format!("{} returned no usable JSON: {snippet}", engine.id())
    })?;
    Ok(restrict(map, batch))
}

/// Keep only IDs that were asked for.
pub fn restrict(mut map: TextMap, batch: &[ExtractedCue]) -> TextMap {
    map.retain(|id, _| batch.iter().any(|c| c.id == *id));
    map
}

// ---------------------------------------------------------------------------
// Tesseract
// ---------------------------------------------------------------------------

pub fn tesseract_available() -> bool {
    which("tesseract")
}

fn installed_langs() -> &'static Vec<String> {
    static LANGS: OnceLock<Vec<String>> = OnceLock::new();
    LANGS.get_or_init(|| {
        Command::new("tesseract")
            .arg("--list-langs")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).lines().skip(1).map(|l| l.trim().to_string()).collect())
            .unwrap_or_default()
    })
}

/// App language code -> tesseract traineddata name (falls back to eng if not installed).
pub fn tesseract_lang(lang: &str) -> String {
    let t = match lang {
        "cze" => "ces",
        "gre" => "ell",
        "rum" => "ron",
        "zho" => "chi_sim",
        "dut" => "nld",
        "fre" => "fra",
        "ger" => "deu",
        other => other,
    };
    let langs = installed_langs();
    if langs.is_empty() || langs.iter().any(|l| l == t) { t.to_string() } else { "eng".to_string() }
}

fn tesseract_one(cue: &ExtractedCue, lang: &str, scratch: &Path, cancel: &Cancel) -> Result<String> {
    let plate = Rgba::load_png(&cue.image)?;
    let input = scratch.join(format!("tess_{:05}.png", cue.id));
    tesseract_input(&plate).save_png(&input)?;
    let mut langs = vec![lang.to_string()];
    if lang != "eng" {
        langs.push("eng".into());
    }
    let mut last = None;
    for l in langs {
        let mut cmd = Command::new("tesseract");
        cmd.arg(&input).arg("stdout").args(["-l", &l, "--psm", "6"]).env("OMP_THREAD_LIMIT", "1");
        let o = run(&mut cmd, cancel, Some(TESS_TIMEOUT))?;
        if o.ok() {
            let _ = std::fs::remove_file(&input);
            return Ok(fix_tesseract(&clean_text(&o.stdout), &l));
        }
        last = Some(engine_err("tesseract", &o));
    }
    let _ = std::fs::remove_file(&input);
    Err(last.unwrap())
}

/// OCR each cue individually with tesseract (a few in parallel). Cues that fail are
/// simply absent from the result.
pub fn tesseract_batch(batch: &[ExtractedCue], language: &str, scratch: &Path, cancel: &Cancel) -> Result<TextMap> {
    let lang = tesseract_lang(language);
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 6);
    let chunk = batch.len().div_ceil(threads).max(1);
    let results: Vec<Result<Vec<(u32, String)>>> = std::thread::scope(|s| {
        let handles: Vec<_> = batch
            .chunks(chunk)
            .map(|part| {
                let lang = &lang;
                s.spawn(move || -> Result<Vec<(u32, String)>> {
                    let mut v = Vec::new();
                    for cue in part {
                        cancel.check()?;
                        match tesseract_one(cue, lang, scratch, cancel) {
                            Ok(t) => v.push((cue.id, t)),
                            Err(e) if crate::proc::is_cancelled(&e) => return Err(e),
                            Err(_) => {}
                        }
                    }
                    Ok(v)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(anyhow::anyhow!("tesseract worker panicked")))).collect()
    });
    let mut map = TextMap::new();
    for r in results {
        map.extend(r?);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn cues(ids: &[u32]) -> Vec<ExtractedCue> {
        ids.iter().map(|&id| ExtractedCue { id, start_ms: 0, end_ms: 1, image: PathBuf::new() }).collect()
    }

    #[test]
    fn plain_json() {
        let m = extract_cues(r#"{"cues":[{"id":1,"text":"Hallo"},{"id":2,"text":"Zeile 1\nZeile 2"}]}"#).unwrap();
        assert_eq!(m[&1], "Hallo");
        assert_eq!(m[&2], "Zeile 1\nZeile 2");
    }

    #[test]
    fn fenced_with_prose() {
        let raw = "I'll read the image first.\n\nHere is the transcription:\n```json\n{\n  \"cues\": [\n    {\"id\": 7, \"text\": \"Grüße aus {München}!\"},\n    {\"id\": 8, \"text\": \"- Ja.\\\\n- Nein.\"}\n  ]\n}\n```\nLet me know if you need anything else.";
        let m = extract_cues(raw).unwrap();
        assert_eq!(m[&7], "Grüße aus {München}!");
        assert_eq!(m[&8], "- Ja.\n- Nein.", "literal \\n should become a newline");
    }

    #[test]
    fn picks_best_candidate_and_string_ids() {
        // A schema echo / partial object first, then the real answer.
        let raw = r#"Schema: {"type":"object"} partial {"cues":[{"id":1,"text":"a"}]} final: {"cues":[{"id":"001","text":"a"},{"id":"[2]","text":"b"}]}"#;
        let m = extract_cues(raw).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[&2], "b");
    }

    #[test]
    fn wrappers_and_maps() {
        let wrapped = r#"{"type":"result","result":"```json\n{\"cues\":[{\"id\":3,\"text\":\"x\"}]}\n```"}"#;
        assert_eq!(extract_cues(wrapped).unwrap()[&3], "x");
        assert_eq!(extract_cues(r#"{"4": "four", "5": "five"}"#).unwrap()[&5], "five");
        assert_eq!(extract_cues(r#"[{"id":9,"text":null}]"#).unwrap()[&9], "");
    }

    #[test]
    fn garbage_returns_none() {
        assert!(extract_cues("").is_none());
        assert!(extract_cues("Sorry, I cannot view images.").is_none());
        assert!(extract_cues("{ broken json").is_none());
        assert!(extract_cues(r#"{"cues": "nope"}"#).is_none());
        assert!(extract_cues(r#"{"cues":[{"text":"no id"}]}"#).is_none());
    }

    #[test]
    fn restrict_drops_unrequested() {
        let m: TextMap = [(1, "a".into()), (99, "z".into())].into();
        let r = restrict(m, &cues(&[1, 2]));
        assert_eq!(r.keys().copied().collect::<Vec<_>>(), vec![1]);
    }

    #[test]
    fn prompt_mentions_ids_and_context() {
        let p = build_prompt(&cues(&[5, 6, 7]), "deu", &["Vorher.".into()]);
        assert!(p.contains("5, 6, 7"));
        assert!(p.contains("German (deu)"));
        assert!(p.contains("  - Vorher."));
        assert!(p.contains("{\"cues\": [{\"id\": 5"));
    }

    #[test]
    fn schema_is_valid_json() {
        let v: Value = serde_json::from_str(OCR_JSON_SCHEMA).unwrap();
        assert_eq!(v["required"][0], "cues");
    }
}

/// Short system prompt for direct Claude calls (replaces Claude Code's large default one).
pub const CLAUDE_OCR_SYSTEM: &str = "You are a subtitle OCR engine. You read numbered subtitle rows from an image and \
reply with JSON only, exactly as instructed. Never add commentary.";

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for ch in data.chunks(3) {
        let b = [ch[0], *ch.get(1).unwrap_or(&0), *ch.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= ch.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// Claude with the image passed inline (stream-json input): one model turn, no tools.
/// `system`: replace the default system prompt (None keeps Claude Code's own).
pub fn run_claude_inline(model: &str, sheet: &Path, prompt: &str, system: Option<&str>, cancel: &Cancel) -> Result<String> {
    let png = std::fs::read(sheet).with_context(|| format!("reading {}", sheet.display()))?;
    let msg = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": base64(&png)}},
                {"type": "text", "text": prompt}
            ]
        }
    });
    let mut cmd = Command::new("claude");
    cmd.current_dir(sheet.parent().unwrap_or(Path::new("/")));
    cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--no-session-persistence", "--tools="]);
    if let Some(sys) = system {
        cmd.arg("--system-prompt").arg(sys);
    }
    if !model.trim().is_empty() {
        cmd.args(["--model", model.trim()]);
    }
    let o = crate::proc::run_input(&mut cmd, Some(format!("{msg}\n").into_bytes()), cancel, Some(LLM_TIMEOUT))?;
    // The final {"type":"result", ...} line carries the answer (or the error).
    let result = o.stdout.lines().rev().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["type"] == "result");
    match result {
        Some(r) if r["is_error"] != true => Ok(r["result"].as_str().unwrap_or_default().to_string()),
        Some(r) => bail!("claude: {}", r["result"].as_str().or(r["subtype"].as_str()).unwrap_or("error")),
        None if !o.ok() => Err(engine_err("claude", &o)),
        None => bail!("claude produced no result: {}", o.tail(300)),
    }
}

#[cfg(test)]
mod base64_tests {
    #[test]
    fn encodes() {
        assert_eq!(super::base64(b""), "");
        assert_eq!(super::base64(b"f"), "Zg==");
        assert_eq!(super::base64(b"fo"), "Zm8=");
        assert_eq!(super::base64(b"foo"), "Zm9v");
        assert_eq!(super::base64(b"foobar"), "Zm9vYmFy");
    }
}

/// Undo Tesseract's typical mistakes on subtitle fonts. Only fixes that are safe without
/// understanding the sentence; anything subtler is left alone.
pub fn fix_tesseract(s: &str, lang: &str) -> String {
    if std::env::var_os("TRANSCODR_TESS_NOFIX").is_some() {
        return s.to_string();
    }
    // Measured on 8 tracks: these rules help English releases but did nothing or harm for
    // German ones (fonts differ, and German capitalises nouns), so they are English-only.
    if lang != "eng" {
        return s.to_string();
    }
    // Curly quotes → straight (subtitle sources use straight ones almost always).
    let s = s.replace(['”', '“', '„'], "\"").replace(['’', '‘'], "'");
    s.lines()
        .map(|line| {
            let words: Vec<&str> = line.split(' ').collect();
            let mut out: Vec<String> = Vec::with_capacity(words.len());
            for (i, w) in words.iter().enumerate() {
                let mut w = w.to_string();
                // The subtitle "I" is a plain bar: `|`, `[`, `]`, `l` standing alone.
                let core = w.trim_matches(|c: char| ",.!?…\"-".contains(c));
                if matches!(core, "|" | "[" | "]" | "l" | "1") {
                    w = w.replacen(core, "I", 1);
                } else if let Some(rest) = core.strip_prefix(['|', '[']) {
                    // |'m, |'ll, |t, |s …
                    if rest.starts_with(|c: char| c == '\'' || c.is_alphabetic()) {
                        w = w.replacen(&core[..1], "I", 1);
                    }
                }
                w = w.replace('|', "I");
                // A zero between letters is an "o" (S0, n0t, d0n't).
                let chars: Vec<char> = w.chars().collect();
                if chars.iter().any(|c| c.is_alphabetic()) {
                    w = chars
                        .iter()
                        .enumerate()
                        .map(|(k, &c)| {
                            let letter_near = |j: Option<usize>| j.and_then(|j| chars.get(j)).is_some_and(|c| c.is_alphabetic());
                            if c == '0' && (letter_near(k.checked_sub(1)) || letter_near(Some(k + 1))) { 'o' } else { c }
                        })
                        .collect();
                }
                // Mid-sentence capitals Tesseract confuses (i/I, k/K): lowercase common words.
                let prev = if i > 0 { out.last().map(|p| p.as_str()) } else { None };
                let mid_sentence = prev.is_some_and(|p| !p.is_empty() && !p.ends_with(['.', '!', '?', ':', '"', '…']) && p != "-");
                if mid_sentence {
                    let bare = w.trim_end_matches(|c: char| !c.is_alphanumeric());
                    const COMMON: &[&str] = &["In", "Is", "It", "If", "Its", "Into", "Kill", "Killed", "Killer", "Killing", "Kills", "Know", "Knew", "Known", "Kind", "Keep", "Kid", "Kids"];
                    if COMMON.contains(&bare) {
                        let mut c = w.chars();
                        let first = c.next().unwrap().to_ascii_lowercase();
                        w = std::iter::once(first).chain(c).collect();
                    }
                }
                out.push(w);
            }
            out.join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod fix_tesseract_tests {
    fn f(s: &str) -> String {
        super::fix_tesseract(s, "eng")
    }

    #[test]
    fn fixes_typical_subtitle_mistakes() {
        assert_eq!(f("| suppose | believe"), "I suppose I believe");
        assert_eq!(f("Ladies and gentlemen, [ give you"), "Ladies and gentlemen, I give you");
        assert_eq!(f("- S0 it's begun?"), "- So it's begun?");
        assert_eq!(f("but In my game, you can be the serial Killer."), "but in my game, you can be the serial killer.");
        assert_eq!(f("|'m fine. |t's okay."), "I'm fine. It's okay.");
        assert_eq!(f("\"I watch Internet pornography.”"), "\"I watch Internet pornography.\"");
        // Left alone: sentence starts, names, real numbers.
        assert_eq!(f("In the end. Is it? Kill him."), "In the end. Is it? Kill him.");
        assert_eq!(f("Room 101 at 10:30"), "Room 101 at 10:30");
        assert_eq!(f("Isaac Sirko"), "Isaac Sirko");
    }
}

/// Text-only cleanup of OCR output by Claude (no image). Returns id → corrected text.
/// Used by the method benchmark; kept for a possible "Tesseract + AI cleanup" engine.
#[cfg_attr(not(test), allow(dead_code))]
pub fn claude_cleanup_text(lines: &[(u32, String)], language: &str, cancel: &Cancel) -> Result<TextMap> {
    let listing: Vec<serde_json::Value> = lines.iter().map(|(id, t)| serde_json::json!({"id": id, "text": t})).collect();
    let prompt = format!(
        "These subtitle lines ({name}) were read by Tesseract OCR and contain OCR mistakes \
         (e.g. `|` or `l` for `I`, `0` for `o`, wrong capitalisation, broken umlauts, stray symbols).\n\
         Fix ONLY OCR mistakes. Do not rephrase, translate or modernise anything, keep line breaks (\\n), \
         punctuation and leading dashes. If a line is fine, return it unchanged.\n\
         Output ONLY JSON: {{\"cues\": [{{\"id\": <id>, \"text\": \"...\"}}, ...]}} with every id.\n\n{}",
        serde_json::to_string(&listing)?,
        name = lang_name(language)
    );
    let mut cmd = Command::new("claude");
    cmd.args(["-p", "--output-format", "text", "--no-session-persistence", "--tools="]);
    cmd.arg("--system-prompt").arg("You correct OCR errors in subtitle text and reply with JSON only.");
    cmd.arg("--").arg(prompt);
    let o = run(&mut cmd, cancel, Some(LLM_TIMEOUT))?;
    if !o.ok() {
        return Err(engine_err("claude", &o));
    }
    extract_cues(&o.stdout).context("no JSON in claude's answer")
}
