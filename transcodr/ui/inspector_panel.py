from __future__ import annotations

from typing import Optional

from PySide6.QtCore import Qt, Signal
from PySide6.QtWidgets import (
    QApplication,
    QCheckBox,
    QComboBox,
    QFileDialog,
    QFormLayout,
    QFrame,
    QHBoxLayout,
    QHeaderView,
    QLabel,
    QLineEdit,
    QPlainTextEdit,
    QPushButton,
    QScrollArea,
    QSlider,
    QSpinBox,
    QStackedWidget,
    QTableWidget,
    QTableWidgetItem,
    QVBoxLayout,
    QWidget,
)

from ..models import (
    AudioTrackOverride,
    CropRect,
    EncodingConfig,
    ExecutionPlan,
    MediaInfo,
    QuickOverrides,
    SubtitleStreamInfo,
    SubtitleTrackOverride,
    SystemCapabilities,
    format_bytes,
    format_duration,
    lang_display,
)
from .theme import make_seg_btn

CRF_HINTS = [
    (17, "Near-Lossless"),
    (20, "High Detail"),
    (23, "Balanced Sweet Spot"),
    (27, "Compact"),
    (32, "Small File"),
    (51, "Ultra Compact"),
]


def _crf_label(crf: int, codec: str) -> str:
    adj = crf - 4 if codec == "libsvtav1" else crf
    for threshold, text in CRF_HINTS:
        if adj <= threshold:
            return text
    return "Compact"


def _make_segment_track(items: list[tuple[str, str]]) -> tuple[QFrame, dict[str, QPushButton]]:
    track = QFrame()
    track.setObjectName("SegmentTrack")
    lay = QHBoxLayout(track)
    lay.setContentsMargins(3, 3, 3, 3)
    lay.setSpacing(2)
    btns: dict[str, QPushButton] = {}
    for key, label in items:
        b = make_seg_btn(label)
        lay.addWidget(b, 1)
        btns[key] = b
    return track, btns


