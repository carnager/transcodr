from __future__ import annotations

import json
import os
import re
import shutil
import struct
import subprocess
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Optional

from PIL import Image, ImageDraw, ImageFont, ImageOps

from .models import OcrCue, OcrPreviewResult, SubtitleStreamInfo, format_srt_time, lang_display, normalize_lang


@dataclass
class ExtractedCue:
    id: int
    start_ms: int
    end_ms: int
    image_path: str
    width: int
    height: int


# ---------------------------------------------------------------------------
# PGS (.sup / hdmv_pgs_subtitle) Binary Parser (Pure Python + Pillow)
# ---------------------------------------------------------------------------

def _ycbcr_to_rgba(y: int, cr: int, cb: int, alpha: int) -> tuple[int, int, int, int]:
    # BT.709 / HDMV YCbCr to RGB
    r = int(round(y + 1.402 * (cr - 128)))
    g = int(round(y - 0.344136 * (cb - 128) - 0.714136 * (cr - 128)))
    b = int(round(y + 1.772 * (cb - 128)))
    return (
        max(0, min(255, r)),
        max(0, min(255, g)),
        max(0, min(255, b)),
        max(0, min(255, alpha)),
    )


def _decode_pgs_rle(data: bytes, width: int, height: int) -> bytes:
    """Decode PGS RLE bitmap into 1-byte-per-pixel palette indices."""
    out = bytearray(width * height)
    x = 0
    y = 0
    i = 0
    n = len(data)

    while i < n and y < height:
        b = data[i]
        i += 1
        if b != 0:
            if x < width:
                out[y * width + x] = b
                x += 1
        else:
            if i >= n:
                break
            flag = data[i]
            i += 1
            if flag == 0:
                # End of line
                x = 0
                y += 1
                continue
            code = flag >> 6
            if code == 0:
                # 00 00LLLLLL -> L pixels of color 0
                length = flag & 0x3F
                x = min(width, x + length)
            elif code == 1:
                # 00 01LLLLLL LLLLLLLL -> 14-bit length of color 0
                if i >= n:
                    break
                length = ((flag & 0x3F) << 8) | data[i]
                i += 1
                x = min(width, x + length)
            elif code == 2:
                # 00 10LLLLLL CCCCCCCC -> L pixels of color C
                if i >= n:
                    break
                length = flag & 0x3F
                color = data[i]
                i += 1
                end_x = min(width, x + length)
                if color != 0 and end_x > x:
                    row_off = y * width
                    out[row_off + x : row_off + end_x] = bytes([color]) * (end_x - x)
                x = end_x
            else:
                # 00 11LLLLLL LLLLLLLL CCCCCCCC -> 14-bit length of color C
                if i + 1 >= n:
                    break
                length = ((flag & 0x3F) << 8) | data[i]
                color = data[i + 1]
                i += 2
                end_x = min(width, x + length)
                if color != 0 and end_x > x:
                    row_off = y * width
                    out[row_off + x : row_off + end_x] = bytes([color]) * (end_x - x)
                x = end_x
    return bytes(out)


def _normalize_cue_image(img_rgba: Image.Image) -> Optional[Image.Image]:
    """Tight-crop a subtitle RGBA bitmap and normalize it onto a high-contrast dark slate plate."""
    bbox = img_rgba.getbbox()
    if not bbox:
        return None
    cropped = img_rgba.crop(bbox)
    if cropped.width < 4 or cropped.height < 4:
        return None

    # Check if foreground text is dark (e.g. dark DVD text); ensure crisp bright text on dark background
    alpha = cropped.getchannel("A")
    gray = cropped.convert("L")
    # Measure mean brightness of opaque pixels
    alpha_bytes = alpha.tobytes()
    gray_bytes = gray.tobytes()
    total_lum = 0
    opaque_cnt = 0
    for a, g in zip(alpha_bytes, gray_bytes):
        if a > 40:
            total_lum += g
            opaque_cnt += 1
    if opaque_cnt < 10:
        return None

    mean_lum = total_lum / opaque_cnt
    if mean_lum < 95:
        # Invert RGB channels while preserving alpha so dark text becomes crisp light text
        r, g, b, a_ch = cropped.split()
        cropped = Image.merge("RGBA", (ImageOps.invert(r), ImageOps.invert(g), ImageOps.invert(b), a_ch))

    pad = 10
    bg = Image.new("RGB", (cropped.width + pad * 2, cropped.height + pad * 2), (18, 22, 30))
    bg.paste(cropped, (pad, pad), cropped)
    return bg


