from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile
from collections import Counter
from pathlib import Path
from typing import Callable, Optional

from .models import (
    AnalysisRecommendation,
    CropRect,
    EncodingConfig,
    MediaInfo,
    SystemCapabilities,
    format_bytes,
    normalize_lang,
)


def detect_crop(media: MediaInfo, progress_cb: Optional[Callable[[str], None]] = None) -> Optional[CropRect]:
    """Sample 3 points in the file using ffmpeg cropdetect to robustly find black bars."""
    if not media.video or media.video.width <= 0 or media.video.height <= 0:
        return None
    w, h = media.video.width, media.video.height
    dur = max(1.0, media.duration_sec)
    points = [dur * 0.2, dur * 0.5, dur * 0.78] if dur > 15 else [dur * 0.35]

    crops: list[tuple[int, int, int, int]] = []
    for idx, ts in enumerate(points):
        if progress_cb:
            progress_cb(f"Detecting crop bars ({idx + 1}/{len(points)})...")
        cmd = [
            "ffmpeg",
            "-hide_banner",
            "-ss",
            f"{ts:.2f}",
            "-i",
            media.path,
            "-frames:v",
            "24",
            "-vf",
            "cropdetect=limit=24:round=2:reset=0",
            "-f",
            "null",
            "-",
        ]
        try:
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=12, check=False)
            matches = re.findall(r"crop=(\d+):(\d+):(\d+):(\d+)", res.stderr)
            for cw, ch, cx, cy in matches[-6:]:
                iw, ih, ix, iy = int(cw), int(ch), int(cx), int(cy)
                if iw >= w * 0.55 and ih >= h * 0.55 and iw <= w and ih <= h:
                    crops.append((ix, iy, iw, ih))
        except Exception:
            continue

    if not crops:
        return None

    # Use union/most-common safe crop so we never accidentally clip active picture
    counts = Counter(crops)
    best_x, best_y, best_w, best_h = counts.most_common(1)[0][0]

    # Ignore tiny 2-6px jitter; only propose meaningful black-bar crop (>= 12px total)
    if (w - best_w) < 12 and (h - best_h) < 12:
        return None
    return CropRect(x=best_x, y=best_y, w=best_w, h=best_h)


def _cap_height_value(res_cap: str, src_h: int) -> int:
    table = {
        "2160p": 2160,
        "1440p": 1440,
        "1080p": 1080,
        "720p": 720,
        "480p": 480,
    }
    cap = table.get(res_cap)
    if cap is None:
        return src_h
    return min(src_h, cap)


