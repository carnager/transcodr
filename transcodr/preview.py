from __future__ import annotations

import hashlib
import os
import re
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Callable, Optional

from .models import (
    CropRect,
    EncodingConfig,
    MediaInfo,
    PreviewCompareResult,
    QuickOverrides,
    SystemCapabilities,
)
from .planner import RES_HEIGHT_MAP, apply_quick_overrides

PREVIEW_CACHE_DIR = Path(tempfile.gettempdir()) / "transcodr_previews"
PREVIEW_CACHE_DIR.mkdir(parents=True, exist_ok=True)


def extract_frame(media_path: str, timestamp_sec: float, max_width: int = 1280) -> str:
    """Fast keyframe-seek frame extraction to JPEG for instant timeline scrubbing."""
    key = hashlib.sha1(f"{media_path}|{timestamp_sec:.2f}|{max_width}".encode()).hexdigest()[:16]
    out_path = PREVIEW_CACHE_DIR / f"frame_{key}.jpg"
    if out_path.exists() and out_path.stat().st_size > 0:
        return str(out_path)

    cmd = [
        "ffmpeg",
        "-hide_banner",
        "-y",
        "-ss",
        f"{max(0.0, timestamp_sec):.3f}",
        "-i",
        media_path,
        "-frames:v",
        "1",
        "-vf",
        f"scale='min({max_width},iw)':-2",
        "-q:v",
        "3",
        str(out_path),
    ]
    res = subprocess.run(cmd, capture_output=True, timeout=15, check=False)
    if res.returncode != 0 or not out_path.exists():
        raise RuntimeError("Could not extract preview frame.")
    return str(out_path)


def extract_filmstrip(media: MediaInfo, count: int = 10) -> list[tuple[float, str]]:
    """Generate small filmstrip thumbnails distributed across the video timeline."""
    dur = max(1.0, media.duration_sec)
    thumbs: list[tuple[float, str]] = []
    for i in range(count):
        ts = dur * ((i + 0.5) / count)
        try:
            path = extract_frame(media.path, ts, max_width=220)
            thumbs.append((ts, path))
        except Exception:
            continue
    return thumbs