def parse_pgs_sup(
    sup_path: Path,
    out_dir: Path,
    max_cues: Optional[int] = None,
    progress_cb: Optional[Callable[[str], None]] = None,
) -> list[ExtractedCue]:
    """Parse a Blu-ray PGS .sup file into timestamped cropped PNG cues."""
    out_dir.mkdir(parents=True, exist_ok=True)
    raw = sup_path.read_bytes()
    pos = 0
    total = len(raw)

    palettes: dict[int, dict[int, tuple[int, int, int, int]]] = {}
    objects: dict[int, dict] = {}
    current_pcs: Optional[dict] = None
    cues: list[ExtractedCue] = []

    while pos + 13 <= total:
        if raw[pos : pos + 2] != b"PG":
            nxt = raw.find(b"PG", pos + 1)
            if nxt == -1:
                break
            pos = nxt
            continue

        pts_90k, _dts_90k, seg_type, seg_size = struct.unpack(">IIBH", raw[pos + 2 : pos + 13])
        seg_start = pos + 13
        seg_end = seg_start + seg_size
        if seg_end > total:
            break
        payload = raw[seg_start:seg_end]
        pos = seg_end
        pts_ms = int(round(pts_90k / 90.0))

        if seg_type == 0x16:  # PCS - Presentation Composition Segment
            if len(payload) < 11:
                continue
            vid_w, vid_h, _fps, _comp_num, comp_state, _pal_upd, pal_id, obj_count = struct.unpack(
                ">HHBHBBBB", payload[:11]
            )
            if comp_state in (0x80, 0x40):  # Epoch start or acquisition point
                objects.clear()
            comp_objs = []
            off = 11
            for _ in range(obj_count):
                if off + 8 > len(payload):
                    break
                obj_id, win_id, cropped_flag, ox, oy = struct.unpack(">HBBHH", payload[off : off + 8])
                off += 8
                if cropped_flag & 0x40:
                    off += 8  # crop rect
                comp_objs.append((obj_id, ox, oy))
            current_pcs = {
                "pts_ms": pts_ms,
                "vid_w": vid_w,
                "vid_h": vid_h,
                "pal_id": pal_id,
                "objs": comp_objs,
            }

        elif seg_type == 0x14:  # PDS - Palette Definition Segment
            if len(payload) < 2:
                continue
            pal_id = payload[0]
            pal = palettes.setdefault(pal_id, {})
            off = 2
            while off + 5 <= len(payload):
                entry_id, y, cr, cb, alpha = struct.unpack("BBBBB", payload[off : off + 5])
                pal[entry_id] = _ycbcr_to_rgba(y, cr, cb, alpha)
                off += 5

        elif seg_type == 0x15:  # ODS - Object Definition Segment
            if len(payload) < 4:
                continue
            obj_id, _ver, seq_flag = struct.unpack(">HBB", payload[:4])
            is_first = bool(seq_flag & 0x80)
            if is_first:
                if len(payload) < 11:
                    continue
                # 3-byte object data length, 2-byte width, 2-byte height
                ow, oh = struct.unpack(">HH", payload[7:11])
                objects[obj_id] = {
                    "width": ow,
                    "height": oh,
                    "data": bytearray(payload[11:]),
                }
            else:
                if obj_id in objects:
                    objects[obj_id]["data"].extend(payload[4:])

        elif seg_type == 0x80:  # END of display set
            if current_pcs is None:
                continue

            # Close previous open cue's end timestamp
            if cues and cues[-1].end_ms <= cues[-1].start_ms:
                cues[-1].end_ms = max(cues[-1].start_ms + 300, current_pcs["pts_ms"])

            if current_pcs["objs"]:
                pal = palettes.get(current_pcs["pal_id"], {})
                # Composite all objects in this display set
                rendered_parts: list[tuple[int, int, Image.Image]] = []
                for obj_id, ox, oy in current_pcs["objs"]:
                    obj = objects.get(obj_id)
                    if not obj or obj["width"] <= 0 or obj["height"] <= 0:
                        continue
                    ow, oh = obj["width"], obj["height"]
                    idx_buf = _decode_pgs_rle(bytes(obj["data"]), ow, oh)
                    rgba = bytearray(ow * oh * 4)
                    for px_i, c_idx in enumerate(idx_buf):
                        r, g, b, a = pal.get(c_idx, (0, 0, 0, 0))
                        base = px_i * 4
                        rgba[base] = r
                        rgba[base + 1] = g
                        rgba[base + 2] = b
                        rgba[base + 3] = a
                    part_img = Image.frombytes("RGBA", (ow, oh), bytes(rgba))
                    rendered_parts.append((ox, oy, part_img))

                if rendered_parts:
                    min_x = min(ox for ox, _, _ in rendered_parts)
                    min_y = min(oy for _, oy, _ in rendered_parts)
                    max_x = max(ox + im.width for ox, _, im in rendered_parts)
                    max_y = max(oy + im.height for _, oy, im in rendered_parts)
                    canvas = Image.new("RGBA", (max(1, max_x - min_x), max(1, max_y - min_y)), (0, 0, 0, 0))
                    for ox, oy, im in rendered_parts:
                        canvas.alpha_composite(im, (ox - min_x, oy - min_y))
                    plate = _normalize_cue_image(canvas)
                    if plate is not None:
                        cue_id = len(cues) + 1
                        img_path = out_dir / f"cue_{cue_id:05d}.png"
                        plate.save(img_path, format="PNG")
                        cues.append(
                            ExtractedCue(
                                id=cue_id,
                                start_ms=current_pcs["pts_ms"],
                                end_ms=current_pcs["pts_ms"],  # closed by next display set
                                image_path=str(img_path),
                                width=plate.width,
                                height=plate.height,
                            )
                        )
                        if progress_cb and cue_id % 50 == 0:
                            progress_cb(f"Decoded {cue_id} PGS subtitle bitmaps...")
                        if max_cues and len(cues) >= max_cues:
                            break
            current_pcs = None

    # Ensure last cue has a sensible duration
    for i, c in enumerate(cues):
        if c.end_ms <= c.start_ms:
            if i + 1 < len(cues):
                c.end_ms = min(cues[i + 1].start_ms, c.start_ms + 5000)
            else:
                c.end_ms = c.start_ms + 3500
        elif c.end_ms - c.start_ms > 12_000:
            c.end_ms = c.start_ms + 8000

    return cues