def analyze_media(
    media: MediaInfo,
    config: EncodingConfig,
    caps: SystemCapabilities,
    run_crop_probe: bool = True,
    use_ai_advisor: bool = False,
    progress_cb: Optional[Callable[[str], None]] = None,
) -> AnalysisRecommendation:
    v = media.video
    reasons: list[str] = []

    detected_crop: Optional[CropRect] = None
    if run_crop_probe and v is not None:
        detected_crop = detect_crop(media, progress_cb=progress_cb)
        if detected_crop:
            reasons.append(
                f"Detected black bars: active picture is {detected_crop.w}×{detected_crop.h} "
                f"(cropping removes wasted pixels)."
            )

    if progress_cb:
        progress_cb("Evaluating codec efficiency, bitrate, audio & subtitles...")

    # Audio bloat audit
    keep_audio_langs = {normalize_lang(l) for l in config.audio.keep_languages}
    audio_savings_bytes = 0
    huge_audio_names: list[str] = []
    dropped_audio_bytes = 0
    matched_audio = [
        a for a in media.audio_streams if not keep_audio_langs or a.language in keep_audio_langs
    ]
    if not matched_audio and config.audio.keep_und_if_none_matched:
        matched_audio = list(media.audio_streams)
    matched_audio_ids = {a.index for a in matched_audio}

    for a in media.audio_streams:
        if a.index not in matched_audio_ids:
            dropped_audio_bytes += a.estimated_bytes
            continue
        is_huge = (
            a.codec.lower() in {c.lower() for c in config.audio.huge_codecs}
            or (a.bitrate_bps >= config.audio.huge_bitrate_threshold_kbps * 1000)
        )
        if is_huge and config.audio.policy != "copy_all":
            target_kbps = (
                config.audio.stereo_bitrate_kbps
                if (a.channels <= 2 or config.audio.downmix_surround_to_stereo)
                else config.audio.surround_bitrate_kbps
            )
            est_new = int((target_kbps * 1000 / 8.0) * max(1.0, media.duration_sec))
            saved = max(0, a.estimated_bytes - est_new)
            audio_savings_bytes += saved
            huge_audio_names.append(
                f"{a.language.upper()} {a.codec.upper()} ({format_bytes(a.estimated_bytes)} → ~{format_bytes(est_new)})"
            )

    if huge_audio_names:
        reasons.append("Huge audio tracks found: " + ", ".join(huge_audio_names[:3]) + ".")
    if dropped_audio_bytes > 50 * 1024 * 1024:
        reasons.append(f"Dropping non-matching language audio saves ~{format_bytes(dropped_audio_bytes)}.")

    # Subtitle audit
    keep_sub_langs = {normalize_lang(l) for l in config.subtitles.keep_languages}
    kept_subs = [
        s for s in media.subtitle_streams
        if not keep_sub_langs or s.language in keep_sub_langs or (config.subtitles.keep_forced_any_language and s.is_forced)
    ]
    bitmap_subs = [s for s in kept_subs if s.is_bitmap]
    if bitmap_subs:
        reasons.append(
            f"{len(bitmap_subs)} picture-based subtitle track(s) ({', '.join({s.codec.upper() for s in bitmap_subs})}) "
            f"can be converted to clean SRT via {config.subtitles.ocr_engine.upper()} Vision OCR."
        )

    if v is None:
        return AnalysisRecommendation(
            should_transcode_video=False,
            verdict="remux_only",
            headline="No video stream detected — audio/remux only",
            confidence="high",
            reasons=reasons or ["File has no video stream."],
            source_bitrate_mbps=round(media.bitrate_bps / 1_000_000, 2),
            bits_per_pixel=0.0,
            estimated_output_bytes=max(1, media.size_bytes - audio_savings_bytes - dropped_audio_bytes),
            estimated_savings_bytes=audio_savings_bytes + dropped_audio_bytes,
            estimated_savings_pct=round(((audio_savings_bytes + dropped_audio_bytes) / max(1, media.size_bytes)) * 100, 1),
            detected_crop=None,
            audio_savings_bytes=audio_savings_bytes + dropped_audio_bytes,
            bitmap_subtitle_count=len(bitmap_subs),
            suggested_video={"codec": "copy"},
        )

    # Video analysis
    src_w, src_h = max(1, v.width), max(1, v.height)
    fps = max(1.0, v.fps or 24.0)
    v_bps = max(100_000, v.bitrate_bps or media.bitrate_bps)
    v_mbps = v_bps / 1_000_000.0
    bpp = v_bps / (src_w * src_h * fps)

    target_h = _cap_height_value(config.video.resolution_cap, src_h)
    downscaling = target_h < src_h

    # Codec efficiency factor (higher = source is less efficient per bit)
    src_codec = v.codec.lower()
    if src_codec in ("mpeg2video", "vc1", "wmv3", "mpeg4", "msmpeg4v3", "mjpeg"):
        efficiency_class = "legacy"
        bpp_threshold = 0.06
    elif src_codec in ("h264", "avc"):
        efficiency_class = "h264"
        bpp_threshold = 0.075
    elif src_codec in ("hevc", "h265", "vp9"):
        efficiency_class = "modern"
        bpp_threshold = 0.095
    elif src_codec in ("av1",):
        efficiency_class = "nextgen"
        bpp_threshold = 0.115
    else:
        efficiency_class = "h264"
        bpp_threshold = 0.08

    # Estimate complexity score (0..100)
    complexity = int(min(100, max(15, (bpp / 0.18) * 65 + (15 if v.is_hdr else 0) + (10 if src_h >= 2160 else 0))))

    should_transcode = downscaling or (bpp > bpp_threshold) or (efficiency_class == "legacy")
    # Even if modern codec, if user wants HDR->SDR or crop with big bars, transcoding may be warranted,
    # otherwise strongly prefer stream-copy to avoid generational loss.
    if efficiency_class in ("modern", "nextgen") and not downscaling and bpp <= bpp_threshold:
        should_transcode = False

    # Pick recommended codec & CRF/preset (sweet spot between speed & quality)
    suggested_video: dict[str, object] = {}
    est_video_bytes = int((v_bps / 8.0) * max(1.0, media.duration_sec))

    if should_transcode:
        # Respect user's current codec family if already good, otherwise recommend libx265 (10-bit) or libsvtav1
        preferred = config.video.codec
        if preferred == "copy":
            preferred = "libx265" if caps.encoders.get("libx265") else (
                "libsvtav1" if caps.encoders.get("libsvtav1") else "libx264"
            )

        # Tune CRF based on resolution & source quality so we don't lose detail
        if preferred == "libsvtav1":
            crf = 25 if target_h >= 1080 else 27
            preset = "6"  # great speed/quality compromise for SVT-AV1
            target_bpp = 0.036 if target_h >= 1080 else 0.044
        elif preferred == "libx265":
            crf = 20 if target_h >= 1440 else (21 if target_h >= 1080 else 22)
            preset = "slow" if media.duration_sec < 1800 else "medium"
            target_bpp = 0.044 if target_h >= 1080 else 0.052
        elif preferred == "hevc_vaapi":
            crf = 23 if target_h >= 1080 else 24
            preset = "medium"
            target_bpp = 0.058
        elif preferred == "h264_vaapi":
            crf = 22
            preset = "medium"
            target_bpp = 0.082
        else:  # libx264
            crf = 19 if target_h >= 1080 else 20
            preset = "medium"
            target_bpp = 0.072

        scale_ratio = (target_h / src_h) ** 2 if downscaling else 1.0
        target_bps = min(v_bps * 0.85, target_bpp * (src_w * src_h * scale_ratio) * fps)
        # Floor bitrate reasonably so dark/grainy scenes retain detail
        target_bps = max(450_000, target_bps)
        est_new_video_bytes = int((target_bps / 8.0) * max(1.0, media.duration_sec))

        # Double-check: if video savings are tiny (<15%) and we aren't downscaling, don't waste quality/time!
        video_savings_ratio = 1.0 - (est_new_video_bytes / max(1, est_video_bytes))
        if not downscaling and video_savings_ratio < 0.15 and efficiency_class != "legacy":
            should_transcode = False
        else:
            suggested_video = {
                "codec": preferred,
                "rate_control": "crf",
                "crf": crf,
                "encoder_preset": preset,
                "ten_bit": preferred in ("libx265", "libsvtav1") or v.bit_depth >= 10,
                "resolution_cap": config.video.resolution_cap,
            }
            est_video_bytes_after = est_new_video_bytes
            reasons.insert(
                0,
                f"Source video is {src_codec.upper()} {src_w}×{src_h} at {v_mbps:.1f} Mbps (BPP {bpp:.3f}) — "
                f"high headroom to compress cleanly with {preferred} CRF {crf} ({preset}).",
            )

    if not should_transcode:
        suggested_video = {"codec": "copy"}
        est_video_bytes_after = est_video_bytes
        reasons.insert(
            0,
            f"Source video ({src_codec.upper()} {src_w}×{src_h} at {v_mbps:.1f} Mbps, BPP {bpp:.3f}) "
            f"is already well-compressed — stream-copying video avoids generational detail loss.",
        )

    total_audio_savings = audio_savings_bytes + dropped_audio_bytes
    video_savings = max(0, est_video_bytes - est_video_bytes_after)
    total_savings = video_savings + total_audio_savings
    est_output = max(1, media.size_bytes - total_savings)
    savings_pct = round((total_savings / max(1, media.size_bytes)) * 100.0, 1)

    if should_transcode:
        verdict = "transcode"
        headline = f"Transcode recommended — save ~{savings_pct:.0f}% (~{format_bytes(total_savings)}) with minimal detail loss"
    elif total_audio_savings > 30 * 1024 * 1024 or bitmap_subs:
        verdict = "copy_video"
        headline = f"Keep video as-is (Copy) & clean audio/subs — save ~{format_bytes(total_audio_savings)}"
    else:
        verdict = "remux_only"
        headline = "Already optimal — re-encoding is not recommended"

    rec = AnalysisRecommendation(
        should_transcode_video=should_transcode,
        verdict=verdict,
        headline=headline,
        confidence="high" if media.duration_sec >= 10 else "medium",
        reasons=reasons,
        source_bitrate_mbps=round(v_mbps, 2),
        bits_per_pixel=round(bpp, 4),
        estimated_output_bytes=est_output,
        estimated_savings_bytes=total_savings,
        estimated_savings_pct=savings_pct,
        detected_crop=detected_crop,
        audio_savings_bytes=total_audio_savings,
        bitmap_subtitle_count=len(bitmap_subs),
        complexity_score=complexity,
        suggested_video=suggested_video,
    )

    if use_ai_advisor and caps.tools.get("codex"):
        if progress_cb:
            progress_cb("Consulting Codex CLI for tailored encoding advice...")
        rec.ai_notes = _ask_codex_advisor(media, rec, caps)

    return rec