class InspectorPanelWidget(QWidget):
    """Unified, zero-duplication right configuration drawer."""

    config_changed = Signal()
    quick_overrides_changed = Signal(object)  # QuickOverrides
    audio_override_changed = Signal(int, object)  # stream_index, AudioTrackOverride
    subtitle_override_changed = Signal(int, object)  # stream_index, SubtitleTrackOverride
    ocr_inspect_requested = Signal(object)  # SubtitleStreamInfo

    def __init__(self, caps: SystemCapabilities, parent=None) -> None:
        super().__init__(parent)
        self._caps = caps
        self._config = EncodingConfig()
        self._overrides = QuickOverrides()
        self._media: Optional[MediaInfo] = None
        self._plan: Optional[ExecutionPlan] = None
        self._syncing = False

        root = QVBoxLayout(self)
        root.setContentsMargins(0, 0, 0, 0)
        root.setSpacing(0)

        # ---- Top Quick Controls (Single source of truth for Res / Priority / Format / GPU) ----
        quick_wrap = QWidget()
        ql = QVBoxLayout(quick_wrap)
        ql.setContentsMargins(16, 14, 16, 12)
        ql.setSpacing(9)

        qhdr = QHBoxLayout()
        qhdr.addWidget(QLabel("QUICK SETTINGS", objectName="SectionLabel"))
        qhdr.addStretch(1)
        self.reset_ov_btn = QPushButton("Reset overrides")
        self.reset_ov_btn.setProperty("variant", "subtle")
        self.reset_ov_btn.hide()
        self.reset_ov_btn.clicked.connect(self._reset_overrides)
        qhdr.addWidget(self.reset_ov_btn)
        ql.addLayout(qhdr)

        # Row 1: Resolution
        r1 = QHBoxLayout()
        r1.setSpacing(10)
        l1 = QLabel("Resolution")
        l1.setObjectName("Muted")
        l1.setFixedWidth(68)
        r1.addWidget(l1)
        res_track, self._res_btns = _make_segment_track(
            [("original", "Original"), ("1080p", "1080p"), ("720p", "720p"), ("480p", "480p")]
        )
        for k, b in self._res_btns.items():
            b.clicked.connect(lambda _=False, key=k: self._on_quick_res(key))
        r1.addWidget(res_track, 1)
        ql.addLayout(r1)

        # Row 2: Speed / Quality Priority
        r2 = QHBoxLayout()
        r2.setSpacing(10)
        l2 = QLabel("Priority")
        l2.setObjectName("Muted")
        l2.setFixedWidth(68)
        r2.addWidget(l2)
        sq_track, self._sq_btns = _make_segment_track(
            [("fast", "Fast"), ("balanced", "Balanced"), ("quality", "Quality"), ("archival", "Archival")]
        )
        for k, b in self._sq_btns.items():
            b.clicked.connect(lambda checked, key=k: self._on_quick_sq(key, checked))
        r2.addWidget(sq_track, 1)
        ql.addLayout(r2)

        # Row 3: Format + GPU toggle
        r3 = QHBoxLayout()
        r3.setSpacing(8)
        l3 = QLabel("Container")
        l3.setObjectName("Muted")
        l3.setFixedWidth(68)
        r3.addWidget(l3)
        fmt_track, self._fmt_btns = _make_segment_track([("mkv", "MKV"), ("mp4", "MP4"), ("webm", "WebM")])
        for k, b in self._fmt_btns.items():
            b.clicked.connect(lambda _=False, key=k: self._on_quick_fmt(key))
        r3.addWidget(fmt_track, 1)

        self.gpu_btn = QPushButton("⚡ GPU")
        self.gpu_btn.setProperty("toggle", "true")
        self.gpu_btn.setCheckable(True)
        self.gpu_btn.setCursor(Qt.PointingHandCursor)
        has_gpu = bool(self._caps.encoders.get("hevc_vaapi") or self._caps.encoders.get("h264_vaapi"))
        self.gpu_btn.setEnabled(has_gpu)
        self.gpu_btn.setToolTip(
            f"Toggle AMD/Intel VAAPI hardware encoding ({self._caps.gpu_name or 'VAAPI'})"
            if has_gpu
            else "No VAAPI hardware encoder detected"
        )
        self.gpu_btn.clicked.connect(self._on_quick_gpu)
        r3.addWidget(self.gpu_btn)
        ql.addLayout(r3)

        root.addWidget(quick_wrap)

        # ---- Underline Tab Bar ----
        tab_bar = QFrame()
        tab_bar.setObjectName("TabBar")
        tab_bar.setStyleSheet("QFrame#TabBar { border-top: 1px solid #1E2330; border-bottom: 1px solid #222734; }")
        tl = QHBoxLayout(tab_bar)
        tl.setContentsMargins(16, 0, 16, 0)
        tl.setSpacing(14)

        self._tab_btns: list[QPushButton] = []
        for idx, title in enumerate(["Video", "Audio", "Subtitles", "Filters && Output"]):
            btn = QPushButton(title)
            btn.setProperty("tab", "true")
            btn.setCheckable(True)
            btn.setChecked(idx == 0)
            btn.setCursor(Qt.PointingHandCursor)
            btn.clicked.connect(lambda _=False, i=idx: self._select_tab(i))
            tl.addWidget(btn)
            self._tab_btns.append(btn)
        tl.addStretch(1)
        root.addWidget(tab_bar)

        # ---- Tab Pages ----
        self.stack = QStackedWidget()
        self.stack.addWidget(self._build_video_page())
        self.stack.addWidget(self._build_audio_page())
        self.stack.addWidget(self._build_subtitles_page())
        self.stack.addWidget(self._build_filters_output_page())
        root.addWidget(self.stack, 1)

        # ---- Quiet Bottom Summary Footer ----
        footer = QFrame()
        footer.setObjectName("DrawerFooter")
        footer.setStyleSheet("QFrame#DrawerFooter { background-color: #10131A; border-top: 1px solid #222734; }")
        fl = QHBoxLayout(footer)
        fl.setContentsMargins(16, 10, 16, 10)
        fl.setSpacing(8)

        self.est_lbl = QLabel("No file selected")
        self.est_lbl.setObjectName("Muted")
        fl.addWidget(self.est_lbl, 1)

        self.copy_cmd_btn = QPushButton("Copy FFmpeg")
        self.copy_cmd_btn.setProperty("variant", "subtle")
        self.copy_cmd_btn.clicked.connect(self._copy_ffmpeg_cmd)
        fl.addWidget(self.copy_cmd_btn)
        root.addWidget(footer)

    def _wrap_scroll(self, inner: QWidget) -> QScrollArea:
        sc = QScrollArea()
        sc.setWidgetResizable(True)
        sc.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        sc.setFrameShape(QFrame.NoFrame)
        sc.setWidget(inner)
        return sc

    def _select_tab(self, idx: int) -> None:
        self.stack.setCurrentIndex(idx)
        for i, b in enumerate(self._tab_btns):
            b.setChecked(i == idx)

    # ------------------------------------------------------------------
    # Page 0: VIDEO (Clean Essentials + Collapsible Advanced)
    # ------------------------------------------------------------------
    def _build_video_page(self) -> QWidget:
        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(16, 14, 16, 16)
        lay.setSpacing(14)

        form = QFormLayout()
        form.setContentsMargins(0, 0, 0, 0)
        form.setVerticalSpacing(11)
        form.setHorizontalSpacing(12)
        form.setLabelAlignment(Qt.AlignLeft | Qt.AlignVCenter)
        form.setFieldGrowthPolicy(QFormLayout.AllNonFixedFieldsGrow)
        self.video_form = form

        self.v_codec = QComboBox()
        self.v_codec.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        codec_choices = [
            ("libx265", "H.265 / HEVC (x265)"),
            ("libsvtav1", "AV1 (SVT-AV1)"),
            ("libx264", "H.264 / AVC (x264)"),
            ("hevc_vaapi", "H.265 / HEVC (GPU VAAPI)"),
            ("h264_vaapi", "H.264 / AVC (GPU VAAPI)"),
            ("copy", "Stream Copy (No Re-encode)"),
        ]
        for cid, label in codec_choices:
            if cid == "copy" or self._caps.encoders.get(cid, False):
                self.v_codec.addItem(label, cid)
        self.v_codec.currentIndexChanged.connect(self._on_video_codec_changed)
        form.addRow("Encoder", self.v_codec)

        self.v_rc = QComboBox()
        self.v_rc.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        self.v_rc.addItem("Constant Quality (CRF)", "crf")
        self.v_rc.addItem("Target Bitrate", "bitrate")
        self.v_rc.addItem("Target File Size", "target_size")
        self.v_rc.currentIndexChanged.connect(self._on_rc_changed)
        form.addRow("Rate Control", self.v_rc)

        # Clean CRF slider with inline right-aligned readout
        crf_wrap = QWidget()
        crf_l = QVBoxLayout(crf_wrap)
        crf_l.setContentsMargins(0, 0, 0, 0)
        crf_l.setSpacing(4)
        crf_hdr = QHBoxLayout()
        self.v_crf_val = QLabel("CRF 21")
        self.v_crf_val.setObjectName("AccentText")
        self.v_crf_hint = QLabel("Balanced Sweet Spot")
        self.v_crf_hint.setObjectName("Muted")
        crf_hdr.addWidget(self.v_crf_val)
        crf_hdr.addWidget(self.v_crf_hint)
        crf_hdr.addStretch(1)
        crf_l.addLayout(crf_hdr)
        self.v_crf_slider = QSlider(Qt.Horizontal)
        self.v_crf_slider.setRange(14, 38)
        self.v_crf_slider.setValue(21)
        self.v_crf_slider.valueChanged.connect(self._on_crf_changed)
        crf_l.addWidget(self.v_crf_slider)
        self.v_crf_row_widget = crf_wrap
        form.addRow("Quality", crf_wrap)

        self.v_bitrate = QSpinBox()
        self.v_bitrate.setRange(250, 80000)
        self.v_bitrate.setSingleStep(250)
        self.v_bitrate.setSuffix(" kbps")
        self.v_bitrate.valueChanged.connect(self._emit_video_change)
        form.addRow("Bitrate", self.v_bitrate)

        self.v_target_mb = QSpinBox()
        self.v_target_mb.setRange(5, 50000)
        self.v_target_mb.setSingleStep(50)
        self.v_target_mb.setSuffix(" MB")
        self.v_target_mb.valueChanged.connect(self._emit_video_change)
        form.addRow("Target Size", self.v_target_mb)

        self.v_tenbit = QCheckBox("10-bit color depth (smoother gradients)")
        self.v_tenbit.toggled.connect(self._emit_video_change)
        form.addRow("", self.v_tenbit)

        lay.addLayout(form)

        # Collapsible Advanced Video drawer
        adv_btn = QPushButton("▸ Advanced Video Options")
        adv_btn.setProperty("variant", "subtle")
        adv_btn.setCheckable(True)
        adv_btn.setStyleSheet("QPushButton { text-align: left; padding: 6px 4px; color: #7C89A3; font-weight: 600; font-size: 12px; }")
        lay.addWidget(adv_btn)

        self.adv_video_box = QFrame()
        self.adv_video_box.setObjectName("SoftSurface")
        self.adv_video_box.hide()
        af = QFormLayout(self.adv_video_box)
        af.setContentsMargins(12, 10, 12, 10)
        af.setVerticalSpacing(9)
        af.setFieldGrowthPolicy(QFormLayout.AllNonFixedFieldsGrow)

        self.v_preset = QComboBox()
        self.v_preset.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        self.v_preset.currentIndexChanged.connect(self._emit_video_change)
        af.addRow("Speed Preset", self.v_preset)

        self.v_fps = QComboBox()
        self.v_fps.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        for val, lbl in [("source", "Same as Source"), ("23.976", "23.976 fps"), ("24", "24 fps"), ("30", "30 fps"), ("60", "60 fps")]:
            self.v_fps.addItem(lbl, val)
        self.v_fps.currentIndexChanged.connect(self._emit_video_change)
        af.addRow("Frame Rate", self.v_fps)

        self.v_tune = QComboBox()
        self.v_tune.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        for val, lbl in [("none", "None"), ("film", "Film"), ("grain", "Preserve Grain"), ("animation", "Animation")]:
            self.v_tune.addItem(lbl, val)
        self.v_tune.currentIndexChanged.connect(self._emit_video_change)
        af.addRow("Content Tune", self.v_tune)

        self.v_hdr = QComboBox()
        self.v_hdr.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        self.v_hdr.addItem("Preserve HDR", "preserve")
        self.v_hdr.addItem("Tone-map HDR → SDR", "tonemap_sdr")
        self.v_hdr.currentIndexChanged.connect(self._emit_video_change)
        af.addRow("HDR Handling", self.v_hdr)

        adv_btn.toggled.connect(
            lambda checked: (
                self.adv_video_box.setVisible(checked),
                adv_btn.setText("▾ Advanced Video Options" if checked else "▸ Advanced Video Options"),
            )
        )
        lay.addWidget(self.adv_video_box)
        lay.addStretch(1)
        return self._wrap_scroll(page)

    # ------------------------------------------------------------------
    # Page 1: AUDIO
    # ------------------------------------------------------------------
    def _build_audio_page(self) -> QWidget:
        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(16, 14, 16, 16)
        lay.setSpacing(12)

        form = QFormLayout()
        form.setContentsMargins(0, 0, 0, 0)
        form.setVerticalSpacing(9)
        form.setHorizontalSpacing(10)
        form.setFieldGrowthPolicy(QFormLayout.AllNonFixedFieldsGrow)

        self.a_policy = QComboBox()
        self.a_policy.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        self.a_policy.addItem("Smart Compact (shrink DTS, TrueHD, FLAC)", "smart_compact")
        self.a_policy.addItem("Copy All Kept Tracks", "copy_all")
        self.a_policy.addItem("Transcode All Kept Tracks", "transcode_all")
        self.a_policy.currentIndexChanged.connect(self._emit_audio_rules)
        form.addRow("Policy", self.a_policy)

        lang_row = QHBoxLayout()
        lang_row.setSpacing(6)
        self.a_langs = QLineEdit("deu, eng")
        self.a_langs.setPlaceholderText("deu, eng (blank = all)")
        self.a_langs.editingFinished.connect(self._emit_audio_rules)
        lang_row.addWidget(self.a_langs, 1)
        b_deen = QPushButton("DE+EN")
        b_deen.setProperty("variant", "subtle")
        b_deen.clicked.connect(lambda: (self.a_langs.setText("deu, eng"), self._emit_audio_rules()))
        b_all = QPushButton("All")
        b_all.setProperty("variant", "subtle")
        b_all.clicked.connect(lambda: (self.a_langs.setText(""), self._emit_audio_rules()))
        lang_row.addWidget(b_deen)
        lang_row.addWidget(b_all)
        form.addRow("Languages", lang_row)

        self.a_codec = QComboBox()
        for val, lbl in [("libopus", "Opus (Best Quality/Size)"), ("aac", "AAC (Universal)"), ("ac3", "AC3"), ("flac", "FLAC")]:
            self.a_codec.addItem(lbl, val)
        self.a_codec.currentIndexChanged.connect(self._emit_audio_rules)
        form.addRow("Convert To", self.a_codec)

        br_row = QHBoxLayout()
        br_row.setSpacing(6)
        self.a_stereo_br = QSpinBox()
        self.a_stereo_br.setRange(64, 512)
        self.a_stereo_br.setSuffix("k (2.0)")
        self.a_stereo_br.valueChanged.connect(self._emit_audio_rules)
        self.a_surround_br = QSpinBox()
        self.a_surround_br.setRange(128, 1024)
        self.a_surround_br.setSuffix("k (5.1)")
        self.a_surround_br.valueChanged.connect(self._emit_audio_rules)
        br_row.addWidget(self.a_stereo_br, 1)
        br_row.addWidget(self.a_surround_br, 1)
        form.addRow("Bitrates", br_row)

        self.a_huge_thr = QSpinBox()
        self.a_huge_thr.setRange(192, 3000)
        self.a_huge_thr.setSingleStep(64)
        self.a_huge_thr.setSuffix(" kbps threshold")
        self.a_huge_thr.valueChanged.connect(self._emit_audio_rules)
        form.addRow("Shrink Above", self.a_huge_thr)

        self.a_downmix = QCheckBox("Downmix surround (5.1/7.1) to Stereo")
        self.a_downmix.toggled.connect(self._emit_audio_rules)
        form.addRow("", self.a_downmix)

        lay.addLayout(form)

        lay.addWidget(QLabel("FILE TRACKS", objectName="SectionLabel"))
        self.a_table = QTableWidget(0, 5)
        self.a_table.setHorizontalHeaderLabels(["Keep", "Track", "Source", "Output", "Est."])
        self.a_table.horizontalHeader().setSectionResizeMode(0, QHeaderView.ResizeToContents)
        self.a_table.horizontalHeader().setSectionResizeMode(1, QHeaderView.Stretch)
        self.a_table.horizontalHeader().setSectionResizeMode(2, QHeaderView.ResizeToContents)
        self.a_table.horizontalHeader().setSectionResizeMode(3, QHeaderView.Fixed)
        self.a_table.setColumnWidth(3, 96)
        self.a_table.horizontalHeader().setSectionResizeMode(4, QHeaderView.ResizeToContents)
        self.a_table.verticalHeader().setVisible(False)
        self.a_table.setMinimumHeight(170)
        lay.addWidget(self.a_table)

        lay.addStretch(1)
        return self._wrap_scroll(page)

    # ------------------------------------------------------------------
    # Page 2: SUBTITLES (+ AI VISION OCR)
    # ------------------------------------------------------------------
    def _build_subtitles_page(self) -> QWidget:
        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(16, 14, 16, 16)
        lay.setSpacing(12)

        form = QFormLayout()
        form.setContentsMargins(0, 0, 0, 0)
        form.setVerticalSpacing(9)
        form.setHorizontalSpacing(10)
        form.setFieldGrowthPolicy(QFormLayout.AllNonFixedFieldsGrow)

        self.s_policy = QComboBox()
        self.s_policy.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        self.s_policy.addItem("Smart Text (Convert + AI OCR Bitmap → SRT)", "smart_text")
        self.s_policy.addItem("Copy All Kept Subtitles", "copy_all")
        self.s_policy.addItem("Drop All Subtitles", "drop_all")
        self.s_policy.currentIndexChanged.connect(self._emit_sub_rules)
        form.addRow("Policy", self.s_policy)

        slang_row = QHBoxLayout()
        slang_row.setSpacing(6)
        self.s_langs = QLineEdit("deu, eng")
        self.s_langs.setPlaceholderText("deu, eng (blank = all)")
        self.s_langs.editingFinished.connect(self._emit_sub_rules)
        slang_row.addWidget(self.s_langs, 1)
        s_deen = QPushButton("DE+EN")
        s_deen.setProperty("variant", "subtle")
        s_deen.clicked.connect(lambda: (self.s_langs.setText("deu, eng"), self._emit_sub_rules()))
        s_all = QPushButton("All")
        s_all.setProperty("variant", "subtle")
        s_all.clicked.connect(lambda: (self.s_langs.setText(""), self._emit_sub_rules()))
        slang_row.addWidget(s_deen)
        slang_row.addWidget(s_all)
        form.addRow("Languages", slang_row)

        self.s_ocr_enable = QCheckBox("OCR picture subtitles (PGS / VobSub) to SRT")
        self.s_ocr_enable.toggled.connect(self._emit_sub_rules)
        form.addRow("", self.s_ocr_enable)

        self.s_ocr_engine = QComboBox()
        self.s_ocr_engine.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
        for val, lbl in [
            ("codex", f"Codex CLI (Vision){'' if self._caps.tools.get('codex') else ' [missing]'}"),
            ("gemini", f"Gemini CLI (Vision){'' if self._caps.tools.get('gemini') else ' [missing]'}"),
            ("claude", f"Claude CLI (Vision){'' if self._caps.tools.get('claude') else ' [missing]'}"),
            ("tesseract", f"Tesseract (Offline){'' if self._caps.tools.get('tesseract') else ' [missing]'}"),
        ]:
            self.s_ocr_engine.addItem(lbl, val)
        self.s_ocr_engine.currentIndexChanged.connect(self._emit_sub_rules)
        form.addRow("OCR Engine", self.s_ocr_engine)

        ocr_num_row = QHBoxLayout()
        ocr_num_row.setSpacing(6)
        self.s_batch_size = QSpinBox()
        self.s_batch_size.setRange(4, 40)
        self.s_batch_size.setSuffix(" cues/sheet")
        self.s_batch_size.valueChanged.connect(self._emit_sub_rules)
        self.s_ctx_lines = QSpinBox()
        self.s_ctx_lines.setRange(0, 10)
        self.s_ctx_lines.setSuffix(" ctx lines")
        self.s_ctx_lines.valueChanged.connect(self._emit_sub_rules)
        ocr_num_row.addWidget(self.s_batch_size, 1)
        ocr_num_row.addWidget(self.s_ctx_lines, 1)
        form.addRow("Batch Context", ocr_num_row)

        self.s_ocr_model = QLineEdit()
        self.s_ocr_model.setPlaceholderText("Model override (optional)")
        self.s_ocr_model.editingFinished.connect(self._emit_sub_rules)
        form.addRow("Model", self.s_ocr_model)

        self.s_keep_forced = QCheckBox("Always keep Forced subtitles (any language)")
        self.s_keep_forced.toggled.connect(self._emit_sub_rules)
        form.addRow("", self.s_keep_forced)

        lay.addLayout(form)

        lay.addWidget(QLabel("FILE SUBTITLES", objectName="SectionLabel"))
        self.s_table = QTableWidget(0, 4)
        self.s_table.setHorizontalHeaderLabels(["Track", "Type", "Action", "Test"])
        self.s_table.horizontalHeader().setSectionResizeMode(0, QHeaderView.Stretch)
        self.s_table.horizontalHeader().setSectionResizeMode(1, QHeaderView.ResizeToContents)
        self.s_table.horizontalHeader().setSectionResizeMode(2, QHeaderView.Fixed)
        self.s_table.setColumnWidth(2, 128)
        self.s_table.horizontalHeader().setSectionResizeMode(3, QHeaderView.Fixed)
        self.s_table.setColumnWidth(3, 56)
        self.s_table.verticalHeader().setVisible(False)
        self.s_table.setMinimumHeight(170)
        lay.addWidget(self.s_table)

        lay.addStretch(1)
        return self._wrap_scroll(page)

    # ------------------------------------------------------------------
    # Page 3: FILTERS & OUTPUT (No duplicated Container dropdown!)
    # ------------------------------------------------------------------
    def _build_filters_output_page(self) -> QWidget:
        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(16, 14, 16, 16)
        lay.setSpacing(12)

        lay.addWidget(QLabel("FILTERS & CROP", objectName="SectionLabel"))
        fform = QFormLayout()
        fform.setContentsMargins(0, 0, 0, 0)
        fform.setVerticalSpacing(9)
        fform.setHorizontalSpacing(10)
        fform.setFieldGrowthPolicy(QFormLayout.AllNonFixedFieldsGrow)

        self.f_autocrop = QCheckBox("Auto-crop detected black bars")
        self.f_autocrop.toggled.connect(self._emit_filter_output)
        fform.addRow("", self.f_autocrop)

        crop_grid = QHBoxLayout()
        crop_grid.setSpacing(4)
        self.c_w = QSpinBox()
        self.c_w.setRange(0, 7680)
        self.c_w.setPrefix("W:")
        self.c_h = QSpinBox()
        self.c_h.setRange(0, 4320)
        self.c_h.setPrefix("H:")
        self.c_x = QSpinBox()
        self.c_x.setRange(0, 7680)
        self.c_x.setPrefix("X:")
        self.c_y = QSpinBox()
        self.c_y.setRange(0, 4320)
        self.c_y.setPrefix("Y:")
        for sp in (self.c_w, self.c_h, self.c_x, self.c_y):
            sp.valueChanged.connect(self._emit_manual_crop)
            crop_grid.addWidget(sp)
        clr_crop = QPushButton("✕")
        clr_crop.setProperty("variant", "subtle")
        clr_crop.setFixedWidth(26)
        clr_crop.setToolTip("Clear manual crop")
        clr_crop.clicked.connect(self._clear_manual_crop)
        crop_grid.addWidget(clr_crop)
        fform.addRow("Manual Crop", crop_grid)

        self.f_deint = QComboBox()
        self.f_deint.addItem("Auto (only if interlaced)", "auto")
        self.f_deint.addItem("Off", "off")
        self.f_deint.addItem("Force BWDIF", "bwdif")
        self.f_deint.currentIndexChanged.connect(self._emit_filter_output)
        fform.addRow("Deinterlace", self.f_deint)

        self.f_denoise = QComboBox()
        self.f_denoise.addItem("Off (Preserve Detail)", "off")
        self.f_denoise.addItem("Light (hqdn3d)", "light")
        self.f_denoise.addItem("Medium (hqdn3d)", "medium")
        self.f_denoise.currentIndexChanged.connect(self._emit_filter_output)
        fform.addRow("Denoise", self.f_denoise)

        self.f_trim_lbl = QLabel("Full duration")
        self.f_trim_lbl.setObjectName("Muted")
        fform.addRow("Trim Range", self.f_trim_lbl)

        lay.addLayout(fform)

        sep = QFrame()
        sep.setFrameShape(QFrame.HLine)
        sep.setStyleSheet("background-color: #202533; max-height: 1px;")
        lay.addWidget(sep)

        lay.addWidget(QLabel("OUTPUT", objectName="SectionLabel"))
        oform = QFormLayout()
        oform.setContentsMargins(0, 0, 0, 0)
        oform.setVerticalSpacing(9)
        oform.setHorizontalSpacing(10)
        oform.setFieldGrowthPolicy(QFormLayout.AllNonFixedFieldsGrow)

        dir_row = QHBoxLayout()
        dir_row.setSpacing(6)
        self.o_dir = QLineEdit()
        self.o_dir.setPlaceholderText("Same folder as source")
        self.o_dir.editingFinished.connect(self._emit_filter_output)
        browse_dir = QPushButton("Browse…")
        browse_dir.clicked.connect(self._pick_output_dir)
        dir_row.addWidget(self.o_dir, 1)
        dir_row.addWidget(browse_dir)
        oform.addRow("Folder", dir_row)

        self.o_tmpl = QLineEdit("{name}.{res}.{codec}")
        self.o_tmpl.setToolTip("Tokens: {name}, {res}, {codec}, {container}")
        self.o_tmpl.editingFinished.connect(self._emit_filter_output)
        oform.addRow("Filename", self.o_tmpl)

        chk_row = QHBoxLayout()
        self.o_chapters = QCheckBox("Chapters")
        self.o_meta = QCheckBox("Metadata")
        self.o_overwrite = QCheckBox("Overwrite")
        for cb in (self.o_chapters, self.o_meta, self.o_overwrite):
            cb.toggled.connect(self._emit_filter_output)
            chk_row.addWidget(cb)
        oform.addRow("Preserve", chk_row)

        self.o_extra = QLineEdit()
        self.o_extra.setPlaceholderText("Extra FFmpeg args (optional)")
        self.o_extra.editingFinished.connect(self._emit_filter_output)
        oform.addRow("Extra Args", self.o_extra)

        lay.addLayout(oform)

        # Collapsible FFmpeg Command preview
        cmd_toggle = QPushButton("▸ Preview FFmpeg Command")
        cmd_toggle.setProperty("variant", "subtle")
        cmd_toggle.setCheckable(True)
        cmd_toggle.setStyleSheet("QPushButton { text-align: left; padding: 6px 4px; color: #7C89A3; font-weight: 600; font-size: 12px; }")
        lay.addWidget(cmd_toggle)

        self.cmd_box = QPlainTextEdit()
        self.cmd_box.setReadOnly(True)
        self.cmd_box.setMaximumHeight(110)
        self.cmd_box.setStyleSheet(
            "font-family: 'JetBrains Mono', 'DejaVu Sans Mono', monospace; font-size: 11px; color: #93C5FD;"
        )
        self.cmd_box.hide()
        cmd_toggle.toggled.connect(
            lambda checked: (
                self.cmd_box.setVisible(checked),
                cmd_toggle.setText("▾ Preview FFmpeg Command" if checked else "▸ Preview FFmpeg Command"),
            )
        )
        lay.addWidget(self.cmd_box)

        lay.addStretch(1)
        return self._wrap_scroll(page)

    # ------------------------------------------------------------------
    # State Sync
    # ------------------------------------------------------------------
    def _populate_speed_presets(self, codec: str, current_val: str) -> None:
        self.v_preset.blockSignals(True)
        self.v_preset.clear()
        if codec == "libsvtav1":
            items = [("10", "10 — Fastest"), ("8", "8 — Fast"), ("6", "6 — Balanced"), ("4", "4 — Quality"), ("3", "3 — Archival")]
        elif codec in ("libx265", "libx264"):
            items = [("veryfast", "Very Fast"), ("fast", "Fast"), ("medium", "Medium"), ("slow", "Slow"), ("slower", "Slower")]
        else:
            items = [("medium", "Hardware Default")]
        sel = 0
        for i, (v, lbl) in enumerate(items):
            self.v_preset.addItem(lbl, v)
            if v == current_val:
                sel = i
        self.v_preset.setCurrentIndex(sel)
        self.v_preset.blockSignals(False)

    def _select_combo_data(self, combo: QComboBox, value: str) -> None:
        for i in range(combo.count()):
            if combo.itemData(i) == value:
                combo.setCurrentIndex(i)
                return

    def sync_from_config(
        self,
        config: EncodingConfig,
        overrides: QuickOverrides,
        media: Optional[MediaInfo],
        plan: Optional[ExecutionPlan],
    ) -> None:
        self._syncing = True
        self._config = config
        self._overrides = QuickOverrides(
            resolution_cap=overrides.resolution_cap,
            speed_quality=overrides.speed_quality,
            use_hardware=overrides.use_hardware,
            container=overrides.container,
        )
        self._media = media
        self._plan = plan

        # Sync Quick Strip directly from effective state
        eff_res = plan.effective_video.resolution_cap if plan else (overrides.resolution_cap or config.video.resolution_cap)
        for k, b in self._res_btns.items():
            b.setChecked(k == eff_res)
        for k, b in self._sq_btns.items():
            b.setChecked(k == overrides.speed_quality)
        eff_fmt = plan.effective_container if plan else (overrides.container or config.output.container)
        for k, b in self._fmt_btns.items():
            b.setChecked(k == eff_fmt)
        eff_codec = plan.effective_video.codec if plan else config.video.codec
        self.gpu_btn.setChecked("vaapi" in eff_codec)
        self.reset_ov_btn.setVisible(not overrides.is_empty())

        # Video tab
        v = plan.effective_video if plan else config.video
        self._select_combo_data(self.v_codec, v.codec)
        self._select_combo_data(self.v_rc, v.rate_control)
        self.v_crf_slider.setValue(v.crf)
        self.v_crf_val.setText(f"{'QP' if 'vaapi' in v.codec else 'CRF'} {v.crf}")
        self.v_crf_hint.setText(f"·  {_crf_label(v.crf, v.codec)}")
        self.v_bitrate.setValue(v.bitrate_kbps)
        self.v_target_mb.setValue(v.target_size_mb)
        self._populate_speed_presets(v.codec, v.encoder_preset)
        self._select_combo_data(self.v_fps, v.fps)
        self._select_combo_data(self.v_tune, v.tune)
        self._select_combo_data(self.v_hdr, v.hdr_mode)
        self.v_tenbit.setChecked(v.ten_bit)
        self._update_video_visibility()

        # Audio rules
        a = config.audio
        self._select_combo_data(self.a_policy, a.policy)
        self.a_langs.setText(", ".join(a.keep_languages))
        self._select_combo_data(self.a_codec, a.transcode_codec)
        self.a_stereo_br.setValue(a.stereo_bitrate_kbps)
        self.a_surround_br.setValue(a.surround_bitrate_kbps)
        self.a_huge_thr.setValue(a.huge_bitrate_threshold_kbps)
        self.a_downmix.setChecked(a.downmix_surround_to_stereo)

        # Subtitle rules
        s = config.subtitles
        self._select_combo_data(self.s_policy, s.policy)
        self.s_langs.setText(", ".join(s.keep_languages))
        self.s_ocr_enable.setChecked(s.ocr_bitmap_to_srt)
        self._select_combo_data(self.s_ocr_engine, s.ocr_engine)
        self.s_batch_size.setValue(s.ocr_batch_size)
        self.s_ctx_lines.setValue(s.ocr_context_lines)
        self.s_ocr_model.setText(s.ocr_model)
        self.s_keep_forced.setChecked(s.keep_forced_any_language)

        # Filters & Output
        f = config.filters
        self.f_autocrop.setChecked(f.auto_crop)
        if f.crop:
            self.c_w.setValue(f.crop.w)
            self.c_h.setValue(f.crop.h)
            self.c_x.setValue(f.crop.x)
            self.c_y.setValue(f.crop.y)
        else:
            for sp in (self.c_w, self.c_h, self.c_x, self.c_y):
                sp.setValue(0)
        self._select_combo_data(self.f_deint, f.deinterlace)
        self._select_combo_data(self.f_denoise, f.denoise)
        if f.trim_start_sec is not None or f.trim_end_sec is not None:
            ts = format_duration(f.trim_start_sec or 0.0)
            te = format_duration(f.trim_end_sec if f.trim_end_sec is not None else (media.duration_sec if media else 0.0))
            self.f_trim_lbl.setText(f"{ts} → {te}")
        else:
            self.f_trim_lbl.setText("Full duration (use [ In / Out ] on timeline)")

        o = config.output
        self.o_dir.setText(o.output_dir)
        self.o_tmpl.setText(o.filename_template)
        self.o_chapters.setChecked(o.keep_chapters)
        self.o_meta.setChecked(o.keep_metadata)
        self.o_overwrite.setChecked(o.overwrite_existing)
        self.o_extra.setText(o.extra_ffmpeg_args)

        self._rebuild_track_tables(plan)
        self._update_footer(media, plan)
        self._syncing = False

    def _update_video_visibility(self) -> None:
        is_copy = self.v_codec.currentData() == "copy"
        rc = self.v_rc.currentData()
        self.v_rc.setEnabled(not is_copy)
        self.video_form.setRowVisible(self.v_crf_row_widget, not is_copy and rc == "crf")
        self.video_form.setRowVisible(self.v_bitrate, not is_copy and rc == "bitrate")
        self.video_form.setRowVisible(self.v_target_mb, not is_copy and rc == "target_size")
        self.v_preset.setEnabled(not is_copy and "vaapi" not in (self.v_codec.currentData() or ""))
        self.v_fps.setEnabled(not is_copy)
        self.v_tune.setEnabled(not is_copy and self.v_codec.currentData() in ("libx265", "libx264", "libsvtav1"))
        self.v_hdr.setEnabled(not is_copy)
        self.v_tenbit.setEnabled(not is_copy and self.v_codec.currentData() in ("libx265", "libsvtav1", "hevc_vaapi"))

    def _rebuild_track_tables(self, plan: Optional[ExecutionPlan]) -> None:
        self.a_table.setRowCount(0)
        if plan:
            self.a_table.setRowCount(len(plan.audio_tracks))
            for row, rt in enumerate(plan.audio_tracks):
                a = rt.source
                ov = rt.override
                chk = QCheckBox()
                chk.setChecked(ov.keep)
                chk.toggled.connect(lambda checked, _ov=ov, _a=a: self._emit_audio_track_ov(_a.index, _ov, keep=checked))
                cw = QWidget()
                cl = QHBoxLayout(cw)
                cl.setContentsMargins(6, 0, 6, 0)
                cl.setAlignment(Qt.AlignCenter)
                cl.addWidget(chk)
                self.a_table.setCellWidget(row, 0, cw)

                lbl_text = f"{lang_display(a.language)}" + (f" · {a.title}" if a.title else "")
                it_tr = QTableWidgetItem(lbl_text)
                it_tr.setFlags(it_tr.flags() & ~Qt.ItemIsEditable)
                it_tr.setToolTip(rt.reason)
                self.a_table.setItem(row, 1, it_tr)

                it_src = QTableWidgetItem(f"{a.codec.upper()} {a.channels}ch")
                it_src.setFlags(it_src.flags() & ~Qt.ItemIsEditable)
                self.a_table.setItem(row, 2, it_src)

                act_combo = QComboBox()
                act_combo.setStyleSheet("QComboBox { padding: 2px 6px; min-height: 22px; }")
                for val, txt in [("copy", "Copy"), ("libopus", "Opus"), ("aac", "AAC"), ("ac3", "AC3"), ("flac", "FLAC")]:
                    act_combo.addItem(txt, val)
                self._select_combo_data(act_combo, ov.codec)
                act_combo.setEnabled(ov.keep)
                act_combo.currentIndexChanged.connect(
                    lambda _i, c=act_combo, _ov=ov, _a=a: self._emit_audio_track_ov(_a.index, _ov, codec=c.currentData())
                )
                self.a_table.setCellWidget(row, 3, act_combo)

                it_est = QTableWidgetItem("—" if not ov.keep else format_bytes(rt.estimated_bytes))
                it_est.setFlags(it_est.flags() & ~Qt.ItemIsEditable)
                self.a_table.setItem(row, 4, it_est)
            self.a_table.resizeRowsToContents()

        self.s_table.setRowCount(0)
        if plan:
            self.s_table.setRowCount(len(plan.subtitle_tracks))
            for row, rt in enumerate(plan.subtitle_tracks):
                s = rt.source
                ov = rt.override
                title = lang_display(s.language) + (" [Forced]" if s.is_forced else "") + (f" · {s.title}" if s.title else "")
                it_tr = QTableWidgetItem(title)
                it_tr.setFlags(it_tr.flags() & ~Qt.ItemIsEditable)
                it_tr.setToolTip(rt.reason)
                self.s_table.setItem(row, 0, it_tr)

                t_lbl = "Bitmap" if s.is_bitmap else "Text"
                it_type = QTableWidgetItem(t_lbl)
                it_type.setFlags(it_type.flags() & ~Qt.ItemIsEditable)
                self.s_table.setItem(row, 1, it_type)

                s_combo = QComboBox()
                s_combo.setStyleSheet("QComboBox { padding: 2px 6px; min-height: 22px; }")
                opts = (
                    [("ocr_srt", "OCR → SRT"), ("copy", "Copy"), ("burn", "Burn"), ("drop", "Drop")]
                    if s.is_bitmap
                    else [("convert_srt", "→ SRT"), ("copy", "Copy"), ("burn", "Burn"), ("drop", "Drop")]
                )
                for val, txt in opts:
                    s_combo.addItem(txt, val)
                self._select_combo_data(s_combo, ov.action)
                s_combo.currentIndexChanged.connect(
                    lambda _i, c=s_combo, _ov=ov, _s=s: self._emit_sub_track_ov(_s.index, _ov, action=c.currentData())
                )
                self.s_table.setCellWidget(row, 2, s_combo)

                if s.is_bitmap:
                    btn = QPushButton("Test")
                    btn.setProperty("variant", "subtle")
                    btn.setStyleSheet("QPushButton { padding: 2px 6px; min-height: 22px; }")
                    btn.clicked.connect(lambda _=False, st=s: self.ocr_inspect_requested.emit(st))
                    self.s_table.setCellWidget(row, 3, btn)
                else:
                    it_na = QTableWidgetItem("—")
                    it_na.setTextAlignment(Qt.AlignCenter)
                    it_na.setFlags(it_na.flags() & ~Qt.ItemIsEditable)
                    self.s_table.setItem(row, 3, it_na)
            self.s_table.resizeRowsToContents()

    def _update_footer(self, media: Optional[MediaInfo], plan: Optional[ExecutionPlan]) -> None:
        if not media or not plan:
            self.est_lbl.setText("Load a video to preview output size & command")
            self.cmd_box.setPlainText("")
            self.copy_cmd_btn.setEnabled(False)
            return

        self.copy_cmd_btn.setEnabled(True)
        sav = media.size_bytes - plan.estimated_output_bytes
        sav_pct = (sav / max(1, media.size_bytes)) * 100.0
        color = "#34D399" if sav_pct >= 10 else ("#93C5FD" if sav_pct >= -5 else "#FBBF24")
        sign = "-" if sav_pct >= 0 else "+"
        kept_a = sum(1 for t in plan.audio_tracks if t.override.keep)
        kept_s = sum(1 for t in plan.subtitle_tracks if t.override.action != "drop")
        self.est_lbl.setText(
            f"<span style='color:#E6EAF2;font-weight:600;'>{format_bytes(media.size_bytes)} → ~{format_bytes(plan.estimated_output_bytes)}</span> "
            f"<span style='color:{color};font-weight:600;'>({sign}{abs(sav_pct):.0f}%)</span>"
            f"<span style='color:#6E7B94;'>  ·  {kept_a} audio · {kept_s} subs</span>"
        )
        self.cmd_box.setPlainText(plan.ffmpeg_command_display)

    # ------------------------------------------------------------------
    # Quick Strip Handlers
    # ------------------------------------------------------------------
    def _emit_overrides(self) -> None:
        self.reset_ov_btn.setVisible(not self._overrides.is_empty())
        self.quick_overrides_changed.emit(
            QuickOverrides(
                resolution_cap=self._overrides.resolution_cap,
                speed_quality=self._overrides.speed_quality,
                use_hardware=self._overrides.use_hardware,
                container=self._overrides.container,
            )
        )

    def _on_quick_res(self, key: str) -> None:
        for k, b in self._res_btns.items():
            b.setChecked(k == key)
        self._overrides.resolution_cap = key
        self._emit_overrides()

    def _on_quick_sq(self, key: str, checked: bool) -> None:
        if checked:
            for k, b in self._sq_btns.items():
                b.setChecked(k == key)
            self._overrides.speed_quality = key
        else:
            self._overrides.speed_quality = None
        self._emit_overrides()

    def _on_quick_fmt(self, key: str) -> None:
        for k, b in self._fmt_btns.items():
            b.setChecked(k == key)
        self._overrides.container = key
        self._emit_overrides()

    def _on_quick_gpu(self, checked: bool) -> None:
        self._overrides.use_hardware = checked
        self._emit_overrides()

    def _reset_overrides(self) -> None:
        self._overrides = QuickOverrides()
        self._emit_overrides()

    # ------------------------------------------------------------------
    # Inspector Form Handlers
    # ------------------------------------------------------------------
    def _on_video_codec_changed(self) -> None:
        if self._syncing:
            return
        codec = self.v_codec.currentData()
        self._config.video.codec = codec
        self._overrides.use_hardware = None
        if codec == "libsvtav1":
            self._config.video.encoder_preset = "6"
            if self._config.video.crf < 22:
                self._config.video.crf = 26
        elif codec == "libx265":
            self._config.video.encoder_preset = "medium"
            if self._config.video.crf > 25:
                self._config.video.crf = 21
        elif codec == "libx264":
            self._config.video.encoder_preset = "medium"
        self._populate_speed_presets(codec, self._config.video.encoder_preset)
        self.v_crf_slider.blockSignals(True)
        self.v_crf_slider.setValue(self._config.video.crf)
        self.v_crf_slider.blockSignals(False)
        self._update_video_visibility()
        self.quick_overrides_changed.emit(self._overrides)
        self.config_changed.emit()

    def _on_rc_changed(self) -> None:
        if self._syncing:
            return
        self._config.video.rate_control = self.v_rc.currentData()
        self._update_video_visibility()
        self.config_changed.emit()

    def _on_crf_changed(self, val: int) -> None:
        codec = self.v_codec.currentData() or "libx265"
        self.v_crf_val.setText(f"{'QP' if 'vaapi' in codec else 'CRF'} {val}")
        self.v_crf_hint.setText(f"·  {_crf_label(val, codec)}")
        if self._syncing:
            return
        self._config.video.crf = val
        self._overrides.speed_quality = None
        self.quick_overrides_changed.emit(self._overrides)
        self.config_changed.emit()

    def _emit_video_change(self) -> None:
        if self._syncing:
            return
        v = self._config.video
        v.bitrate_kbps = self.v_bitrate.value()
        v.target_size_mb = self.v_target_mb.value()
        v.encoder_preset = self.v_preset.currentData() or "medium"
        v.fps = self.v_fps.currentData() or "source"
        v.tune = self.v_tune.currentData() or "none"
        v.hdr_mode = self.v_hdr.currentData() or "preserve"
        v.ten_bit = self.v_tenbit.isChecked()
        self.config_changed.emit()

    def _emit_audio_rules(self) -> None:
        if self._syncing:
            return
        a = self._config.audio
        a.policy = self.a_policy.currentData() or "smart_compact"
        a.keep_languages = [x.strip() for x in self.a_langs.text().split(",") if x.strip()]
        a.transcode_codec = self.a_codec.currentData() or "libopus"
        a.stereo_bitrate_kbps = self.a_stereo_br.value()
        a.surround_bitrate_kbps = self.a_surround_br.value()
        a.huge_bitrate_threshold_kbps = self.a_huge_thr.value()
        a.downmix_surround_to_stereo = self.a_downmix.isChecked()
        self.config_changed.emit()

    def _emit_sub_rules(self) -> None:
        if self._syncing:
            return
        s = self._config.subtitles
        s.policy = self.s_policy.currentData() or "smart_text"
        s.keep_languages = [x.strip() for x in self.s_langs.text().split(",") if x.strip()]
        s.ocr_bitmap_to_srt = self.s_ocr_enable.isChecked()
        s.ocr_engine = self.s_ocr_engine.currentData() or "codex"
        s.ocr_batch_size = self.s_batch_size.value()
        s.ocr_context_lines = self.s_ctx_lines.value()
        s.ocr_model = self.s_ocr_model.text().strip()
        s.keep_forced_any_language = self.s_keep_forced.isChecked()
        self.config_changed.emit()

    def _emit_manual_crop(self) -> None:
        if self._syncing:
            return
        w, h, x, y = self.c_w.value(), self.c_h.value(), self.c_x.value(), self.c_y.value()
        self._config.filters.crop = CropRect(x=x, y=y, w=w, h=h) if (w > 0 and h > 0) else None
        self.config_changed.emit()

    def _clear_manual_crop(self) -> None:
        self._syncing = True
        for sp in (self.c_w, self.c_h, self.c_x, self.c_y):
            sp.setValue(0)
        self._syncing = False
        self._config.filters.crop = None
        self.config_changed.emit()

    def _emit_filter_output(self) -> None:
        if self._syncing:
            return
        f = self._config.filters
        f.auto_crop = self.f_autocrop.isChecked()
        f.deinterlace = self.f_deint.currentData() or "auto"
        f.denoise = self.f_denoise.currentData() or "off"

        o = self._config.output
        o.output_dir = self.o_dir.text().strip()
        o.filename_template = self.o_tmpl.text().strip() or "{name}.{res}.{codec}"
        o.keep_chapters = self.o_chapters.isChecked()
        o.keep_metadata = self.o_meta.isChecked()
        o.overwrite_existing = self.o_overwrite.isChecked()
        o.extra_ffmpeg_args = self.o_extra.text().strip()
        self.config_changed.emit()

    def _pick_output_dir(self) -> None:
        folder = QFileDialog.getExistingDirectory(self, "Choose Output Folder", self.o_dir.text() or "")
        if folder:
            self.o_dir.setText(folder)
            self._emit_filter_output()

    def _emit_audio_track_ov(
        self,
        stream_index: int,
        base: AudioTrackOverride,
        keep: Optional[bool] = None,
        codec: Optional[str] = None,
    ) -> None:
        if self._syncing:
            return
        self.audio_override_changed.emit(
            stream_index,
            AudioTrackOverride(
                stream_index=stream_index,
                keep=base.keep if keep is None else keep,
                codec=base.codec if codec is None else codec,
                bitrate_kbps=base.bitrate_kbps,
                channels=base.channels,
                is_default=base.is_default,
                title=base.title,
            ),
        )

    def _emit_sub_track_ov(
        self,
        stream_index: int,
        base: SubtitleTrackOverride,
        action: Optional[str] = None,
    ) -> None:
        if self._syncing:
            return
        self.subtitle_override_changed.emit(
            stream_index,
            SubtitleTrackOverride(
                stream_index=stream_index,
                action=base.action if action is None else action,
                is_default=base.is_default,
                is_forced=base.is_forced,
                title=base.title,
            ),
        )

    def _copy_ffmpeg_cmd(self) -> None:
        if self._plan:
            QApplication.clipboard().setText(self._plan.ffmpeg_command_display)
            self.copy_cmd_btn.setText("Copied ✓")
            from PySide6.QtCore import QTimer
            QTimer.singleShot(1600, lambda: self.copy_cmd_btn.setText("Copy FFmpeg"))