# ---------------------------------------------------------------------------
# Universal FFmpeg Bitmap Subtitle Fallback (VobSub / DVB / etc.)
# ---------------------------------------------------------------------------

def _extract_via_ffmpeg_overlay(
    video_path: str,
    stream: SubtitleStreamInfo,
    out_dir: Path,
    duration_sec: float,
    max_cues: Optional[int] = None,
    progress_cb: Optional[Callable[[str], None]] = None,
) -> list[ExtractedCue]:
    """
    Universal fallback for VobSub (dvd_subtitle) / DVB bitmap subtitles:
    Renders the subtitle stream onto a transparent canvas via FFmpeg and detects non-empty changes.
    """
    out_dir.mkdir(parents=True, exist_ok=True)
    if progress_cb:
        progress_cb(f"Rendering {stream.codec.upper()} bitmap frames via FFmpeg...")

    # First obtain packet timestamps via ffprobe so we only seek/render where subtitles exist
    probe_cmd = [
        "ffprobe",
        "-v",
        "quiet",
        "-select_streams",
        str(stream.index),
        "-show_entries",
        "packet=pts_time,duration_time",
        "-of",
        "json",
        video_path,
    ]
    res = subprocess.run(probe_cmd, capture_output=True, text=True, timeout=60, check=False)
    packets = []
    if res.returncode == 0 and res.stdout.strip():
        try:
            packets = json.loads(res.stdout).get("packets") or []
        except Exception:
            packets = []

    cues: list[ExtractedCue] = []
    if not packets:
        return cues

    # Render each packet timestamp cleanly onto a 1280x720 dark canvas
    limit = min(len(packets), max_cues or len(packets))
    for i in range(limit):
        pkt = packets[i]
        try:
            start_s = float(pkt.get("pts_time") or 0.0)
        except (TypeError, ValueError):
            continue
        dur_s = 0.0
        try:
            dur_s = float(pkt.get("duration_time") or 0.0)
        except (TypeError, ValueError):
            dur_s = 0.0
        if dur_s <= 0.1:
            if i + 1 < len(packets):
                try:
                    nxt = float(packets[i + 1].get("pts_time") or (start_s + 3.0))
                    dur_s = max(0.6, min(6.0, nxt - start_s))
                except Exception:
                    dur_s = 3.0
            else:
                dur_s = 3.0

        # Sample slightly after start_s so subtitle is visible
        sample_t = start_s + min(0.15, dur_s * 0.25)
        tmp_png = out_dir / f"raw_{i:05d}.png"
        cmd = [
            "ffmpeg",
            "-hide_banner",
            "-y",
            "-ss",
            f"{max(0.0, sample_t - 0.1):.3f}",
            "-i",
            video_path,
            "-filter_complex",
            f"color=c=black@0.0:s=1280x720:d=1,format=rgba[bg];[0:{stream.index}]scale=1280:720:force_original_aspect_ratio=decrease[sub];[bg][sub]overlay=(W-w)/2:(H-h)/2:shortest=1",
            "-frames:v",
            "1",
            str(tmp_png),
        ]
        subprocess.run(cmd, capture_output=True, timeout=15, check=False)
        if tmp_png.exists():
            try:
                im = Image.open(tmp_png).convert("RGBA")
                plate = _normalize_cue_image(im)
                tmp_png.unlink(missing_ok=True)
                if plate is not None:
                    cue_id = len(cues) + 1
                    final_png = out_dir / f"cue_{cue_id:05d}.png"
                    plate.save(final_png, format="PNG")
                    cues.append(
                        ExtractedCue(
                            id=cue_id,
                            start_ms=int(round(start_s * 1000)),
                            end_ms=int(round((start_s + dur_s) * 1000)),
                            image_path=str(final_png),
                            width=plate.width,
                            height=plate.height,
                        )
                    )
                    if progress_cb and cue_id % 20 == 0:
                        progress_cb(f"Rendered {cue_id}/{limit} bitmap cues...")
            except Exception:
                tmp_png.unlink(missing_ok=True)

    return cues


