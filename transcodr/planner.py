from __future__ import annotations

import copy
import shlex
from pathlib import Path
from typing import Optional

from .models import (
    AudioTrackOverride,
    CropRect,
    EncodingConfig,
    ExecutionPlan,
    MediaInfo,
    QuickOverrides,
    ResolvedAudioTrack,
    ResolvedSubtitleTrack,
    SubtitleStreamInfo,
    SubtitleTrackOverride,
    SystemCapabilities,
    VideoSettings,
    normalize_lang,
)

RES_HEIGHT_MAP = {
    "2160p": 2160,
    "1440p": 1440,
    "1080p": 1080,
    "720p": 720,
    "480p": 480,
}

CODEC_SHORT_NAME = {
    "copy": "copy",
    "libsvtav1": "av1",
    "libx265": "x265",
    "libx264": "x264",
    "hevc_vaapi": "hevc-vaapi",
    "h264_vaapi": "h264-vaapi",
    "av1_vaapi": "av1-vaapi",
    "hevc_nvenc": "hevc-nvenc",
    "h264_nvenc": "h264-nvenc",
}


def apply_quick_overrides(
    config: EncodingConfig,
    quick: QuickOverrides,
    caps: SystemCapabilities,
) -> tuple[VideoSettings, str]:
    """Return effective (VideoSettings, container) after layering on-the-fly quick overrides."""
    v = copy.deepcopy(config.video)
    container = quick.container or config.output.container

    if quick.resolution_cap is not None:
        v.resolution_cap = quick.resolution_cap

    if quick.use_hardware is True and v.codec != "copy":
        if v.codec in ("libx265", "libsvtav1") and caps.encoders.get("hevc_vaapi"):
            v.codec = "hevc_vaapi"
        elif v.codec == "libx264" and caps.encoders.get("h264_vaapi"):
            v.codec = "h264_vaapi"
        elif caps.encoders.get("hevc_vaapi"):
            v.codec = "hevc_vaapi"
        elif caps.encoders.get("h264_vaapi"):
            v.codec = "h264_vaapi"
    elif quick.use_hardware is False and v.codec in ("hevc_vaapi", "h264_vaapi", "av1_vaapi", "hevc_nvenc", "h264_nvenc"):
        if "hevc" in v.codec:
            v.codec = "libx265"
        elif "av1" in v.codec:
            v.codec = "libsvtav1"
        else:
            v.codec = "libx264"

    if quick.speed_quality is not None and v.codec != "copy":
        tier = quick.speed_quality
        if v.codec == "libsvtav1":
            presets = {"fast": ("9", 29), "balanced": ("6", 26), "quality": ("4", 23), "archival": ("3", 20)}
            v.encoder_preset, v.crf = presets[tier]
        elif v.codec == "libx265":
            presets = {"fast": ("fast", 23), "balanced": ("medium", 21), "quality": ("slow", 19), "archival": ("slower", 17)}
            v.encoder_preset, v.crf = presets[tier]
        elif v.codec == "libx264":
            presets = {"fast": ("veryfast", 22), "balanced": ("medium", 20), "quality": ("slow", 18), "archival": ("veryslow", 16)}
            v.encoder_preset, v.crf = presets[tier]
        elif "vaapi" in v.codec:
            qps = {"fast": 27, "balanced": 24, "quality": 21, "archival": 18}
            v.crf = qps[tier]

    return v, container


