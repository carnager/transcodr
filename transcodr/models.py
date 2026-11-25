from __future__ import annotations

from dataclasses import asdict, dataclass, field
from datetime import datetime
from typing import Any, Literal, Optional
import uuid

ContainerFormat = Literal["mkv", "mp4", "webm"]
VideoCodec = Literal[
    "copy",
    "libsvtav1",
    "libx265",
    "libx264",
    "hevc_vaapi",
    "h264_vaapi",
    "av1_vaapi",
    "hevc_nvenc",
    "h264_nvenc",
]
AudioCodec = Literal["copy", "libopus", "aac", "ac3", "flac"]
ResolutionCap = Literal["original", "2160p", "1440p", "1080p", "720p", "480p"]
RateControlMode = Literal["crf", "bitrate", "target_size"]
OcrEngine = Literal["codex", "gemini", "claude", "tesseract"]
SubtitleAction = Literal["copy", "convert_srt", "ocr_srt", "burn", "drop"]
AudioPolicyMode = Literal["smart_compact", "copy_all", "transcode_all"]
SubtitlePolicyMode = Literal["smart_text", "copy_all", "drop_all"]
SpeedQualityTier = Literal["fast", "balanced", "quality", "archival"]
JobStatus = Literal[
    "queued",
    "analyzing",
    "extracting_subs",
    "ocr_subs",
    "encoding",
    "completed",
    "failed",
    "cancelled",
]


@dataclass
class SystemCapabilities:
    ffmpeg_version: str = ""
    encoders: dict[str, bool] = field(default_factory=dict)
    has_libvmaf: bool = False
    vaapi_device: Optional[str] = None
    gpu_name: Optional[str] = None
    tools: dict[str, bool] = field(default_factory=dict)


@dataclass
class VideoStreamInfo:
    index: int
    codec: str
    codec_long: str
    profile: str = ""
    width: int = 0
    height: int = 0
    fps: float = 24.0
    pix_fmt: str = ""
    bit_depth: int = 8
    bitrate_bps: int = 0
    color_space: str = ""
    color_transfer: str = ""
    color_primaries: str = ""
    is_hdr: bool = False
    is_interlaced: bool = False


@dataclass
class AudioStreamInfo:
    index: int
    stream_order: int
    codec: str
    codec_long: str
    language: str = "und"
    language_raw: str = ""
    title: str = ""
    channels: int = 2
    channel_layout: str = "stereo"
    sample_rate: int = 48000
    bitrate_bps: int = 0
    estimated_bytes: int = 0
    is_default: bool = False
    is_forced: bool = False
    is_lossless_or_huge: bool = False


@dataclass
class SubtitleStreamInfo:
    index: int
    stream_order: int
    codec: str
    codec_long: str
    language: str = "und"
    language_raw: str = ""
    title: str = ""
    is_bitmap: bool = False
    is_default: bool = False
    is_forced: bool = False


@dataclass
class ChapterInfo:
    id: int
    start_sec: float
    end_sec: float
    title: str


@dataclass
class MediaInfo:
    path: str
    file_name: str
    dir_name: str
    size_bytes: int
    duration_sec: float
    bitrate_bps: int
    format_name: str
    video: Optional[VideoStreamInfo] = None
    audio_streams: list[AudioStreamInfo] = field(default_factory=list)
    subtitle_streams: list[SubtitleStreamInfo] = field(default_factory=list)
    chapters: list[ChapterInfo] = field(default_factory=list)
    has_cover_art: bool = False


@dataclass
class CropRect:
    x: int
    y: int
    w: int
    h: int


@dataclass
class VideoSettings:
    codec: str = "libx265"
    rate_control: str = "crf"  # crf | bitrate | target_size
    crf: int = 21
    bitrate_kbps: int = 4500
    target_size_mb: int = 1500
    encoder_preset: str = "medium"
    resolution_cap: str = "1080p"  # original | 2160p | 1440p | 1080p | 720p | 480p
    ten_bit: bool = True
    hdr_mode: str = "preserve"  # preserve | tonemap_sdr
    fps: str = "source"  # source | 23.976 | 24 | 30 | 60
    tune: str = "none"  # none | film | animation | grain


@dataclass
class AudioRules:
    keep_languages: list[str] = field(default_factory=lambda: ["deu", "eng"])
    keep_und_if_none_matched: bool = True
    policy: str = "smart_compact"  # smart_compact | copy_all | transcode_all
    transcode_codec: str = "libopus"  # libopus | aac | ac3 | flac
    stereo_bitrate_kbps: int = 160
    surround_bitrate_kbps: int = 320
    huge_bitrate_threshold_kbps: int = 448
    huge_codecs: list[str] = field(
        default_factory=lambda: [
            "dts",
            "dca",
            "truehd",
            "mlp",
            "flac",
            "pcm_s16le",
            "pcm_s24le",
            "pcm_s32le",
            "pcm_s16be",
            "pcm_s24be",
            "pcm_bluray",
            "alac",
        ]
    )
    downmix_surround_to_stereo: bool = False