def extract_bitmap_cues(
    video_path: str,
    stream: SubtitleStreamInfo,
    work_dir: Path,
    duration_sec: float = 0.0,
    max_cues: Optional[int] = None,
    progress_cb: Optional[Callable[[str], None]] = None,
) -> list[ExtractedCue]:
    """Extract timestamped PNG cues from a PGS, VobSub, or DVB subtitle track."""
    cues_dir = work_dir / f"cues_s{stream.index}"
    cues_dir.mkdir(parents=True, exist_ok=True)

    if stream.codec in ("hdmv_pgs_subtitle", "pgssub"):
        sup_path = work_dir / f"track_{stream.index}.sup"
        if progress_cb:
            progress_cb(f"Extracting PGS subtitle stream #{stream.index} ({stream.language.upper()})...")
        cmd = [
            "ffmpeg",
            "-hide_banner",
            "-y",
            "-i",
            video_path,
            "-map",
            f"0:{stream.index}",
            "-c:s",
            "copy",
            "-f",
            "sup",
            str(sup_path),
        ]
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=180, check=False)
        if res.returncode != 0 or not sup_path.exists() or sup_path.stat().st_size == 0:
            # Try mkvextract as fallback
            if shutil.which("mkvextract"):
                subprocess.run(
                    ["mkvextract", "tracks", video_path, f"{stream.index}:{sup_path}"],
                    capture_output=True,
                    timeout=180,
                    check=False,
                )
        if sup_path.exists() and sup_path.stat().st_size > 0:
            return parse_pgs_sup(sup_path, cues_dir, max_cues=max_cues, progress_cb=progress_cb)

    # Fallback for VobSub / DVB / others
    return _extract_via_ffmpeg_overlay(
        video_path,
        stream,
        cues_dir,
        duration_sec=duration_sec,
        max_cues=max_cues,
        progress_cb=progress_cb,
    )


# ---------------------------------------------------------------------------
# Batched Contact-Sheet Composite Image Builder
# ---------------------------------------------------------------------------

def _load_font(size: int) -> ImageFont.FreeTypeFont | ImageFont.ImageFont:
    candidates = [
        "/usr/share/fonts/TTF/DejaVuSansMono-Bold.ttf",
        "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/noto/NotoSansMono-Bold.ttf",
        "/usr/share/fonts/liberation/LiberationMono-Bold.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf",
    ]
    for path in candidates:
        if os.path.exists(path):
            try:
                return ImageFont.truetype(path, size)
            except Exception:
                pass
    return ImageFont.load_default()