def resolve_audio_tracks(
    media: MediaInfo,
    config: EncodingConfig,
    container: str,
    overrides: dict[int, AudioTrackOverride],
) -> list[ResolvedAudioTrack]:
    rules = config.audio
    keep_langs = {normalize_lang(l) for l in rules.keep_languages if l.strip()}
    huge_codecs = {c.lower() for c in rules.huge_codecs}

    matched_indices = {
        a.index for a in media.audio_streams if not keep_langs or a.language in keep_langs
    }
    if not matched_indices and rules.keep_und_if_none_matched:
        matched_indices = {a.index for a in media.audio_streams}

    resolved: list[ResolvedAudioTrack] = []
    first_kept = True

    for a in media.audio_streams:
        if a.index in overrides:
            ov = copy.deepcopy(overrides[a.index])
            reason = "Manual override"
        else:
            keep = a.index in matched_indices
            if not keep:
                ov = AudioTrackOverride(
                    stream_index=a.index,
                    keep=False,
                    codec="copy",
                    bitrate_kbps=rules.stereo_bitrate_kbps,
                    channels="source",
                    is_default=False,
                    title=a.title,
                )
                reason = f"Filtered out ({a.language.upper()} not in keep list)"
            else:
                is_huge = (
                    a.codec.lower() in huge_codecs
                    or (a.bitrate_bps >= rules.huge_bitrate_threshold_kbps * 1000)
                )
                need_transcode = False
                reason = "Compact — stream copy"
                if rules.policy == "transcode_all":
                    need_transcode = True
                    reason = f"Policy: transcode all → {rules.transcode_codec}"
                elif rules.policy == "smart_compact" and is_huge:
                    need_transcode = True
                    reason = f"Huge {a.codec.upper()} ({a.bitrate_bps // 1000} kbps) → {rules.transcode_codec}"
                elif container == "mp4" and a.codec.lower() in ("dts", "dca", "truehd", "flac", "pcm_s16le", "pcm_s24le", "vorbis"):
                    need_transcode = True
                    reason = f"{a.codec.upper()} incompatible with MP4 → AAC"
                elif container == "webm" and a.codec.lower() not in ("opus", "vorbis"):
                    need_transcode = True
                    reason = f"WebM requires Opus/Vorbis → libopus"

                target_codec = rules.transcode_codec
                if container == "mp4" and target_codec == "libopus":
                    target_codec = "aac"
                elif container == "webm":
                    target_codec = "libopus"

                downmix = rules.downmix_surround_to_stereo and a.channels > 2
                ch_setting = "2" if downmix else "source"
                eff_channels = 2 if downmix else a.channels
                br_kbps = rules.stereo_bitrate_kbps if eff_channels <= 2 else rules.surround_bitrate_kbps

                ov = AudioTrackOverride(
                    stream_index=a.index,
                    keep=True,
                    codec=target_codec if need_transcode else "copy",
                    bitrate_kbps=br_kbps,
                    channels=ch_setting,
                    is_default=first_kept,
                    title=a.title,
                )
                first_kept = False

        if not ov.keep:
            est_bytes = 0
        elif ov.codec == "copy":
            est_bytes = a.estimated_bytes
        else:
            est_bytes = int((ov.bitrate_kbps * 1000 / 8.0) * max(1.0, media.duration_sec))

        resolved.append(ResolvedAudioTrack(source=a, override=ov, reason=reason, estimated_bytes=est_bytes))

    return resolved


def resolve_subtitle_tracks(
    media: MediaInfo,
    config: EncodingConfig,
    container: str,
    overrides: dict[int, SubtitleTrackOverride],
) -> list[ResolvedSubtitleTrack]:
    rules = config.subtitles
    keep_langs = {normalize_lang(l) for l in rules.keep_languages if l.strip()}
    resolved: list[ResolvedSubtitleTrack] = []

    for s in media.subtitle_streams:
        if s.index in overrides:
            ov = copy.deepcopy(overrides[s.index])
            reason = "Manual override"
        else:
            lang_match = (not keep_langs) or (s.language in keep_langs) or (
                rules.keep_forced_any_language and s.is_forced
            )
            if rules.policy == "drop_all" or not lang_match or container == "webm":
                action = "drop"
                reason = "Dropped by policy" if rules.policy == "drop_all" else (
                    "WebM does not mux subs cleanly" if container == "webm" else f"Filtered ({s.language.upper()})"
                )
            elif rules.policy == "copy_all":
                if container == "mp4" and s.is_bitmap:
                    action = "ocr_srt" if rules.ocr_bitmap_to_srt else "drop"
                    reason = "MP4 cannot copy bitmap subs → OCR"
                else:
                    action = "copy"
                    reason = "Stream copy"
            else:  # smart_text
                if s.is_bitmap:
                    if rules.ocr_bitmap_to_srt:
                        action = "ocr_srt"
                        reason = f"Bitmap {s.codec.upper()} → {rules.ocr_engine.upper()} Vision OCR (SRT)"
                    elif container == "mp4":
                        action = "drop"
                        reason = "Bitmap sub unsupported in MP4"
                    else:
                        action = "copy"
                        reason = "Keep original bitmap subtitle"
                else:
                    if rules.convert_text_to_srt and s.codec not in ("subrip", "srt"):
                        action = "convert_srt"
                        reason = f"Text {s.codec.upper()} → clean SRT"
                    elif container == "mp4":
                        action = "convert_srt"
                        reason = "Convert text sub → MP4 mov_text"
                    else:
                        action = "copy"
                        reason = "Already text SRT — copy"

            ov = SubtitleTrackOverride(
                stream_index=s.index,
                action=action,
                is_default=s.is_default and action != "drop",
                is_forced=s.is_forced,
                title=s.title,
            )

        resolved.append(ResolvedSubtitleTrack(source=s, override=ov, reason=reason))

    return resolved


