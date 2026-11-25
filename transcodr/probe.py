from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from typing import Any

from .models import (
    AudioStreamInfo,
    ChapterInfo,
    MediaInfo,
    SubtitleStreamInfo,
    VideoStreamInfo,
    normalize_lang,
)

BITMAP_SUBTITLE_CODECS = {
    "hdmv_pgs_subtitle",
    "pgssub",
    "dvd_subtitle",
    "dvdsub",
    "dvb_subtitle",
    "dvbsub",
    "xsub",
}

LOSSLESS_OR_HUGE_AUDIO_CODECS = {
    "dts",
    "dca",
    "truehd",
    "mlp",
    "flac",
    "alac",
    "wavpack",
    "pcm_s16le",
    "pcm_s24le",
    "pcm_s32le",
    "pcm_s16be",
    "pcm_s24be",
    "pcm_bluray",
    "pcm_dvd",
}

VIDEO_EXTENSIONS = {
    ".mkv",
    ".mp4",
    ".m4v",
    ".mov",
    ".avi",
    ".webm",
    ".ts",
    ".m2ts",
    ".mts",
    ".wmv",
    ".flv",
    ".mpg",
    ".mpeg",
    ".vob",
    ".ogv",
}


def _parse_fps(rate_str: str) -> float:
    if not rate_str or rate_str in ("0/0", "N/A"):
        return 24.0
    if "/" in rate_str:
        num, den = rate_str.split("/", 1)
        try:
            d = float(den)
            return float(num) / d if d > 0 else 24.0
        except ValueError:
            return 24.0
    try:
        return float(rate_str)
    except ValueError:
        return 24.0


def _extract_bps(stream: dict[str, Any]) -> int:
    br = stream.get("bit_rate")
    if br and str(br).isdigit():
        return int(br)
    tags = stream.get("tags") or {}
    for k, v in tags.items():
        if k.upper() == "BPS" or k.upper().startswith("BPS-"):
            try:
                return int(v)
            except (TypeError, ValueError):
                pass
    return 0