def build_contact_sheet(
    batch: list[ExtractedCue],
    out_path: Path,
    language: str,
    batch_idx: int,
    batch_total: int,
    max_width: int = 1280,
) -> Path:
    """
    Combine multiple consecutive subtitle bitmaps into one clean, high-contrast numbered
    vertical strip so a vision model has full multi-line dialogue context.
    """
    header_h = 42
    badge_w = 138
    row_pad_y = 10
    row_pad_x = 14
    max_sub_w = max_width - badge_w - row_pad_x * 2

    loaded: list[tuple[ExtractedCue, Image.Image]] = []
    for cue in batch:
        im = Image.open(cue.image_path).convert("RGB")
        # Scale up very small DVD subtitles slightly for sharp OCR; shrink oversized ones
        scale = 1.0
        if im.height < 36:
            scale = min(1.8, 44.0 / max(1, im.height))
        if im.width * scale > max_sub_w:
            scale = max_sub_w / max(1, im.width)
        if abs(scale - 1.0) > 0.05:
            im = im.resize(
                (max(1, int(round(im.width * scale))), max(1, int(round(im.height * scale)))),
                Image.Resampling.LANCZOS,
            )
        loaded.append((cue, im))

    sheet_w = min(max_width, max(640, badge_w + row_pad_x * 2 + max((im.width for _, im in loaded), default=480)))
    row_heights = [max(44, im.height + row_pad_y * 2) for _, im in loaded]
    sheet_h = header_h + sum(row_heights) + 8

    canvas = Image.new("RGB", (sheet_w, sheet_h), (14, 17, 23))
    draw = ImageDraw.Draw(canvas)
    font_hdr = _load_font(16)
    font_id = _load_font(17)
    font_ts = _load_font(11)

    # Header bar
    draw.rectangle([0, 0, sheet_w, header_h], fill=(24, 30, 42))
    first_id = batch[0].id
    last_id = batch[-1].id
    hdr_text = (
        f"SUBTITLE OCR SHEET  •  Batch {batch_idx}/{batch_total}  •  "
        f"Language: {lang_display(language)} ({language})  •  Cues #{first_id}–#{last_id}"
    )
    draw.text((14, 11), hdr_text, fill=(215, 226, 244), font=font_hdr)
    draw.line([(0, header_h - 1), (sheet_w, header_h - 1)], fill=(52, 65, 88), width=1)

    y = header_h
    for idx, (cue, im) in enumerate(loaded):
        rh = row_heights[idx]
        row_bg = (18, 22, 30) if idx % 2 == 0 else (22, 27, 37)
        draw.rectangle([0, y, sheet_w, y + rh], fill=row_bg)

        # Crisp ID badge on left
        badge_rect = [10, y + 7, badge_w - 8, y + rh - 7]
        draw.rounded_rectangle(badge_rect, radius=6, fill=(32, 43, 62), outline=(66, 135, 245), width=1)
        draw.text((20, y + 10), f"[{cue.id:03d}]", fill=(122, 184, 255), font=font_id)
        ts_label = format_srt_time(cue.start_ms)[:8]
        draw.text((20, y + 30), ts_label, fill=(142, 156, 178), font=font_ts)

        # Paste bitmap centered vertically
        py = y + (rh - im.height) // 2
        canvas.paste(im, (badge_w + 6, py))

        # Subtle row divider
        draw.line([(0, y + rh - 1), (sheet_w, y + rh - 1)], fill=(38, 46, 62), width=1)
        y += rh

    out_path.parent.mkdir(parents=True, exist_ok=True)
    canvas.save(out_path, format="PNG", optimize=True)
    return out_path


# ---------------------------------------------------------------------------
# Vision OCR Backends (Codex CLI, Gemini CLI, Claude CLI, Tesseract)
# ---------------------------------------------------------------------------

OCR_JSON_SCHEMA = {
    "type": "object",
    "properties": {
        "cues": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "text": {"type": "string"},
                },
                "required": ["id", "text"],
                "additionalProperties": False,
            },
        }
    },
    "required": ["cues"],
    "additionalProperties": False,
}


