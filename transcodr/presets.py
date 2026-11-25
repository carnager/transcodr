from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Optional

from .models import (
    AudioRules,
    EncodingConfig,
    EncodingPreset,
    FilterSettings,
    OutputSettings,
    SubtitleRules,
    VideoSettings,
)

CONFIG_DIR = Path.home() / ".config" / "transcodr"
PRESETS_FILE = CONFIG_DIR / "presets.json"


def builtin_presets() -> list[EncodingPreset]:
    """Curated built-in presets including the Smart Balanced DE/EN + AI Subs workflow."""
    return [
        EncodingPreset(
            id="smart-balanced-de-en",
            name="Smart Balanced (DE/EN + AI Subs)",
            description=(
                "Analyzes each file to pick the best speed/quality compromise (or skip video re-encode if already compact). "
                "Always keeps German & English, compresses huge audio (DTS/TrueHD/PCM/FLAC → Opus), "
                "and converts bitmap subtitles (PGS/VobSub) to clean text SRT via batched Codex Vision OCR."
            ),
            badge="SMART",
            is_built_in=True,
            smart_analyze_on_apply=True,
            config=EncodingConfig(
                video=VideoSettings(
                    codec="libx265",
                    rate_control="crf",
                    crf=21,
                    bitrate_kbps=4500,
                    target_size_mb=2000,
                    encoder_preset="medium",
                    resolution_cap="1080p",
                    ten_bit=True,
                    hdr_mode="preserve",
                    fps="source",
                    tune="none",
                ),
                audio=AudioRules(
                    keep_languages=["deu", "eng"],
                    keep_und_if_none_matched=True,
                    policy="smart_compact",
                    transcode_codec="libopus",
                    stereo_bitrate_kbps=160,
                    surround_bitrate_kbps=320,
                    huge_bitrate_threshold_kbps=448,
                    downmix_surround_to_stereo=False,
                ),
                subtitles=SubtitleRules(
                    keep_languages=["deu", "eng"],
                    keep_forced_any_language=False,
                    policy="smart_text",
                    convert_text_to_srt=True,
                    ocr_bitmap_to_srt=True,
                    ocr_engine="codex",
                    ocr_batch_size=20,
                    ocr_model="",
                    ocr_context_lines=3,
                    ocr_keep_original_on_fail=True,
                ),
                filters=FilterSettings(
                    auto_crop=True,
                    crop=None,
                    deinterlace="auto",
                    denoise="off",
                ),
                output=OutputSettings(
                    container="mkv",
                    output_dir="",
                    filename_template="{name}.{res}.{codec}",
                    keep_chapters=True,
                    keep_metadata=True,
                    overwrite_existing=False,
                ),
            ),
        ),
        EncodingPreset(
            id="fast-gpu-vaapi",
            name="Fast GPU Shrink (HEVC VAAPI)",
            description="Hardware-accelerated AMD/Intel VAAPI HEVC transcode for blazing-fast encodes with DE/EN tracks.",
            badge="GPU",
            is_built_in=True,
            smart_analyze_on_apply=False,
            config=EncodingConfig(
                video=VideoSettings(
                    codec="hevc_vaapi",
                    rate_control="crf",
                    crf=24,
                    bitrate_kbps=5500,
                    encoder_preset="medium",
                    resolution_cap="1080p",
                    ten_bit=False,
                    hdr_mode="preserve",
                    fps="source",
                ),
                audio=AudioRules(
                    keep_languages=["deu", "eng"],
                    policy="smart_compact",
                    transcode_codec="libopus",
                    stereo_bitrate_kbps=160,
                    surround_bitrate_kbps=320,
                    huge_bitrate_threshold_kbps=448,
                ),
                subtitles=SubtitleRules(
                    keep_languages=["deu", "eng"],
                    policy="smart_text",
                    convert_text_to_srt=True,
                    ocr_bitmap_to_srt=True,
                    ocr_engine="codex",
                    ocr_batch_size=20,
                ),
                filters=FilterSettings(auto_crop=False, deinterlace="auto", denoise="off"),
                output=OutputSettings(container="mkv", filename_template="{name}.{res}.hevc-gpu"),
            ),
        ),
        EncodingPreset(
            id="archival-av1-10bit",
            name="Archival Efficiency (SVT-AV1 10-bit)",
            description="Next-gen AV1 10-bit compression for maximum detail preservation at minimum file size.",
            badge="AV1",
            is_built_in=True,
            smart_analyze_on_apply=True,
            config=EncodingConfig(
                video=VideoSettings(
                    codec="libsvtav1",
                    rate_control="crf",
                    crf=26,
                    encoder_preset="6",
                    resolution_cap="original",
                    ten_bit=True,
                    hdr_mode="preserve",
                    fps="source",
                ),
                audio=AudioRules(
                    keep_languages=["deu", "eng"],
                    policy="smart_compact",
                    transcode_codec="libopus",
                    stereo_bitrate_kbps=192,
                    surround_bitrate_kbps=384,
                    huge_bitrate_threshold_kbps=512,
                ),
                subtitles=SubtitleRules(
                    keep_languages=["deu", "eng"],
                    policy="smart_text",
                    convert_text_to_srt=True,
                    ocr_bitmap_to_srt=True,
                    ocr_engine="codex",
                    ocr_batch_size=20,
                ),
                filters=FilterSettings(auto_crop=True, deinterlace="auto", denoise="off"),
                output=OutputSettings(container="mkv", filename_template="{name}.{res}.av1"),
            ),
        ),
        EncodingPreset(
            id="universal-mp4-h264",
            name="Universal MP4 (H.264 + AAC)",
            description="Maximum playback compatibility across phones, TVs, browsers, and messaging apps.",
            badge="MP4",
            is_built_in=True,
            smart_analyze_on_apply=False,
            config=EncodingConfig(
                video=VideoSettings(
                    codec="libx264",
                    rate_control="crf",
                    crf=20,
                    encoder_preset="medium",
                    resolution_cap="1080p",
                    ten_bit=False,
                    hdr_mode="tonemap_sdr",
                    fps="source",
                ),
                audio=AudioRules(
                    keep_languages=["deu", "eng"],
                    policy="transcode_all",
                    transcode_codec="aac",
                    stereo_bitrate_kbps=192,
                    surround_bitrate_kbps=384,
                    downmix_surround_to_stereo=True,
                ),
                subtitles=SubtitleRules(
                    keep_languages=["deu", "eng"],
                    policy="smart_text",
                    convert_text_to_srt=True,
                    ocr_bitmap_to_srt=True,
                    ocr_engine="codex",
                    ocr_batch_size=20,
                ),
                filters=FilterSettings(auto_crop=False, deinterlace="auto", denoise="off"),
                output=OutputSettings(container="mp4", filename_template="{name}.{res}.h264"),
            ),
        ),
        EncodingPreset(
            id="remux-clean-tracks",
            name="Remux & Clean Only (Copy Video)",
            description="Zero video quality loss: keeps original video untouched while stripping unwanted languages, compressing huge audio, and OCRing subtitles.",
            badge="COPY",
            is_built_in=True,
            smart_analyze_on_apply=False,
            config=EncodingConfig(
                video=VideoSettings(
                    codec="copy",
                    resolution_cap="original",
                    ten_bit=False,
                ),
                audio=AudioRules(
                    keep_languages=["deu", "eng"],
                    policy="smart_compact",
                    transcode_codec="libopus",
                    stereo_bitrate_kbps=160,
                    surround_bitrate_kbps=320,
                    huge_bitrate_threshold_kbps=448,
                ),
                subtitles=SubtitleRules(
                    keep_languages=["deu", "eng"],
                    policy="smart_text",
                    convert_text_to_srt=True,
                    ocr_bitmap_to_srt=True,
                    ocr_engine="codex",
                    ocr_batch_size=20,
                ),
                filters=FilterSettings(auto_crop=False, deinterlace="off", denoise="off"),
                output=OutputSettings(container="mkv", filename_template="{name}.clean"),
            ),
        ),
        EncodingPreset(
            id="quick-share-720p",
            name="Compact Share (720p Target 24 MB)",
            description="Fast 720p MP4 tailored for Discord / web sharing under 25 MB.",
            badge="WEB",
            is_built_in=True,
            smart_analyze_on_apply=False,
            config=EncodingConfig(
                video=VideoSettings(
                    codec="libx264",
                    rate_control="target_size",
                    crf=24,
                    target_size_mb=24,
                    encoder_preset="fast",
                    resolution_cap="720p",
                    ten_bit=False,
                    hdr_mode="tonemap_sdr",
                    fps="source",
                ),
                audio=AudioRules(
                    keep_languages=["deu", "eng"],
                    policy="transcode_all",
                    transcode_codec="aac",
                    stereo_bitrate_kbps=128,
                    surround_bitrate_kbps=128,
                    downmix_surround_to_stereo=True,
                ),
                subtitles=SubtitleRules(
                    keep_languages=[],
                    policy="drop_all",
                ),
                filters=FilterSettings(auto_crop=False, deinterlace="auto", denoise="off"),
                output=OutputSettings(container="mp4", filename_template="{name}.720p.share"),
            ),
        ),
    ]