def compute_output_path(
    media: MediaInfo,
    config: EncodingConfig,
    effective_video: VideoSettings,
    container: str,
) -> str:
    src = Path(media.path)
    out_dir = Path(config.output.output_dir).expanduser() if config.output.output_dir.strip() else src.parent

    if media.video:
        cap_h = RES_HEIGHT_MAP.get(effective_video.resolution_cap, media.video.height)
        out_h = min(media.video.height, cap_h)
        res_tag = f"{out_h}p"
    else:
        res_tag = "audio"

    codec_tag = CODEC_SHORT_NAME.get(effective_video.codec, effective_video.codec)
    template = (config.output.filename_template or "{name}.{res}.{codec}").strip()
    stem = (
        template.replace("{name}", src.stem)
        .replace("{res}", res_tag)
        .replace("{codec}", codec_tag)
        .replace("{container}", container)
    )
    candidate = out_dir / f"{stem}.{container}"

    # Never overwrite the input file in-place!
    if candidate.resolve() == src.resolve():
        candidate = out_dir / f"{src.stem}.transcoded.{container}"

    if not config.output.overwrite_existing and candidate.exists():
        n = 2
        while candidate.exists():
            candidate = out_dir / f"{stem}_{n}.{container}"
            n += 1

    return str(candidate)


def _estimate_video_output_bytes(
    media: MediaInfo,
    effective_video: VideoSettings,
    duration_sec: float,
    audio_total_bytes: int,
) -> int:
    v = media.video
    if v is None:
        return 0
    if effective_video.codec == "copy":
        v_bps = v.bitrate_bps or max(100_000, media.bitrate_bps - sum(a.bitrate_bps for a in media.audio_streams))
        return int((v_bps / 8.0) * duration_sec)
    if effective_video.rate_control == "bitrate":
        return int((effective_video.bitrate_kbps * 1000 / 8.0) * duration_sec)
    if effective_video.rate_control == "target_size":
        target_total = effective_video.target_size_mb * 1024 * 1024
        return max(100_000, int(target_total * 0.97) - audio_total_bytes)

    # CRF estimate based on resolution, codec, and CRF
    cap_h = RES_HEIGHT_MAP.get(effective_video.resolution_cap, v.height)
    out_h = min(v.height, cap_h) if v.height > 0 else 1080
    out_w = int(round((v.width / max(1, v.height)) * out_h)) if v.width > 0 else 1920
    fps = max(1.0, v.fps or 24.0)

    # Baseline BPP at reference CRF
    codec = effective_video.codec
    if codec == "libsvtav1":
        base_bpp, ref_crf = 0.036, 26
    elif codec == "libx265":
        base_bpp, ref_crf = 0.046, 21
    elif "vaapi" in codec or "nvenc" in codec:
        base_bpp, ref_crf = 0.060, 23
    else:
        base_bpp, ref_crf = 0.074, 20

    # Each ~6 CRF steps roughly halves/doubles bitrate
    crf_factor = 2.0 ** ((ref_crf - effective_video.crf) / 6.0)
    est_bps = base_bpp * crf_factor * out_w * out_h * fps
    src_v_bps = v.bitrate_bps or media.bitrate_bps
    if src_v_bps > 0:
        est_bps = min(est_bps, src_v_bps * 1.15)
    est_bps = max(220_000, est_bps)
    return int((est_bps / 8.0) * duration_sec)