def _build_vision_prompt(batch: list[ExtractedCue], language: str, prev_context: list[str]) -> str:
    ids = [c.id for c in batch]
    ctx_block = ""
    if prev_context:
        ctx_lines = "\n".join(f"  - {line}" for line in prev_context)
        ctx_block = (
            "\nPreceding dialogue lines (context only — do NOT include these in output, "
            "use them for character names, tone, and sentence continuation):\n"
            f"{ctx_lines}\n"
        )
    return (
        f"Transcribe every subtitle row in the attached image.\n"
        f"Language: {lang_display(language)} ({language}).\n"
        f"Each row is labeled on the left with a bracketed integer ID: {ids[0]} through {ids[-1]} "
        f"(total {len(ids)} rows).\n"
        f"{ctx_block}\n"
        "Rules:\n"
        "1. Return JSON matching the schema with an entry for EVERY ID in exact order.\n"
        "2. Preserve natural line breaks inside a single subtitle using '\\n'.\n"
        "3. Keep exact spelling, umlauts/diacritics, punctuation, dashes for two speakers, and italics (<i>...</i>) if clearly italic.\n"
        "4. Fix obvious bitmap/anti-aliasing artifacts using dialogue context, without inventing words.\n"
        "5. Output ONLY valid JSON — no extra commentary."
    )


def _parse_json_cues(raw_text: str) -> dict[int, str]:
    txt = raw_text.strip()
    # Strip markdown code fences if present
    m = re.search(r"```(?:json)?\s*(\{.*?\})\s*```", txt, flags=re.S)
    if m:
        txt = m.group(1)
    else:
        first_brace = txt.find("{")
        last_brace = txt.rfind("}")
        if first_brace != -1 and last_brace > first_brace:
            txt = txt[first_brace : last_brace + 1]
    data = json.loads(txt)
    result: dict[int, str] = {}
    for item in data.get("cues", []):
        cid = int(item["id"])
        result[cid] = str(item.get("text", "")).strip()
    return result


def _ocr_batch_codex(
    sheet_path: Path,
    batch: list[ExtractedCue],
    language: str,
    prev_context: list[str],
    model: str = "",
) -> dict[int, str]:
    schema_file = None
    out_file = None
    try:
        with tempfile.NamedTemporaryFile("w", suffix=".schema.json", delete=False) as sf:
            json.dump(OCR_JSON_SCHEMA, sf)
            schema_file = sf.name
        with tempfile.NamedTemporaryFile("w", suffix=".out.json", delete=False) as of:
            out_file = of.name

        prompt = _build_vision_prompt(batch, language, prev_context)
        cmd = [
            "codex",
            "exec",
            "-i",
            str(sheet_path),
            "--ephemeral",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "--output-schema",
            schema_file,
            "-o",
            out_file,
        ]
        if model.strip():
            cmd.extend(["-m", model.strip()])
        cmd.append(prompt)

        res = subprocess.run(cmd, capture_output=True, text=True, timeout=180, check=False)
        if res.returncode != 0:
            raise RuntimeError(f"codex exec failed (exit {res.returncode}): {(res.stderr or res.stdout)[-400:]}")
        raw = Path(out_file).read_text(encoding="utf-8")
        return _parse_json_cues(raw)
    finally:
        for f in (schema_file, out_file):
            if f and os.path.exists(f):
                try:
                    os.unlink(f)
                except OSError:
                    pass


def _ocr_batch_gemini(
    sheet_path: Path,
    batch: list[ExtractedCue],
    language: str,
    prev_context: list[str],
    model: str = "",
) -> dict[int, str]:
    prompt = (
        f"Read the image file at `{sheet_path}` and transcribe all subtitle rows.\n\n"
        + _build_vision_prompt(batch, language, prev_context)
    )
    cmd = ["gemini", "-p", prompt]
    if model.strip():
        cmd.extend(["-m", model.strip()])
    res = subprocess.run(cmd, capture_output=True, text=True, timeout=180, check=False)
    if res.returncode != 0:
        raise RuntimeError(f"gemini CLI failed (exit {res.returncode}): {(res.stderr or res.stdout)[-400:]}")
    return _parse_json_cues(res.stdout)