class PresetStore:
    def __init__(self, path: Path = PRESETS_FILE) -> None:
        self.path = path
        self._presets: list[EncodingPreset] = []
        self.reload()

    def reload(self) -> None:
        builtins = builtin_presets()
        by_id = {p.id: p for p in builtins}
        custom_order: list[str] = [p.id for p in builtins]

        if self.path.exists():
            try:
                raw = json.loads(self.path.read_text(encoding="utf-8"))
                for item in raw.get("presets", []):
                    preset = EncodingPreset.from_dict(item)
                    by_id[preset.id] = preset
                    if preset.id not in custom_order:
                        custom_order.append(preset.id)
            except Exception:
                pass
        else:
            # Persist defaults on first launch so the user's preset is saved on disk immediately
            self._presets = [by_id[pid] for pid in custom_order]
            self.save_all()
            return

        self._presets = [by_id[pid] for pid in custom_order if pid in by_id]

    def list_presets(self) -> list[EncodingPreset]:
        return list(self._presets)

    def get(self, preset_id: str) -> Optional[EncodingPreset]:
        for p in self._presets:
            if p.id == preset_id:
                return p
        return None

    def save_preset(self, preset: EncodingPreset) -> EncodingPreset:
        for i, existing in enumerate(self._presets):
            if existing.id == preset.id:
                self._presets[i] = preset
                self.save_all()
                return preset
        self._presets.append(preset)
        self.save_all()
        return preset

    def create_preset(self, name: str, description: str, config: EncodingConfig, badge: str = "USER") -> EncodingPreset:
        slug = re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-") or "preset"
        base = slug
        n = 2
        existing_ids = {p.id for p in self._presets}
        while slug in existing_ids:
            slug = f"{base}-{n}"
            n += 1
        preset = EncodingPreset(
            id=slug,
            name=name.strip(),
            description=description.strip(),
            badge=badge,
            is_built_in=False,
            smart_analyze_on_apply=False,
            config=config.clone(),
        )
        return self.save_preset(preset)

    def delete_preset(self, preset_id: str) -> bool:
        target = self.get(preset_id)
        if not target or target.is_built_in:
            return False
        self._presets = [p for p in self._presets if p.id != preset_id]
        self.save_all()
        return True

    def save_all(self) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        payload = {"version": 1, "presets": [p.to_dict() for p in self._presets]}
        self.path.write_text(json.dumps(payload, indent=2), encoding="utf-8")