@dataclass
class SubtitleRules:
    keep_languages: list[str] = field(default_factory=lambda: ["deu", "eng"])
    keep_forced_any_language: bool = False
    policy: str = "smart_text"  # smart_text | copy_all | drop_all
    convert_text_to_srt: bool = True
    ocr_bitmap_to_srt: bool = True
    ocr_engine: str = "codex"  # codex | gemini | claude | tesseract
    ocr_batch_size: int = 20
    ocr_model: str = ""
    ocr_context_lines: int = 3
    ocr_keep_original_on_fail: bool = True


@dataclass
class FilterSettings:
    auto_crop: bool = True
    crop: Optional[CropRect] = None
    deinterlace: str = "auto"  # off | auto | bwdif
    denoise: str = "off"  # off | light | medium
    trim_start_sec: Optional[float] = None
    trim_end_sec: Optional[float] = None


@dataclass
class OutputSettings:
    container: str = "mkv"  # mkv | mp4 | webm
    output_dir: str = ""  # empty -> same dir as input
    filename_template: str = "{name}.{res}.{codec}"
    keep_chapters: bool = True
    keep_metadata: bool = True
    overwrite_existing: bool = False
    extra_ffmpeg_args: str = ""


@dataclass
class EncodingConfig:
    video: VideoSettings = field(default_factory=VideoSettings)
    audio: AudioRules = field(default_factory=AudioRules)
    subtitles: SubtitleRules = field(default_factory=SubtitleRules)
    filters: FilterSettings = field(default_factory=FilterSettings)
    output: OutputSettings = field(default_factory=OutputSettings)

    def clone(self) -> "EncodingConfig":
        return EncodingConfig.from_dict(self.to_dict())

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "EncodingConfig":
        filters_d = dict(data.get("filters", {}))
        crop_d = filters_d.get("crop")
        if isinstance(crop_d, dict):
            filters_d["crop"] = CropRect(**crop_d)
        return cls(
            video=VideoSettings(**data.get("video", {})),
            audio=AudioRules(**data.get("audio", {})),
            subtitles=SubtitleRules(**data.get("subtitles", {})),
            filters=FilterSettings(**filters_d),
            output=OutputSettings(**data.get("output", {})),
        )


@dataclass
class EncodingPreset:
    id: str
    name: str
    description: str
    badge: str = ""
    is_built_in: bool = False
    smart_analyze_on_apply: bool = False
    config: EncodingConfig = field(default_factory=EncodingConfig)

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "name": self.name,
            "description": self.description,
            "badge": self.badge,
            "is_built_in": self.is_built_in,
            "smart_analyze_on_apply": self.smart_analyze_on_apply,
            "config": self.config.to_dict(),
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "EncodingPreset":
        return cls(
            id=data["id"],
            name=data["name"],
            description=data.get("description", ""),
            badge=data.get("badge", ""),
            is_built_in=bool(data.get("is_built_in", False)),
            smart_analyze_on_apply=bool(data.get("smart_analyze_on_apply", False)),
            config=EncodingConfig.from_dict(data.get("config", {})),
        )


@dataclass
class QuickOverrides:
    resolution_cap: Optional[str] = None  # original | 1080p | 720p | 480p
    speed_quality: Optional[str] = None  # fast | balanced | quality | archival
    use_hardware: Optional[bool] = None
    container: Optional[str] = None  # mkv | mp4 | webm

    def is_empty(self) -> bool:
        return (
            self.resolution_cap is None
            and self.speed_quality is None
            and self.use_hardware is None
            and self.container is None
        )


@dataclass
class AudioTrackOverride:
    stream_index: int
    keep: bool = True
    codec: str = "copy"
    bitrate_kbps: int = 160
    channels: str = "source"  # source | 2 | 6
    is_default: bool = False
    title: str = ""


@dataclass
class SubtitleTrackOverride:
    stream_index: int
    action: str = "copy"  # copy | convert_srt | ocr_srt | burn | drop
    is_default: bool = False
    is_forced: bool = False
    title: str = ""


@dataclass
class AnalysisRecommendation:
    should_transcode_video: bool
    verdict: str  # transcode | copy_video | remux_only
    headline: str
    confidence: str  # high | medium
    reasons: list[str]
    source_bitrate_mbps: float
    bits_per_pixel: float
    estimated_output_bytes: int
    estimated_savings_bytes: int
    estimated_savings_pct: float
    detected_crop: Optional[CropRect] = None
    audio_savings_bytes: int = 0
    bitmap_subtitle_count: int = 0
    complexity_score: int = 50
    suggested_video: dict[str, Any] = field(default_factory=dict)
    ai_notes: str = ""
    analyzed_at: str = field(default_factory=lambda: datetime.now().isoformat(timespec="seconds"))


@dataclass
class ResolvedAudioTrack:
    source: AudioStreamInfo
    override: AudioTrackOverride
    reason: str
    estimated_bytes: int


@dataclass
class ResolvedSubtitleTrack:
    source: SubtitleStreamInfo
    override: SubtitleTrackOverride
    reason: str