def _ocr_batch_claude(
    sheet_path: Path,
    batch: list[ExtractedCue],
    language: str,
    prev_context: list[str],
    model: str = "",
) -> dict[int, str]:
    prompt = (
        f"Inspect the image file `{sheet_path}` and transcribe all subtitle rows.\n\n"
        + _build_vision_prompt(batch, language, prev_context)
    )
    cmd = ["claude", "-p", prompt, "--allowedTools", "Read"]
    if model.strip():
        cmd.extend(["--model", model.strip()])
    res = subprocess.run(cmd, capture_output=True, text=True, timeout=180, check=False)
    if res.returncode != 0:
        raise RuntimeError(f"claude CLI failed (exit {res.returncode}): {(res.stderr or res.stdout)[-400:]}")
    return _parse_json_cues(res.stdout)


def _ocr_batch_tesseract(batch: list[ExtractedCue], language: str) -> dict[int, str]:
    lang_map = {
        "deu": "deu",
        "eng": "eng",
        "fra": "fra",
        "spa": "spa",
        "ita": "ita",
        "nld": "nld",
        "por": "por",
        "pol": "pol",
        "rus": "rus",
    }
    tess_lang = lang_map.get(normalize_lang(language), "eng")
    result: dict[int, str] = {}
    for cue in batch:
        # Invert dark plate to black-on-white for better tesseract accuracy
        im = Image.open(cue.image_path).convert("L")
        inv = ImageOps.invert(im)
        with tempfile.NamedTemporaryFile(suffix=".png", delete=False) as tf:
            tmp_path = tf.name
        try:
            inv.save(tmp_path)
            cmd = ["tesseract", tmp_path, "stdout", "-l", tess_lang, "--psm", "6"]
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=20, check=False)
            if res.returncode != 0 and tess_lang != "eng":
                res = subprocess.run(
                    ["tesseract", tmp_path, "stdout", "-l", "eng", "--psm", "6"],
                    capture_output=True,
                    text=True,
                    timeout=20,
                    check=False,
                )
            text = "\n".join(line.strip() for line in res.stdout.splitlines() if line.strip())
            result[cue.id] = text
        finally:
            if os.path.exists(tmp_path):
                os.unlink(tmp_path)
    return result


def ocr_batch(
    sheet_path: Path,
    batch: list[ExtractedCue],
    engine: str,
    language: str,
    prev_context: list[str],
    model: str = "",
) -> dict[int, str]:
    if engine == "codex":
        return _ocr_batch_codex(sheet_path, batch, language, prev_context, model=model)
    if engine == "gemini":
        return _ocr_batch_gemini(sheet_path, batch, language, prev_context, model=model)
    if engine == "claude":
        return _ocr_batch_claude(sheet_path, batch, language, prev_context, model=model)
    if engine == "tesseract":
        return _ocr_batch_tesseract(batch, language)
    raise ValueError(f"Unsupported OCR engine: {engine}")


def write_srt(cues: list[OcrCue], out_path: Path) -> Path:
    lines: list[str] = []
    idx = 1
    for cue in cues:
        text = cue.text.strip()
        if not text:
            continue
        lines.append(str(idx))
        lines.append(f"{format_srt_time(cue.start_ms)} --> {format_srt_time(cue.end_ms)}")
        lines.append(text)
        lines.append("")
        idx += 1
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text("\n".join(lines), encoding="utf-8")
    return out_path


