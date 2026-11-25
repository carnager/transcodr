from __future__ import annotations

import os
import re
import shutil
import subprocess
from pathlib import Path

from .models import SystemCapabilities


def _run_quick(cmd: list[str], timeout: float = 4.0) -> str:
    try:
        res = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
        return (res.stdout or "") + "\n" + (res.stderr or "")
    except Exception:
        return ""


def detect_capabilities() -> SystemCapabilities:
    caps = SystemCapabilities()

    ver_out = _run_quick(["ffmpeg", "-version"])
    m = re.search(r"ffmpeg version\s+([^\s]+)", ver_out)
    caps.ffmpeg_version = m.group(1) if m else "unknown"

    enc_out = _run_quick(["ffmpeg", "-hide_banner", "-encoders"])
    wanted_encoders = [
        "libsvtav1",
        "libx265",
        "libx264",
        "hevc_vaapi",
        "h264_vaapi",
        "av1_vaapi",
        "hevc_nvenc",
        "h264_nvenc",
        "libopus",
        "aac",
        "ac3",
        "flac",
    ]
    for enc in wanted_encoders:
        caps.encoders[enc] = bool(re.search(rf"\s{re.escape(enc)}\s", enc_out))

    flt_out = _run_quick(["ffmpeg", "-hide_banner", "-filters"])
    caps.has_libvmaf = bool(re.search(r"\blibvmaf\b", flt_out))

    # Detect VAAPI render node & actual supported VAAPI encode profiles
    for dev in ("/dev/dri/renderD128", "/dev/dri/renderD129"):
        if os.path.exists(dev) and os.access(dev, os.R_OK | os.W_OK):
            caps.vaapi_device = dev
            break

    if caps.vaapi_device and shutil.which("vainfo"):
        va_out = _run_quick(["vainfo", "--display", "drm", "--device", caps.vaapi_device])
        if "VAEntrypointEncSlice" not in va_out and "VAEntrypointEncSliceLP" not in va_out:
            caps.encoders["hevc_vaapi"] = False
            caps.encoders["h264_vaapi"] = False
            caps.encoders["av1_vaapi"] = False
        else:
            has_hevc_enc = bool(re.search(r"VAProfileHEVC.*VAEntrypointEnc", va_out))
            has_h264_enc = bool(re.search(r"VAProfileH264.*VAEntrypointEnc", va_out))
            has_av1_enc = bool(re.search(r"VAProfileAV1.*VAEntrypointEnc", va_out))
            caps.encoders["hevc_vaapi"] = caps.encoders.get("hevc_vaapi", False) and has_hevc_enc
            caps.encoders["h264_vaapi"] = caps.encoders.get("h264_vaapi", False) and has_h264_enc
            caps.encoders["av1_vaapi"] = caps.encoders.get("av1_vaapi", False) and has_av1_enc
    elif not caps.vaapi_device:
        caps.encoders["hevc_vaapi"] = False
        caps.encoders["h264_vaapi"] = False
        caps.encoders["av1_vaapi"] = False

    has_nvidia = os.path.exists("/dev/nvidia0") or os.path.exists("/dev/nvidiactl")
    if not has_nvidia:
        caps.encoders["hevc_nvenc"] = False
        caps.encoders["h264_nvenc"] = False

    # GPU name (best effort)
    if shutil.which("lspci"):
        pci = _run_quick(["lspci"])
        for line in pci.splitlines():
            if any(k in line.lower() for k in ("vga compatible", "3d controller", "display controller")):
                clean = line.split(":", 2)[-1].strip()
                # Prefer discrete GPU if multiple
                if not caps.gpu_name or any(x in clean.lower() for x in ("rx ", "rtx", "gtx", "radeon rx", "arc ")):
                    caps.gpu_name = clean

    # Check CLI tools
    for tool in ("ffmpeg", "ffprobe", "mkvextract", "mkvmerge", "codex", "gemini", "claude", "tesseract"):
        caps.tools[tool] = shutil.which(tool) is not None

    try:
        import PIL  # noqa: F401
        caps.tools["pil"] = True
    except Exception:
        caps.tools["pil"] = False

    return caps