def build_execution_plan(
    media: MediaInfo,
    config: EncodingConfig,
    quick: QuickOverrides,
    audio_overrides: dict[int, AudioTrackOverride],
    subtitle_overrides: dict[int, SubtitleTrackOverride],
    caps: SystemCapabilities,
    detected_crop: Optional[CropRect] = None,
    ocr_srt_files: Optional[dict[int, str]] = None,
    override_output_path: Optional[str] = None,
) -> ExecutionPlan:
    effective_video, container = apply_quick_overrides(config, quick, caps)
    warnings: list[str] = []

    if effective_video.codec != "copy" and not caps.encoders.get(effective_video.codec, True):
        warnings.append(f"Encoder '{effective_video.codec}' not available; falling back to libx265.")
        effective_video.codec = "libx265" if caps.encoders.get("libx265") else "libx264"

    # Effective trim duration
    trim_start = config.filters.trim_start_sec
    trim_end = config.filters.trim_end_sec
    eff_dur = media.duration_sec
    if trim_start is not None or trim_end is not None:
        s0 = max(0.0, trim_start or 0.0)
        s1 = min(media.duration_sec, trim_end) if trim_end is not None else media.duration_sec
        eff_dur = max(1.0, s1 - s0)

    # Effective crop
    effective_crop: Optional[CropRect] = None
    if config.filters.crop is not None:
        effective_crop = config.filters.crop
    elif config.filters.auto_crop and detected_crop is not None:
        effective_crop = detected_crop

    if effective_video.codec == "copy" and (
        effective_crop is not None
        or (media.video and RES_HEIGHT_MAP.get(effective_video.resolution_cap, media.video.height) < media.video.height)
    ):
        warnings.append("Video is set to Copy — crop/scale filters are skipped unless re-encoding.")
        effective_crop = None

    audio_tracks = resolve_audio_tracks(media, config, container, audio_overrides)
    subtitle_tracks = resolve_subtitle_tracks(media, config, container, subtitle_overrides)

    ocr_tracks: list[SubtitleStreamInfo] = [
        rt.source for rt in subtitle_tracks if rt.override.action == "ocr_srt"
    ]
    ocr_map = ocr_srt_files or {}

    output_path = override_output_path or compute_output_path(media, config, effective_video, container)
    audio_total_bytes = sum(t.estimated_bytes for t in audio_tracks)
    est_video_bytes = _estimate_video_output_bytes(media, effective_video, eff_dur, audio_total_bytes)
    est_total_bytes = int((est_video_bytes + audio_total_bytes) * 1.015)

    # ---------------- Build FFmpeg command ----------------
    args: list[str] = ["ffmpeg", "-hide_banner", "-y" if config.output.overwrite_existing else "-n"]
    use_vaapi = "vaapi" in effective_video.codec
    if use_vaapi and caps.vaapi_device:
        args.extend(["-vaapi_device", caps.vaapi_device])

    if trim_start is not None and trim_start > 0.05:
        args.extend(["-ss", f"{trim_start:.3f}"])
    if trim_end is not None and (trim_start is None or trim_end > trim_start + 0.2):
        args.extend(["-to", f"{trim_end:.3f}"])

    args.extend(["-i", media.path])

    # Add OCR'd external SRT files as additional inputs (or placeholder paths for display preview)
    ocr_input_index: dict[int, int] = {}
    next_input_idx = 1
    for rt in subtitle_tracks:
        if rt.override.action == "ocr_srt":
            srt_path = ocr_map.get(rt.source.index) or f"<ocr_sub_{rt.source.index}_{rt.source.language}.srt>"
            args.extend(["-i", srt_path])
            ocr_input_index[rt.source.index] = next_input_idx
            next_input_idx += 1

    # Check if a subtitle is marked burn-in
    burn_sub: Optional[SubtitleStreamInfo] = None
    for rt in subtitle_tracks:
        if rt.override.action == "burn":
            burn_sub = rt.source
            break

    # Video mapping & filters
    if media.video is not None:
        v = media.video
        if effective_video.codec == "copy":
            args.extend(["-map", f"0:{v.index}", "-c:v", "copy"])
        else:
            vf_parts: list[str] = []

            if config.filters.deinterlace == "bwdif" or (
                config.filters.deinterlace == "auto" and v.is_interlaced
            ):
                vf_parts.append("bwdif=mode=send_frame:parity=auto:deint=all")

            if effective_crop is not None:
                vf_parts.append(
                    f"crop={effective_crop.w}:{effective_crop.h}:{effective_crop.x}:{effective_crop.y}"
                )

            cap_h = RES_HEIGHT_MAP.get(effective_video.resolution_cap)
            src_active_h = effective_crop.h if effective_crop else v.height
            if cap_h and src_active_h > cap_h:
                # Ensure even width/height (-2)
                vf_parts.append(f"scale=-2:{cap_h}:flags=lanczos")

            if config.filters.denoise == "light":
                vf_parts.append("hqdn3d=1.5:1.5:4:4")
            elif config.filters.denoise == "medium":
                vf_parts.append("hqdn3d=3:2:6:4")

            if v.is_hdr and effective_video.hdr_mode == "tonemap_sdr":
                vf_parts.append(
                    "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,"
                    "tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
                )

            if burn_sub is not None and not burn_sub.is_bitmap:
                # Escape path for libass subtitles filter
                escaped = media.path.replace("\\", "\\\\").replace(":", "\\:").replace("'", "\\'")
                vf_parts.append(f"subtitles='{escaped}':si={burn_sub.stream_order}")

            if use_vaapi:
                pix_va = "p010" if (effective_video.ten_bit and effective_video.codec == "hevc_vaapi") else "nv12"
                vf_parts.append(f"format={pix_va},hwupload")

            if burn_sub is not None and burn_sub.is_bitmap:
                # Overlay bitmap subtitle onto video before software/VAAPI chain
                pre_chain = ",".join(vf_parts) if vf_parts else "null"
                fc = f"[0:{v.index}][0:{burn_sub.index}]overlay=eof_action=pass[vburn];[vburn]{pre_chain}[vout]"
                args.extend(["-filter_complex", fc, "-map", "[vout]"])
            else:
                args.extend(["-map", f"0:{v.index}"])
                if vf_parts:
                    args.extend(["-vf", ",".join(vf_parts)])

            if effective_video.fps != "source":
                args.extend(["-r", effective_video.fps])

            args.extend(["-c:v", effective_video.codec])

            # Pixel format for software encoders
            if not use_vaapi:
                if effective_video.ten_bit and effective_video.codec in ("libx265", "libsvtav1"):
                    args.extend(["-pix_fmt", "yuv420p10le"])
                else:
                    args.extend(["-pix_fmt", "yuv420p"])

            # Rate control
            if effective_video.rate_control == "crf":
                if use_vaapi:
                    args.extend(["-rc_mode", "CQP", "-qp", str(effective_video.crf)])
                elif "nvenc" in effective_video.codec:
                    args.extend(["-rc", "vbr", "-cq", str(effective_video.crf), "-b:v", "0"])
                else:
                    args.extend(["-crf", str(effective_video.crf)])
                    if effective_video.codec == "libsvtav1":
                        args.extend(["-b:v", "0"])
            elif effective_video.rate_control == "bitrate":
                args.extend(["-b:v", f"{effective_video.bitrate_kbps}k"])
            elif effective_video.rate_control == "target_size":
                target_bytes = max(500_000, int(effective_video.target_size_mb * 1024 * 1024 * 0.96) - audio_total_bytes)
                target_kbps = max(200, int((target_bytes * 8) / max(1.0, eff_dur) / 1000))
                args.extend(["-b:v", f"{target_kbps}k", "-maxrate", f"{int(target_kbps * 1.4)}k", "-bufsize", f"{int(target_kbps * 2)}k"])

            # Encoder presets & tune
            if effective_video.codec == "libsvtav1":
                args.extend(["-preset", str(effective_video.encoder_preset or "6")])
                svt_params = ["tune=0"]
                if effective_video.tune == "grain":
                    svt_params.append("film-grain=8")
                args.extend(["-svtav1-params", ":".join(svt_params)])
            elif effective_video.codec in ("libx265", "libx264"):
                args.extend(["-preset", str(effective_video.encoder_preset or "medium")])
                if effective_video.tune != "none":
                    if effective_video.codec == "libx265" and effective_video.tune in ("grain", "animation"):
                        args.extend(["-tune", effective_video.tune])
                    elif effective_video.codec == "libx264":
                        args.extend(["-tune", effective_video.tune])

            # MP4 compatibility tag for HEVC
            if container == "mp4" and effective_video.codec in ("libx265", "hevc_vaapi", "hevc_nvenc"):
                args.extend(["-tag:v", "hvc1"])

    # Audio mapping
    out_a_idx = 0
    for rt in audio_tracks:
        if not rt.override.keep:
            continue
        args.extend(["-map", f"0:{rt.source.index}"])
        if rt.override.codec == "copy":
            args.extend([f"-c:a:{out_a_idx}", "copy"])
        else:
            args.extend([f"-c:a:{out_a_idx}", rt.override.codec])
            if rt.override.codec != "flac":
                args.extend([f"-b:a:{out_a_idx}", f"{rt.override.bitrate_kbps}k"])
            if rt.override.channels != "source":
                args.extend([f"-ac:a:{out_a_idx}", rt.override.channels])
            elif rt.override.codec == "libopus" and rt.source.channels == 6:
                # libopus 5.1 channel mapping fix for side/back layouts
                args.extend([f"-af:a:{out_a_idx}", "channelmap=channel_layout=5.1"])
        args.extend([f"-disposition:a:{out_a_idx}", "default" if rt.override.is_default else "0"])
        if rt.source.language and rt.source.language != "und":
            args.extend([f"-metadata:s:a:{out_a_idx}", f"language={rt.source.language}"])
        if rt.override.title:
            args.extend([f"-metadata:s:a:{out_a_idx}", f"title={rt.override.title}"])
        out_a_idx += 1

    # Subtitle mapping
    out_s_idx = 0
    for rt in subtitle_tracks:
        act = rt.override.action
        if act in ("drop", "burn"):
            continue
        if act == "ocr_srt":
            in_idx = ocr_input_index[rt.source.index]
            args.extend(["-map", f"{in_idx}:0"])
            sub_codec = "mov_text" if container == "mp4" else "srt"
            args.extend([f"-c:s:{out_s_idx}", sub_codec])
        elif act == "convert_srt":
            args.extend(["-map", f"0:{rt.source.index}"])
            sub_codec = "mov_text" if container == "mp4" else "srt"
            args.extend([f"-c:s:{out_s_idx}", sub_codec])
        else:  # copy
            args.extend(["-map", f"0:{rt.source.index}", f"-c:s:{out_s_idx}", "copy"])

        disps = []
        if rt.override.is_default:
            disps.append("default")
        if rt.override.is_forced:
            disps.append("forced")
        args.extend([f"-disposition:s:{out_s_idx}", "+".join(disps) if disps else "0"])
        if rt.source.language and rt.source.language != "und":
            args.extend([f"-metadata:s:s:{out_s_idx}", f"language={rt.source.language}"])
        title = rt.override.title or (f"{rt.source.title} (OCR)".strip() if act == "ocr_srt" and rt.source.title else "")
        if title:
            args.extend([f"-metadata:s:s:{out_s_idx}", f"title={title}"])
        out_s_idx += 1

    # Chapters & global metadata
    if config.output.keep_chapters:
        args.extend(["-map_chapters", "0"])
    else:
        args.extend(["-map_chapters", "-1"])

    if config.output.keep_metadata:
        args.extend(["-map_metadata", "0"])
    else:
        args.extend(["-map_metadata", "-1"])

    if container == "mp4":
        args.extend(["-movflags", "+faststart"])

    if config.output.extra_ffmpeg_args.strip():
        try:
            args.extend(shlex.split(config.output.extra_ffmpeg_args.strip()))
        except ValueError:
            warnings.append("Could not parse custom FFmpeg arguments (unmatched quote).")

    args.append(output_path)

    display_cmd = " ".join(shlex.quote(a) for a in args)
    return ExecutionPlan(
        output_path=output_path,
        effective_video=effective_video,
        effective_container=container,
        effective_crop=effective_crop,
        audio_tracks=audio_tracks,
        subtitle_tracks=subtitle_tracks,
        ocr_tracks=ocr_tracks,
        ffmpeg_args=args,
        ffmpeg_command_display=display_cmd,
        estimated_output_bytes=est_total_bytes,
        warnings=warnings,
    )