def run_full_subtitle_ocr(
    video_path: str,
    stream: SubtitleStreamInfo,
    out_srt_path: Path,
    engine: str = "codex",
    batch_size: int = 20,
    context_lines: int = 3,
    model: str = "",
    duration_sec: float = 0.0,
    cancel_check: Optional[Callable[[], bool]] = None,
    progress_cb: Optional[Callable[[str, float], None]] = None,
) -> Path:
    """Full end-to-end bitmap subtitle extraction -> composite contact sheets -> Vision AI OCR -> SRT."""
    work_dir = Path(tempfile.mkdtemp(prefix="transcodr_ocr_"))
    try:
        if progress_cb:
            progress_cb(f"Extracting bitmap subtitles ({stream.language.upper()} #{stream.index})...", 2.0)

        extracted = extract_bitmap_cues(
            video_path,
            stream,
            work_dir,
            duration_sec=duration_sec,
            progress_cb=lambda msg: progress_cb(msg, 8.0) if progress_cb else None,
        )
        if not extracted:
            raise RuntimeError(f"No readable bitmap cues found in subtitle stream #{stream.index}.")

        batch_size = max(4, min(40, batch_size))
        batches = [extracted[i : i + batch_size] for i in range(0, len(extracted), batch_size)]
        total_batches = len(batches)
        transcribed: list[OcrCue] = []
        rolling_ctx: list[str] = []

        for b_idx, batch in enumerate(batches, start=1):
            if cancel_check and cancel_check():
                raise RuntimeError("Cancelled by user.")

            sheet_path = work_dir / f"sheet_{b_idx:04d}.png"
            build_contact_sheet(batch, sheet_path, stream.language, b_idx, total_batches)

            pct = 10.0 + ((b_idx - 1) / max(1, total_batches)) * 88.0
            if progress_cb:
                progress_cb(
                    f"AI OCR ({engine.upper()}) batch {b_idx}/{total_batches} "
                    f"(cues {batch[0].id}–{batch[-1].id} of {len(extracted)})...",
                    pct,
                )

            try:
                mapping = ocr_batch(sheet_path, batch, engine, stream.language, rolling_ctx, model=model)
            except Exception as exc:
                # If a vision CLI fails mid-way and tesseract is installed, fall back per batch instead of losing work
                if engine != "tesseract" and shutil.which("tesseract"):
                    if progress_cb:
                        progress_cb(f"{engine} failed on batch {b_idx} ({exc}); falling back to Tesseract...", pct)
                    mapping = _ocr_batch_tesseract(batch, stream.language)
                else:
                    raise

            for cue in batch:
                txt = mapping.get(cue.id, "").strip()
                transcribed.append(
                    OcrCue(
                        id=cue.id,
                        start_ms=cue.start_ms,
                        end_ms=cue.end_ms,
                        text=txt,
                        image_path=cue.image_path,
                    )
                )
                if txt:
                    rolling_ctx.append(txt.replace("\n", " / "))
                    if len(rolling_ctx) > max(0, context_lines):
                        rolling_ctx = rolling_ctx[-context_lines:]

        write_srt(transcribed, out_srt_path)
        if progress_cb:
            progress_cb(f"OCR complete: {len(transcribed)} cues written to {out_srt_path.name}", 100.0)
        return out_srt_path
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)


def preview_ocr_batch(
    video_path: str,
    stream: SubtitleStreamInfo,
    engine: str = "codex",
    batch_size: int = 12,
    model: str = "",
    duration_sec: float = 0.0,
    progress_cb: Optional[Callable[[str], None]] = None,
) -> OcrPreviewResult:
    """
    Extract the first `batch_size` cues from a bitmap subtitle track, stitch them into a
    contact sheet, and run 1 OCR batch so the user can visually inspect the sheet & text.
    """
    t0 = time.monotonic()
    work_dir = Path(tempfile.mkdtemp(prefix="transcodr_ocr_preview_"))
    extracted = extract_bitmap_cues(
        video_path,
        stream,
        work_dir,
        duration_sec=duration_sec,
        max_cues=max(4, min(25, batch_size)),
        progress_cb=progress_cb,
    )
    if not extracted:
        raise RuntimeError(f"No bitmap subtitle cues found in track #{stream.index}.")

    sheet_path = work_dir / "preview_sheet.png"
    build_contact_sheet(extracted, sheet_path, stream.language, 1, 1)

    if progress_cb:
        progress_cb(f"Sending {len(extracted)}-cue composite sheet to {engine.upper()}...")

    notice = ""
    try:
        mapping = ocr_batch(sheet_path, extracted, engine, stream.language, [], model=model)
    except Exception as exc:
        if engine != "tesseract" and shutil.which("tesseract"):
            notice = f"{engine.upper()} error ({exc}) — fell back to local Tesseract."
            mapping = _ocr_batch_tesseract(extracted, stream.language)
        else:
            raise

    cues = [
        OcrCue(
            id=c.id,
            start_ms=c.start_ms,
            end_ms=c.end_ms,
            text=mapping.get(c.id, ""),
            image_path=c.image_path,
        )
        for c in extracted
    ]
    elapsed_ms = int((time.monotonic() - t0) * 1000)
    return OcrPreviewResult(
        sheet_path=str(sheet_path),
        total_cues=len(extracted),
        batch_cues=len(extracted),
        engine=engine,
        language=stream.language,
        cues=cues,
        elapsed_ms=elapsed_ms,
        notice=notice,
    )