def run_compare_preview(
    media: MediaInfo,
    config: EncodingConfig,
    quick: QuickOverrides,
    caps: SystemCapabilities,
    timestamp_sec: float,
    detected_crop: Optional[CropRect] = None,
    duration_sec: float = 4.0,
    progress_cb: Optional[Callable[[str], None]] = None,
) -> PreviewCompareResult:
    """
    Encode a short real snippet at `timestamp_sec` with exact active settings,
    capture aligned Before/After frames, compute VMAF/SSIM, and project final file size.
    """
    if not media.video:
        raise RuntimeError("No video stream to preview.")

    t0 = time.monotonic()
    eff_video, _ = apply_quick_overrides(config, quick, caps)
    run_id = hashlib.sha1(f"{media.path}|{timestamp_sec:.2f}|{time.time()}".encode()).hexdigest()[:12]
    work = PREVIEW_CACHE_DIR / f"cmp_{run_id}"
    work.mkdir(parents=True, exist_ok=True)

    clip_dur = min(duration_sec, max(1.0, media.duration_sec - timestamp_sec - 0.2))
    start_ts = max(0.0, min(timestamp_sec, max(0.0, media.duration_sec - clip_dur)))

    # Effective crop
    eff_crop: Optional[CropRect] = None
    if config.filters.crop is not None:
        eff_crop = config.filters.crop
    elif config.filters.auto_crop and detected_crop is not None:
        eff_crop = detected_crop

    if progress_cb:
        progress_cb(f"Extracting {clip_dur:.0f}s reference snippet at {start_ts:.1f}s...")

    # Create a frame-accurate reference clip (fast lossless/high-quality intermediate for aligned VMAF + original frame)
    ref_clip = work / "reference.mkv"
    ref_vf: list[str] = []
    if config.filters.deinterlace == "bwdif" or (config.filters.deinterlace == "auto" and media.video.is_interlaced):
        ref_vf.append("bwdif=mode=send_frame:parity=auto:deint=all")
    if eff_crop is not None and eff_video.codec != "copy":
        ref_vf.append(f"crop={eff_crop.w}:{eff_crop.h}:{eff_crop.x}:{eff_crop.y}")

    ref_cmd = [
        "ffmpeg",
        "-hide_banner",
        "-y",
        "-ss",
        f"{start_ts:.3f}",
        "-i",
        media.path,
        "-t",
        f"{clip_dur:.3f}",
        "-map",
        f"0:{media.video.index}",
        "-an",
        "-sn",
    ]
    if ref_vf:
        ref_cmd.extend(["-vf", ",".join(ref_vf)])
    ref_cmd.extend(["-c:v", "libx264", "-preset", "ultrafast", "-crf", "8", "-pix_fmt", "yuv420p", str(ref_clip)])
    res = subprocess.run(ref_cmd, capture_output=True, text=True, timeout=60, check=False)
    if res.returncode != 0 or not ref_clip.exists():
        raise RuntimeError(f"Reference snippet failed: {res.stderr[-300:]}")

    # Encode preview clip using the actual active settings
    encoded_clip = work / "encoded.mp4"
    enc_ext = "mkv" if eff_video.codec in ("libsvtav1",) else "mp4"
    encoded_clip = work / f"encoded.{enc_ext}"

    if progress_cb:
        progress_cb(f"Encoding {clip_dur:.0f}s test clip with {eff_video.codec} (CRF {eff_video.crf})...")

    enc_cmd: list[str] = ["ffmpeg", "-hide_banner", "-y"]
    use_vaapi = "vaapi" in eff_video.codec
    if use_vaapi and caps.vaapi_device:
        enc_cmd.extend(["-vaapi_device", caps.vaapi_device])

    enc_cmd.extend(["-ss", f"{start_ts:.3f}", "-i", media.path, "-t", f"{clip_dur:.3f}", "-map", f"0:{media.video.index}", "-an", "-sn"])

    if eff_video.codec == "copy":
        enc_cmd.extend(["-c:v", "copy", str(encoded_clip)])
    else:
        vf_parts: list[str] = list(ref_vf)
        cap_h = RES_HEIGHT_MAP.get(eff_video.resolution_cap)
        src_active_h = eff_crop.h if eff_crop else media.video.height
        if cap_h and src_active_h > cap_h:
            vf_parts.append(f"scale=-2:{cap_h}:flags=lanczos")
        if config.filters.denoise == "light":
            vf_parts.append("hqdn3d=1.5:1.5:4:4")
        elif config.filters.denoise == "medium":
            vf_parts.append("hqdn3d=3:2:6:4")
        if media.video.is_hdr and eff_video.hdr_mode == "tonemap_sdr":
            vf_parts.append(
                "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,"
                "tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
            )
        if use_vaapi:
            pix_va = "p010" if (eff_video.ten_bit and eff_video.codec == "hevc_vaapi") else "nv12"
            vf_parts.append(f"format={pix_va},hwupload")

        if vf_parts:
            enc_cmd.extend(["-vf", ",".join(vf_parts)])
        if eff_video.fps != "source":
            enc_cmd.extend(["-r", eff_video.fps])

        enc_cmd.extend(["-c:v", eff_video.codec])
        if not use_vaapi:
            if eff_video.ten_bit and eff_video.codec in ("libx265", "libsvtav1"):
                enc_cmd.extend(["-pix_fmt", "yuv420p10le"])
            else:
                enc_cmd.extend(["-pix_fmt", "yuv420p"])

        if eff_video.rate_control == "crf":
            if use_vaapi:
                enc_cmd.extend(["-rc_mode", "CQP", "-qp", str(eff_video.crf)])
            elif "nvenc" in eff_video.codec:
                enc_cmd.extend(["-rc", "vbr", "-cq", str(eff_video.crf), "-b:v", "0"])
            else:
                enc_cmd.extend(["-crf", str(eff_video.crf)])
                if eff_video.codec == "libsvtav1":
                    enc_cmd.extend(["-b:v", "0"])
        elif eff_video.rate_control == "bitrate":
            enc_cmd.extend(["-b:v", f"{eff_video.bitrate_kbps}k"])
        elif eff_video.rate_control == "target_size":
            est_kbps = max(250, int((eff_video.target_size_mb * 1024 * 8 * 0.9) / max(1.0, media.duration_sec)))
            enc_cmd.extend(["-b:v", f"{est_kbps}k"])

        if eff_video.codec == "libsvtav1":
            enc_cmd.extend(["-preset", str(eff_video.encoder_preset or "6")])
        elif eff_video.codec in ("libx265", "libx264"):
            enc_cmd.extend(["-preset", str(eff_video.encoder_preset or "medium")])

        enc_cmd.append(str(encoded_clip))

    res_enc = subprocess.run(enc_cmd, capture_output=True, text=True, timeout=180, check=False)
    if res_enc.returncode != 0 or not encoded_clip.exists():
        raise RuntimeError(f"Preview encode failed: {res_enc.stderr[-350:]}")

    encode_ms = int((time.monotonic() - t0) * 1000)

    # Extract midpoint aligned Before / After PNG frames
    if progress_cb:
        progress_cb("Capturing aligned Before / After frames...")

    mid_t = clip_dur * 0.5
    orig_frame = work / "before.png"
    enc_frame = work / "after.png"

    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-y", "-ss", f"{mid_t:.3f}", "-i", str(ref_clip),
            "-frames:v", "1", "-vf", "scale='min(1600,iw)':-2", str(orig_frame),
        ],
        capture_output=True,
        timeout=20,
        check=False,
    )
    # Match exact pixel dimensions of before.png so split-slider aligns pixel-for-pixel even when downscaling!
    from PIL import Image
    bw, bh = 1280, 720
    if orig_frame.exists():
        with Image.open(orig_frame) as im:
            bw, bh = im.size
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-y", "-ss", f"{mid_t:.3f}", "-i", str(encoded_clip),
            "-frames:v", "1", "-vf", f"scale={bw}:{bh}:flags=bicubic", str(enc_frame),
        ],
        capture_output=True,
        timeout=20,
        check=False,
    )

    # Compute VMAF & SSIM (scaled to match reference resolution if downscaled)
    vmaf_score: Optional[float] = None
    ssim_score: Optional[float] = None

    if eff_video.codec == "copy":
        vmaf_score = 100.0
        ssim_score = 1.0
    else:
        if progress_cb:
            progress_cb("Measuring visual quality (VMAF / SSIM)...")
        if caps.has_libvmaf:
            vmaf_cmd = [
                "ffmpeg", "-hide_banner",
                "-i", str(encoded_clip),
                "-i", str(ref_clip),
                "-lavfi",
                "[0:v][1:v]scale2ref=flags=bicubic[dist][ref];[dist][ref]libvmaf=n_subsample=3",
                "-f", "null", "-",
            ]
            vr = subprocess.run(vmaf_cmd, capture_output=True, text=True, timeout=60, check=False)
            m_vmaf = re.search(r"VMAF score:\s*([0-9.]+)", vr.stderr)
            if m_vmaf:
                vmaf_score = round(float(m_vmaf.group(1)), 2)

        ssim_cmd = [
            "ffmpeg", "-hide_banner",
            "-i", str(encoded_clip),
            "-i", str(ref_clip),
            "-lavfi",
            "[0:v][1:v]scale2ref=flags=bicubic[dist][ref];[dist][ref]ssim",
            "-f", "null", "-",
        ]
        sr = subprocess.run(ssim_cmd, capture_output=True, text=True, timeout=45, check=False)
        m_ssim = re.search(r"All:([0-9.]+)", sr.stderr)
        if m_ssim:
            ssim_score = round(float(m_ssim.group(1)), 4)

    # Also build a quick browser/QtMultimedia-friendly playable H.264/MP4 wrapper if needed (keep encoded_clip direct if MP4)
    sample_enc_bytes = encoded_clip.stat().st_size
    v_bps_src = media.video.bitrate_bps or media.bitrate_bps
    sample_orig_bytes = max(1, int((v_bps_src / 8.0) * clip_dur))

    # Project full file size (scaled video + kept audio estimate)
    video_ratio = sample_enc_bytes / max(1, sample_orig_bytes)
    src_video_total = int((v_bps_src / 8.0) * max(1.0, media.duration_sec))
    src_audio_total = max(0, media.size_bytes - src_video_total)
    proj_video = int(src_video_total * video_ratio)
    proj_total = max(1, proj_video + int(src_audio_total * 0.65))
    proj_savings_pct = round(((media.size_bytes - proj_total) / max(1, media.size_bytes)) * 100.0, 1)

    return PreviewCompareResult(
        timestamp_sec=start_ts,
        duration_sec=clip_dur,
        original_frame_path=str(orig_frame),
        encoded_frame_path=str(enc_frame),
        preview_clip_path=str(encoded_clip),
        sample_original_bytes=sample_orig_bytes,
        sample_encoded_bytes=sample_enc_bytes,
        projected_total_bytes=proj_total,
        projected_savings_pct=proj_savings_pct,
        vmaf_score=vmaf_score,
        ssim_score=ssim_score,
        encode_duration_ms=encode_ms,
    )