def _extract_stream_bytes(stream: dict[str, Any], duration_sec: float, bitrate_bps: int, codec: str, channels: int) -> int:
    tags = stream.get("tags") or {}
    for k, v in tags.items():
        if k.upper() == "NUMBER_OF_BYTES" or k.upper().startswith("NUMBER_OF_BYTES-"):
            try:
                return int(v)
            except (TypeError, ValueError):
                pass
    if bitrate_bps > 0 and duration_sec > 0:
        return int((bitrate_bps / 8.0) * duration_sec)
    # Reasonable fallback estimate by codec when container lacks BPS metadata
    fallback_kbps = {
        "truehd": 3200,
        "dts": 1509,
        "dca": 1509,
        "flac": 1800,
        "pcm_s24le": 2304 * max(1, channels // 2),
        "pcm_s16le": 1536 * max(1, channels // 2),
        "eac3": 640 if channels > 2 else 256,
        "ac3": 448 if channels > 2 else 192,
        "aac": 256 if channels > 2 else 160,
        "opus": 256 if channels > 2 else 128,
        "mp3": 192,
    }.get(codec.lower(), 384 if channels > 2 else 160)
    return int((fallback_kbps * 1000 / 8.0) * max(1.0, duration_sec))


def _infer_bit_depth(stream: dict[str, Any]) -> int:
    bpc = stream.get("bits_per_raw_sample")
    if bpc and str(bpc).isdigit():
        return int(bpc)
    pix = (stream.get("pix_fmt") or "").lower()
    if "12" in pix:
        return 12
    if "10" in pix or "p010" in pix:
        return 10
    return 8


def probe_media(path: str | Path) -> MediaInfo:
    p = Path(path).expanduser().resolve()
    if not p.is_file():
        raise FileNotFoundError(f"File not found: {p}")

    cmd = [
        "ffprobe",
        "-v",
        "quiet",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        "-show_chapters",
        str(p),
    ]
    res = subprocess.run(cmd, capture_output=True, text=True, timeout=30, check=False)
    if res.returncode != 0 or not res.stdout.strip():
        raise RuntimeError(f"ffprobe failed for {p.name}: {res.stderr.strip() or 'unreadable file'}")

    data = json.loads(res.stdout)
    fmt = data.get("format") or {}
    streams = data.get("streams") or []
    raw_chapters = data.get("chapters") or []

    size_bytes = int(fmt.get("size") or os.path.getsize(p))
    duration_sec = float(fmt.get("duration") or 0.0)
    bitrate_bps = int(fmt.get("bit_rate") or 0)
    if bitrate_bps == 0 and duration_sec > 0:
        bitrate_bps = int((size_bytes * 8) / duration_sec)

    video: VideoStreamInfo | None = None
    audio_streams: list[AudioStreamInfo] = []
    subtitle_streams: list[SubtitleStreamInfo] = []
    has_cover_art = False

    audio_order = 0
    sub_order = 0

    for s in streams:
        ctype = s.get("codec_type", "")
        disp = s.get("disposition") or {}
        tags = s.get("tags") or {}
        codec = (s.get("codec_name") or "unknown").lower()

        if ctype == "video":
            if disp.get("attached_pic"):
                has_cover_art = True
                continue
            if video is None:
                v_bps = _extract_bps(s)
                transfer = (s.get("color_transfer") or "").lower()
                primaries = (s.get("color_primaries") or "").lower()
                field_order = (s.get("field_order") or "progressive").lower()
                is_hdr = transfer in ("smpte2084", "arib-std-b67") or primaries == "bt2020"
                is_interlaced = field_order not in ("progressive", "unknown", "")
                fps = _parse_fps(s.get("avg_frame_rate") or s.get("r_frame_rate") or "24/1")
                if fps <= 0 or fps > 240:
                    fps = _parse_fps(s.get("r_frame_rate") or "24/1")
                video = VideoStreamInfo(
                    index=int(s["index"]),
                    codec=codec,
                    codec_long=s.get("codec_long_name") or codec,
                    profile=s.get("profile") or "",
                    width=int(s.get("width") or 0),
                    height=int(s.get("height") or 0),
                    fps=round(fps, 3),
                    pix_fmt=s.get("pix_fmt") or "",
                    bit_depth=_infer_bit_depth(s),
                    bitrate_bps=v_bps,
                    color_space=s.get("color_space") or "",
                    color_transfer=transfer,
                    color_primaries=primaries,
                    is_hdr=is_hdr,
                    is_interlaced=is_interlaced,
                )
        elif ctype == "audio":
            lang_raw = tags.get("language") or tags.get("LANGUAGE") or ""
            lang = normalize_lang(lang_raw)
            title = tags.get("title") or tags.get("TITLE") or ""
            channels = int(s.get("channels") or 2)
            a_bps = _extract_bps(s)
            est_bytes = _extract_stream_bytes(s, duration_sec, a_bps, codec, channels)
            if a_bps == 0 and duration_sec > 0:
                a_bps = int((est_bytes * 8) / duration_sec)
            is_huge = codec in LOSSLESS_OR_HUGE_AUDIO_CODECS or (a_bps >= 448_000)
            audio_streams.append(
                AudioStreamInfo(
                    index=int(s["index"]),
                    stream_order=audio_order,
                    codec=codec,
                    codec_long=s.get("codec_long_name") or codec,
                    language=lang,
                    language_raw=lang_raw,
                    title=title,
                    channels=channels,
                    channel_layout=s.get("channel_layout") or (f"{channels}ch"),
                    sample_rate=int(s.get("sample_rate") or 48000),
                    bitrate_bps=a_bps,
                    estimated_bytes=est_bytes,
                    is_default=bool(disp.get("default")),
                    is_forced=bool(disp.get("forced")),
                    is_lossless_or_huge=is_huge,
                )
            )
            audio_order += 1
        elif ctype == "subtitle":
            lang_raw = tags.get("language") or tags.get("LANGUAGE") or ""
            lang = normalize_lang(lang_raw)
            title = tags.get("title") or tags.get("TITLE") or ""
            is_bitmap = codec in BITMAP_SUBTITLE_CODECS
            subtitle_streams.append(
                SubtitleStreamInfo(
                    index=int(s["index"]),
                    stream_order=sub_order,
                    codec=codec,
                    codec_long=s.get("codec_long_name") or codec,
                    language=lang,
                    language_raw=lang_raw,
                    title=title,
                    is_bitmap=is_bitmap,
                    is_default=bool(disp.get("default")),
                    is_forced=bool(disp.get("forced")),
                )
            )
            sub_order += 1

    # If video stream lacked its own bitrate, derive it by subtracting audio bitrates
    if video is not None and video.bitrate_bps == 0 and bitrate_bps > 0:
        audio_total_bps = sum(a.bitrate_bps for a in audio_streams)
        video.bitrate_bps = max(100_000, bitrate_bps - audio_total_bps)

    chapters: list[ChapterInfo] = []
    for idx, ch in enumerate(raw_chapters):
        ctags = ch.get("tags") or {}
        chapters.append(
            ChapterInfo(
                id=idx + 1,
                start_sec=float(ch.get("start_time") or 0.0),
                end_sec=float(ch.get("end_time") or 0.0),
                title=ctags.get("title") or f"Chapter {idx + 1}",
            )
        )

    return MediaInfo(
        path=str(p),
        file_name=p.name,
        dir_name=str(p.parent),
        size_bytes=size_bytes,
        duration_sec=duration_sec,
        bitrate_bps=bitrate_bps,
        format_name=fmt.get("format_name") or "",
        video=video,
        audio_streams=audio_streams,
        subtitle_streams=subtitle_streams,
        chapters=chapters,
        has_cover_art=has_cover_art,
    )


def scan_video_files(directory: str | Path) -> list[str]:
    root = Path(directory).expanduser().resolve()
    found: list[str] = []
    for p in sorted(root.rglob("*")):
        if p.is_file() and p.suffix.lower() in VIDEO_EXTENSIONS:
            found.append(str(p))
    return found