def _ask_codex_advisor(media: MediaInfo, rec: AnalysisRecommendation, caps: SystemCapabilities) -> str:
    """Ask Codex CLI for a concise expert second opinion based on probed metadata."""
    v = media.video
    summary = {
        "file": media.file_name,
        "size_mb": round(media.size_bytes / (1024 * 1024), 1),
        "duration_min": round(media.duration_sec / 60.0, 1),
        "video": None if not v else {
            "codec": v.codec,
            "resolution": f"{v.width}x{v.height}",
            "fps": v.fps,
            "bit_depth": v.bit_depth,
            "hdr": v.is_hdr,
            "interlaced": v.is_interlaced,
            "bitrate_mbps": round(v.bitrate_bps / 1_000_000, 2),
        },
        "audio": [
            {
                "lang": a.language,
                "codec": a.codec,
                "channels": a.channels,
                "bitrate_kbps": round(a.bitrate_bps / 1000),
                "size_mb": round(a.estimated_bytes / (1024 * 1024), 1),
            }
            for a in media.audio_streams
        ],
        "subtitles": [
            {"lang": s.language, "codec": s.codec, "bitmap": s.is_bitmap, "forced": s.is_forced}
            for s in media.subtitle_streams
        ],
        "available_encoders": [k for k, ok in caps.encoders.items() if ok],
        "heuristic_verdict": rec.headline,
        "heuristic_suggested_video": rec.suggested_video,
    }
    prompt = (
        "You are a video compression engineer. Review this ffprobe summary and give a crisp 2-3 sentence "
        "recommendation on whether to transcode or copy video, ideal codec/CRF/speed tradeoff without losing "
        "fine detail, and audio/subtitle handling (keep German & English, shrink huge audio, OCR bitmap subs). "
        "Plain concise prose, no markdown headings.\n\n"
        f"{json.dumps(summary, indent=2)}"
    )
    out_file = None
    try:
        with tempfile.NamedTemporaryFile("w+", suffix=".txt", delete=False) as tf:
            out_file = tf.name
        cmd = [
            "codex",
            "exec",
            "--ephemeral",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "-o",
            out_file,
            prompt,
        ]
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=45, check=False)
        if res.returncode == 0 and Path(out_file).exists():
            txt = Path(out_file).read_text(encoding="utf-8").strip()
            if txt:
                return txt
        return f"Codex advisor returned status {res.returncode}."
    except Exception as exc:
        return f"Codex advisor unavailable: {exc}"
    finally:
        if out_file and os.path.exists(out_file):
            try:
                os.unlink(out_file)
            except OSError:
                pass