@dataclass
class ExecutionPlan:
    output_path: str
    effective_video: VideoSettings
    effective_container: str
    effective_crop: Optional[CropRect]
    audio_tracks: list[ResolvedAudioTrack]
    subtitle_tracks: list[ResolvedSubtitleTrack]
    ocr_tracks: list[SubtitleStreamInfo]
    ffmpeg_args: list[str]
    ffmpeg_command_display: str
    estimated_output_bytes: int
    warnings: list[str] = field(default_factory=list)


@dataclass
class JobProgress:
    stage: str = "Queued"
    percent: float = 0.0
    fps: float = 0.0
    speed: str = ""
    eta_sec: Optional[float] = None
    current_time_sec: float = 0.0
    out_size_bytes: int = 0
    ocr_detail: str = ""


@dataclass
class TranscodeJob:
    source_path: str
    media: MediaInfo
    preset_id: str
    config: EncodingConfig
    id: str = field(default_factory=lambda: uuid.uuid4().hex[:10])
    quick_overrides: QuickOverrides = field(default_factory=QuickOverrides)
    audio_overrides: dict[int, AudioTrackOverride] = field(default_factory=dict)
    subtitle_overrides: dict[int, SubtitleTrackOverride] = field(default_factory=dict)
    analysis: Optional[AnalysisRecommendation] = None
    status: str = "queued"
    progress: JobProgress = field(default_factory=JobProgress)
    output_path: str = ""
    output_size_bytes: int = 0
    error: str = ""
    logs: list[str] = field(default_factory=list)
    created_at: str = field(default_factory=lambda: datetime.now().isoformat(timespec="seconds"))


@dataclass
class PreviewCompareResult:
    timestamp_sec: float
    duration_sec: float
    original_frame_path: str
    encoded_frame_path: str
    preview_clip_path: str
    sample_original_bytes: int
    sample_encoded_bytes: int
    projected_total_bytes: int
    projected_savings_pct: float
    vmaf_score: Optional[float] = None
    ssim_score: Optional[float] = None
    encode_duration_ms: int = 0


@dataclass
class OcrCue:
    id: int
    start_ms: int
    end_ms: int
    text: str = ""
    image_path: str = ""


@dataclass
class OcrPreviewResult:
    sheet_path: str
    total_cues: int
    batch_cues: int
    engine: str
    language: str
    cues: list[OcrCue]
    elapsed_ms: int
    notice: str = ""


def format_bytes(num_bytes: int | float) -> str:
    n = float(num_bytes)
    if n < 0:
        return "-" + format_bytes(-n)
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if n < 1024.0 or unit == "TB":
            if unit in ("B", "KB"):
                return f"{n:.0f} {unit}"
            return f"{n:.2f} {unit}" if n < 10 else f"{n:.1f} {unit}"
        n /= 1024.0
    return f"{num_bytes} B"


def format_duration(seconds: float) -> str:
    if seconds < 0 or seconds != seconds:
        return "0:00"
    total = int(round(seconds))
    h, rem = divmod(total, 3600)
    m, s = divmod(rem, 60)
    if h > 0:
        return f"{h}:{m:02d}:{s:02d}"
    return f"{m}:{s:02d}"


def format_srt_time(ms: int) -> str:
    if ms < 0:
        ms = 0
    h, rem = divmod(ms, 3_600_000)
    m, rem = divmod(rem, 60_000)
    s, millis = divmod(rem, 1000)
    return f"{h:02d}:{m:02d}:{s:02d},{millis:03d}"


def normalize_lang(raw: Optional[str]) -> str:
    if not raw:
        return "und"
    val = raw.strip().lower()
    mapping = {
        "de": "deu",
        "ger": "deu",
        "deu": "deu",
        "german": "deu",
        "deutsch": "deu",
        "en": "eng",
        "eng": "eng",
        "english": "eng",
        "fr": "fra",
        "fre": "fra",
        "fra": "fra",
        "es": "spa",
        "spa": "spa",
        "it": "ita",
        "ita": "ita",
        "ja": "jpn",
        "jpn": "jpn",
        "ko": "kor",
        "kor": "kor",
        "zh": "zho",
        "chi": "zho",
        "zho": "zho",
        "ru": "rus",
        "rus": "rus",
        "nl": "nld",
        "dut": "nld",
        "nld": "nld",
        "pt": "por",
        "por": "por",
        "pl": "pol",
        "pol": "pol",
        "tr": "tur",
        "tur": "tur",
        "und": "und",
    }
    return mapping.get(val, val[:3] if len(val) >= 3 else val)


LANG_LABELS = {
    "deu": "German",
    "eng": "English",
    "fra": "French",
    "spa": "Spanish",
    "ita": "Italian",
    "jpn": "Japanese",
    "kor": "Korean",
    "zho": "Chinese",
    "rus": "Russian",
    "nld": "Dutch",
    "por": "Portuguese",
    "pol": "Polish",
    "tur": "Turkish",
    "und": "Unknown",
}


def lang_display(code: str) -> str:
    c = normalize_lang(code)
    return LANG_LABELS.get(c, c.upper())
