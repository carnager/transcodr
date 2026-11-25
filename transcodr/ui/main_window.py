from __future__ import annotations

import os
from pathlib import Path
from typing import Optional

from PySide6.QtCore import Qt
from PySide6.QtGui import QAction, QDragEnterEvent, QDropEvent, QKeySequence, QShortcut
from PySide6.QtWidgets import (
    QComboBox,
    QFileDialog,
    QFrame,
    QHBoxLayout,
    QInputDialog,
    QLabel,
    QMainWindow,
    QMenu,
    QMessageBox,
    QPlainTextEdit,
    QPushButton,
    QSplitter,
    QVBoxLayout,
    QWidget,
)

from ..capabilities import detect_capabilities
from ..models import (
    AnalysisRecommendation,
    AudioTrackOverride,
    EncodingConfig,
    JobProgress,
    MediaInfo,
    PreviewCompareResult,
    QuickOverrides,
    SubtitleStreamInfo,
    SubtitleTrackOverride,
    SystemCapabilities,
    TranscodeJob,
    format_bytes,
)
from ..planner import apply_quick_overrides, build_execution_plan
from ..presets import PresetStore
from ..probe import VIDEO_EXTENSIONS, scan_video_files
from ..worker import (
    AnalyzeWorker,
    EncodeJobWorker,
    FilmstripWorker,
    FrameWorker,
    PreviewCompareWorker,
    ProbeWorker,
)
from .analysis_card import AnalysisCardWidget
from .inspector_panel import InspectorPanelWidget
from .ocr_dialog import OcrInspectDialog
from .preview_widget import PreviewStageWidget
from .queue_rail import QueueRailWidget


class TranscodrMainWindow(QMainWindow):
    def __init__(self, initial_files: Optional[list[str]] = None) -> None:
        super().__init__()
        self.setWindowTitle("Transcodr")
        self.resize(1380, 840)
        self.setMinimumSize(1040, 660)
        self.setAcceptDrops(True)

        self.caps: SystemCapabilities = detect_capabilities()
        self.preset_store = PresetStore()
        self._active_preset_id: str = self.preset_store.list_presets()[0].id
        self._syncing_preset_combo = False

        self.jobs: list[TranscodeJob] = []
        self.selected_job_id: Optional[str] = None
        self._queue_running: bool = False
        self._queue_paused: bool = False

        # Background workers
        self._probe_worker: Optional[ProbeWorker] = None
        self._analyze_worker: Optional[AnalyzeWorker] = None
        self._frame_worker: Optional[FrameWorker] = None
        self._filmstrip_worker: Optional[FilmstripWorker] = None
        self._preview_worker: Optional[PreviewCompareWorker] = None
        self._encode_worker: Optional[EncodeJobWorker] = None

        self._build_ui()
        self._bind_shortcuts()
        self._reload_preset_combo(self._active_preset_id)

        p0 = self.preset_store.get(self._active_preset_id)
        if p0:
            self.inspector.sync_from_config(p0.config.clone(), QuickOverrides(), None, None)

        if initial_files:
            self._enqueue_paths(initial_files)

    # ------------------------------------------------------------------
    # Unified 2-Pane Studio Layout
    # ------------------------------------------------------------------
    def _build_ui(self) -> None:
        root_widget = QWidget()
        root_widget.setObjectName("CentralRoot")
        self.setCentralWidget(root_widget)

        outer = QVBoxLayout(root_widget)
        outer.setContentsMargins(0, 0, 0, 0)
        outer.setSpacing(0)

        # ---- Sleek Top Toolbar ----
        topbar = QFrame()
        topbar.setObjectName("TopBar")
        topbar.setFixedHeight(52)
        tb = QHBoxLayout(topbar)
        tb.setContentsMargins(16, 8, 16, 8)
        tb.setSpacing(10)

        brand = QLabel("◈ Transcodr")
        brand.setObjectName("BrandTitle")
        tb.addWidget(brand)

        # Hairline divider
        vdiv1 = QFrame()
        vdiv1.setFrameShape(QFrame.VLine)
        vdiv1.setStyleSheet("color: #232836; max-height: 20px;")
        tb.addWidget(vdiv1)

        add_files_btn = QPushButton("+ Files")
        add_files_btn.setProperty("variant", "subtle")
        add_files_btn.setToolTip("Add video files (Ctrl+O)")
        add_files_btn.clicked.connect(self._open_file_dialog)
        tb.addWidget(add_files_btn)

        add_folder_btn = QPushButton("+ Folder")
        add_folder_btn.setProperty("variant", "subtle")
        add_folder_btn.setToolTip("Add all videos from a folder (Ctrl+Shift+O)")
        add_folder_btn.clicked.connect(self._open_folder_dialog)
        tb.addWidget(add_folder_btn)

        tb.addStretch(1)

        # Centered Preset Picker
        preset_lbl = QLabel("Preset")
        preset_lbl.setObjectName("Muted")
        tb.addWidget(preset_lbl)

        self.preset_combo = QComboBox()
        self.preset_combo.setMinimumWidth(260)
        self.preset_combo.setMaximumWidth(340)
        self.preset_combo.currentIndexChanged.connect(self._on_preset_combo_changed)
        tb.addWidget(self.preset_combo)

        self.preset_menu_btn = QPushButton("⋯")
        self.preset_menu_btn.setProperty("variant", "subtle")
        self.preset_menu_btn.setFixedWidth(30)
        self.preset_menu_btn.setToolTip("Save, duplicate, or delete preset")
        self.preset_menu_btn.clicked.connect(self._show_preset_menu)
        tb.addWidget(self.preset_menu_btn)

        tb.addStretch(1)

        # Quiet hardware / status readout with full details in tooltip
        hw_parts = []
        if self.caps.encoders.get("hevc_vaapi") or self.caps.encoders.get("h264_vaapi"):
            hw_parts.append("VAAPI GPU")
        if self.caps.tools.get("codex"):
            hw_parts.append("Codex OCR")
        if self.caps.has_libvmaf:
            hw_parts.append("VMAF")
        self._default_status_text = " · ".join(hw_parts) if hw_parts else f"FFmpeg {self.caps.ffmpeg_version}"
        self.status_lbl = QLabel(self._default_status_text)
        self.status_lbl.setObjectName("Subtle")
        self.status_lbl.setToolTip(
            f"FFmpeg: {self.caps.ffmpeg_version}\n"
            f"GPU: {self.caps.gpu_name or 'None'}\n"
            f"Encoders: {', '.join(k for k, v in self.caps.encoders.items() if v)}\n"
            f"Tools: {', '.join(k for k, v in self.caps.tools.items() if v)}"
        )
        tb.addWidget(self.status_lbl)

        self.log_toggle_btn = QPushButton("Logs")
        self.log_toggle_btn.setProperty("variant", "subtle")
        self.log_toggle_btn.setCheckable(True)
        self.log_toggle_btn.setToolTip("Toggle live FFmpeg & OCR log drawer (Ctrl+L)")
        self.log_toggle_btn.toggled.connect(lambda checked: self.log_drawer.setVisible(checked))
        tb.addWidget(self.log_toggle_btn)

        self.encode_btn = QPushButton("▶ Encode")
        self.encode_btn.setProperty("variant", "primary")
        self.encode_btn.setEnabled(False)
        self.encode_btn.setToolTip("Start encoding queued files (Ctrl+Enter)")
        self.encode_btn.clicked.connect(self._start_queue)
        tb.addWidget(self.encode_btn)

        outer.addWidget(topbar)

        # ---- Clean 2-Column Body ----
        h_split = QSplitter(Qt.Horizontal)
        h_split.setHandleWidth(4)

        # Left Stage: Preview + Compact Analysis Strip + Queue Tray + Optional Log Drawer
        left_wrap = QWidget()
        left_l = QVBoxLayout(left_wrap)
        left_l.setContentsMargins(14, 14, 10, 14)
        left_l.setSpacing(10)

        v_split = QSplitter(Qt.Vertical)
        v_split.setHandleWidth(5)

        # Upper Left: Preview + Smart Analysis Strip
        stage_wrap = QWidget()
        stage_l = QVBoxLayout(stage_wrap)
        stage_l.setContentsMargins(0, 0, 0, 0)
        stage_l.setSpacing(10)

        self.preview_stage = PreviewStageWidget()
        self.preview_stage.add_files_requested.connect(self._open_file_dialog)
        self.preview_stage.add_folder_requested.connect(self._open_folder_dialog)
        self.preview_stage.seek_requested.connect(self._on_seek_requested)
        self.preview_stage.compare_requested.connect(self._on_compare_requested)
        self.preview_stage.trim_changed.connect(self._on_trim_changed)
        stage_l.addWidget(self.preview_stage, 1)

        self.analysis_card = AnalysisCardWidget(has_codex=self.caps.tools.get("codex", False))
        self.analysis_card.analyze_requested.connect(self._run_analysis)
        self.analysis_card.apply_recommended.connect(self._apply_analysis_recommendation)
        stage_l.addWidget(self.analysis_card)

        v_split.addWidget(stage_wrap)

        # Lower Left: Queue Tray (hidden when empty)
        self.queue_rail = QueueRailWidget()
        self.queue_rail.job_selected.connect(self._select_job)
        self.queue_rail.job_removed.connect(self._remove_job)
        self.queue_rail.pause_queue_clicked.connect(self._toggle_pause_queue)
        self.queue_rail.stop_queue_clicked.connect(self._stop_active_job)
        self.queue_rail.apply_preset_all_clicked.connect(self._apply_current_to_all)
        self.queue_rail.clear_done_clicked.connect(self._clear_done_jobs)
        v_split.addWidget(self.queue_rail)

        v_split.setSizes([580, 175])
        v_split.setStretchFactor(0, 3)
        v_split.setStretchFactor(1, 1)
        left_l.addWidget(v_split, 1)

        # Collapsible Live Log Drawer
        self.log_drawer = QFrame()
        self.log_drawer.setObjectName("Surface")
        self.log_drawer.hide()
        ld_l = QVBoxLayout(self.log_drawer)
        ld_l.setContentsMargins(10, 8, 10, 8)
        ld_l.setSpacing(4)
        ld_hdr = QHBoxLayout()
        ld_hdr.addWidget(QLabel("LIVE LOG", objectName="SectionLabel"))
        ld_hdr.addStretch(1)
        clr_log = QPushButton("Clear")
        clr_log.setProperty("variant", "subtle")
        clr_log.clicked.connect(lambda: self.log_text.clear())
        ld_hdr.addWidget(clr_log)
        ld_l.addLayout(ld_hdr)
        self.log_text = QPlainTextEdit()
        self.log_text.setReadOnly(True)
        self.log_text.setMaximumHeight(130)
        self.log_text.setStyleSheet(
            "font-family: 'JetBrains Mono', 'DejaVu Sans Mono', monospace; font-size: 11px; color: #94A3B8;"
        )
        ld_l.addWidget(self.log_text)
        left_l.addWidget(self.log_drawer)

        h_split.addWidget(left_wrap)

        # Right Configuration Drawer
        right_drawer = QFrame()
        right_drawer.setObjectName("RightDrawer")
        right_drawer.setMinimumWidth(410)
        right_drawer.setMaximumWidth(500)
        rl = QVBoxLayout(right_drawer)
        rl.setContentsMargins(0, 0, 0, 0)
        rl.setSpacing(0)

        self.inspector = InspectorPanelWidget(self.caps)
        self.inspector.config_changed.connect(self._on_inspector_config_changed)
        self.inspector.quick_overrides_changed.connect(self._on_quick_overrides_changed)
        self.inspector.audio_override_changed.connect(self._on_audio_override_changed)
        self.inspector.subtitle_override_changed.connect(self._on_subtitle_override_changed)
        self.inspector.ocr_inspect_requested.connect(self._open_ocr_inspector)
        rl.addWidget(self.inspector, 1)

        h_split.addWidget(right_drawer)
        h_split.setSizes([920, 450])
        h_split.setStretchFactor(0, 1)
        h_split.setStretchFactor(1, 0)
        outer.addWidget(h_split, 1)

    def _bind_shortcuts(self) -> None:
        QShortcut(QKeySequence("Ctrl+O"), self, self._open_file_dialog)
        QShortcut(QKeySequence("Ctrl+Shift+O"), self, self._open_folder_dialog)
        QShortcut(QKeySequence("Ctrl+Return"), self, self._start_queue)
        QShortcut(QKeySequence("Ctrl+L"), self, lambda: self.log_toggle_btn.toggle())

    # ------------------------------------------------------------------
    # Top Bar Preset Menu
    # ------------------------------------------------------------------
    def _reload_preset_combo(self, select_id: Optional[str] = None) -> None:
        self._syncing_preset_combo = True
        self.preset_combo.clear()
        presets = self.preset_store.list_presets()
        sel_idx = 0
        for i, p in enumerate(presets):
            self.preset_combo.addItem(p.name, p.id)
            self.preset_combo.setItemData(i, p.description, Qt.ToolTipRole)
            if select_id and p.id == select_id:
                sel_idx = i
        if presets:
            self.preset_combo.setCurrentIndex(sel_idx)
            self.preset_combo.setToolTip(presets[sel_idx].description)
        self._syncing_preset_combo = False

    def _on_preset_combo_changed(self, idx: int) -> None:
        if self._syncing_preset_combo or idx < 0:
            return
        pid = self.preset_combo.itemData(idx)
        preset = self.preset_store.get(pid)
        if not preset:
            return
        self.preset_combo.setToolTip(preset.description)
        self._active_preset_id = preset.id

        job = self._current_job()
        if job:
            job.preset_id = preset.id
            job.config = preset.config.clone()
            job.quick_overrides = QuickOverrides()
            job.audio_overrides.clear()
            job.subtitle_overrides.clear()
            self._refresh_inspector_and_plan()
            if preset.smart_analyze_on_apply and job.analysis is None:
                self._run_analysis(use_ai=False)
        else:
            self.inspector.sync_from_config(preset.config.clone(), QuickOverrides(), None, None)

    def _show_preset_menu(self) -> None:
        menu = QMenu(self)
        menu.setStyleSheet(
            "QMenu { background-color: #161A24; border: 1px solid #2C3448; padding: 4px; border-radius: 6px; }"
            "QMenu::item { padding: 6px 14px; border-radius: 4px; color: #E2E8F0; }"
            "QMenu::item:selected { background-color: #2563EB; color: #FFFFFF; }"
        )
        p = self.preset_store.get(self._active_preset_id)

        act_save = QAction(f"Update '{p.name}'" if p else "Save Preset", self)
        act_save.triggered.connect(self._on_save_preset)
        menu.addAction(act_save)

        act_save_as = QAction("Save As New Preset…", self)
        act_save_as.triggered.connect(self._on_save_preset_as)
        menu.addAction(act_save_as)

        if p and not p.is_built_in:
            menu.addSeparator()
            act_del = QAction(f"Delete '{p.name}'", self)
            act_del.triggered.connect(lambda: self._on_delete_preset(p.id))
            menu.addAction(act_del)

        pos = self.preset_menu_btn.mapToGlobal(self.preset_menu_btn.rect().bottomRight())
        menu.exec(pos)

    def _merged_effective_config(self) -> EncodingConfig:
        job = self._current_job()
        if job:
            cfg = job.config.clone()
            eff_v, eff_c = apply_quick_overrides(cfg, job.quick_overrides, self.caps)
            cfg.video = eff_v
            cfg.output.container = eff_c
            return cfg
        p = self.preset_store.get(self._active_preset_id) or self.preset_store.list_presets()[0]
        return p.config.clone()

    def _on_save_preset(self) -> None:
        p = self.preset_store.get(self._active_preset_id)
        if not p:
            return
        p.config = self._merged_effective_config()
        self.preset_store.save_preset(p)
        job = self._current_job()
        if job:
            job.config = p.config.clone()
            job.quick_overrides = QuickOverrides()
            self._refresh_inspector_and_plan()
        self.status_lbl.setText(f"Saved '{p.name}'")

    def _on_save_preset_as(self) -> None:
        name, ok = QInputDialog.getText(self, "Save Custom Preset", "Preset name:")
        if not ok or not name.strip():
            return
        desc, _ = QInputDialog.getText(self, "Preset Description", "Short description (optional):", text="Custom encoding preset")
        new_p = self.preset_store.create_preset(name.strip(), desc.strip(), self._merged_effective_config())
        self._active_preset_id = new_p.id
        self._reload_preset_combo(new_p.id)
        job = self._current_job()
        if job:
            job.preset_id = new_p.id
            job.config = new_p.config.clone()
            job.quick_overrides = QuickOverrides()
            self._refresh_inspector_and_plan()
        self.status_lbl.setText(f"Created '{new_p.name}'")

    def _on_delete_preset(self, preset_id: str) -> None:
        p = self.preset_store.get(preset_id)
        if not p or p.is_built_in:
            return
        if QMessageBox.question(self, "Delete Preset", f"Delete preset '{p.name}'?") != QMessageBox.Yes:
            return
        if self.preset_store.delete_preset(preset_id):
            first = self.preset_store.list_presets()[0]
            self._active_preset_id = first.id
            self._reload_preset_combo(first.id)
            self.status_lbl.setText("Preset deleted")

    # ------------------------------------------------------------------
    # Drag & Drop + File Selection
    # ------------------------------------------------------------------
    def dragEnterEvent(self, event: QDragEnterEvent) -> None:
        if event.mimeData().hasUrls():
            event.acceptProposedAction()

    def dropEvent(self, event: QDropEvent) -> None:
        paths: list[str] = []
        for url in event.mimeData().urls():
            p = url.toLocalFile()
            if not p:
                continue
            if os.path.isdir(p):
                paths.extend(scan_video_files(p))
            elif os.path.isfile(p):
                paths.append(p)
        if paths:
            self._enqueue_paths(paths)

    def _open_file_dialog(self) -> None:
        exts = " ".join(f"*{e}" for e in sorted(VIDEO_EXTENSIONS))
        files, _ = QFileDialog.getOpenFileNames(
            self,
            "Add Video Files",
            str(Path.home()),
            f"Video Files ({exts});;All Files (*)",
        )
        if files:
            self._enqueue_paths(files)

    def _open_folder_dialog(self) -> None:
        folder = QFileDialog.getExistingDirectory(self, "Add Folder of Videos", str(Path.home()))
        if folder:
            found = scan_video_files(folder)
            if not found:
                QMessageBox.information(self, "No Videos Found", f"No supported video files were found in:\n{folder}")
                return
            self._enqueue_paths(found)

    def _enqueue_paths(self, paths: list[str]) -> None:
        existing = {j.source_path for j in self.jobs if j.status not in ("completed", "cancelled")}
        fresh = [str(Path(p).resolve()) for p in paths if str(Path(p).resolve()) not in existing]
        if not fresh:
            return
        self.status_lbl.setText(f"Probing {len(fresh)} file(s)…")
        self._probe_worker = ProbeWorker(fresh, parent=self)
        self._probe_worker.probed.connect(self._on_media_probed)
        self._probe_worker.failed.connect(lambda p, e: self._append_log(f"[PROBE ERROR] {Path(p).name}: {e}"))
        self._probe_worker.finished_all.connect(
            lambda: (self.status_lbl.setText(self._default_status_text), self._sync_encode_cta())
        )
        self._probe_worker.start()

    def _on_media_probed(self, media: MediaInfo) -> None:
        preset = self.preset_store.get(self._active_preset_id) or self.preset_store.list_presets()[0]
        job = TranscodeJob(
            source_path=media.path,
            media=media,
            preset_id=preset.id,
            config=preset.config.clone(),
        )
        self.jobs.append(job)
        self.queue_rail.sync_jobs(self.jobs, self.selected_job_id or job.id, self._queue_running, self._queue_paused)
        self._sync_encode_cta()

        if self.selected_job_id is None or len(self.jobs) == 1:
            self._select_job(job.id, auto_analyze=preset.smart_analyze_on_apply)

    # ------------------------------------------------------------------
    # Job Selection & Refresh
    # ------------------------------------------------------------------
    def _current_job(self) -> Optional[TranscodeJob]:
        if not self.selected_job_id:
            return None
        for j in self.jobs:
            if j.id == self.selected_job_id:
                return j
        return None

    def _sync_encode_cta(self) -> None:
        runnable = sum(1 for j in self.jobs if j.status in ("queued", "failed", "cancelled"))
        self.encode_btn.setEnabled(runnable > 0 and not self._queue_running)
        if self._queue_running:
            self.encode_btn.setText("Encoding…")
        elif runnable > 1:
            self.encode_btn.setText(f"▶ Encode ({runnable})")
        else:
            self.encode_btn.setText("▶ Encode")

    def _select_job(self, job_id: str, auto_analyze: bool = False) -> None:
        self.selected_job_id = job_id or None
        job = self._current_job()
        self.queue_rail.sync_jobs(self.jobs, self.selected_job_id, self._queue_running, self._queue_paused)
        self._sync_encode_cta()

        if job is None:
            self.preview_stage.set_media(None)
            self.analysis_card.set_has_media(False)
            p0 = self.preset_store.get(self._active_preset_id)
            if p0:
                self.inspector.sync_from_config(p0.config.clone(), QuickOverrides(), None, None)
            return

        self._active_preset_id = job.preset_id
        self._reload_preset_combo(job.preset_id)
        self.preview_stage.set_media(
            job.media,
            trim_start=job.config.filters.trim_start_sec,
            trim_end=job.config.filters.trim_end_sec,
        )
        self.analysis_card.set_has_media(True)
        self.analysis_card.set_recommendation(job.analysis)
        self._refresh_inspector_and_plan()

        if job.media.video is not None:
            init_ts = min(job.media.duration_sec * 0.25, max(0.0, job.media.duration_sec - 1.0))
            self._request_frame(job.media.path, init_ts)
            self._request_filmstrip(job.media)

        if auto_analyze and job.analysis is None:
            self._run_analysis(use_ai=False)

    def _remove_job(self, job_id: str) -> None:
        self.jobs = [j for j in self.jobs if j.id != job_id]
        if self.selected_job_id == job_id:
            next_id = self.jobs[0].id if self.jobs else ""
            self.selected_job_id = None
            self._select_job(next_id)
        else:
            self.queue_rail.sync_jobs(self.jobs, self.selected_job_id, self._queue_running, self._queue_paused)
            self._sync_encode_cta()

    def _clear_done_jobs(self) -> None:
        self.jobs = [j for j in self.jobs if j.status != "completed"]
        if self.selected_job_id and not any(j.id == self.selected_job_id for j in self.jobs):
            self.selected_job_id = self.jobs[0].id if self.jobs else None
        self._select_job(self.selected_job_id or "")

    def _refresh_inspector_and_plan(self) -> None:
        job = self._current_job()
        if not job:
            return
        detected_crop = job.analysis.detected_crop if job.analysis else None
        plan = build_execution_plan(
            job.media,
            job.config,
            job.quick_overrides,
            job.audio_overrides,
            job.subtitle_overrides,
            self.caps,
            detected_crop=detected_crop,
        )
        self.inspector.sync_from_config(job.config, job.quick_overrides, job.media, plan)
        self.preview_stage.set_crop_overlay(plan.effective_crop)
        self.queue_rail.refresh_single_job(job, self.selected_job_id)

    # ------------------------------------------------------------------
    # Inspector & Quick Overrides
    # ------------------------------------------------------------------
    def _on_quick_overrides_changed(self, overrides: QuickOverrides) -> None:
        job = self._current_job()
        if not job:
            return
        job.quick_overrides = overrides
        self._refresh_inspector_and_plan()

    def _on_inspector_config_changed(self) -> None:
        job = self._current_job()
        if not job:
            return
        self._refresh_inspector_and_plan()

    def _on_audio_override_changed(self, stream_idx: int, ov: AudioTrackOverride) -> None:
        job = self._current_job()
        if not job:
            return
        job.audio_overrides[stream_idx] = ov
        self._refresh_inspector_and_plan()

    def _on_subtitle_override_changed(self, stream_idx: int, ov: SubtitleTrackOverride) -> None:
        job = self._current_job()
        if not job:
            return
        job.subtitle_overrides[stream_idx] = ov
        self._refresh_inspector_and_plan()

    def _apply_current_to_all(self) -> None:
        src_job = self._current_job()
        if not src_job:
            return
        for j in self.jobs:
            if j.id != src_job.id and j.status in ("queued", "failed", "cancelled"):
                j.preset_id = src_job.preset_id
                j.config = src_job.config.clone()
                j.quick_overrides = QuickOverrides(
                    resolution_cap=src_job.quick_overrides.resolution_cap,
                    speed_quality=src_job.quick_overrides.speed_quality,
                    use_hardware=src_job.quick_overrides.use_hardware,
                    container=src_job.quick_overrides.container,
                )
                j.audio_overrides.clear()
                j.subtitle_overrides.clear()
        self.queue_rail.sync_jobs(self.jobs, self.selected_job_id, self._queue_running, self._queue_paused)
        self.status_lbl.setText("Applied settings to all queued files")

    # ------------------------------------------------------------------
    # Smart Analysis
    # ------------------------------------------------------------------
    def _run_analysis(self, use_ai: bool = False) -> None:
        job = self._current_job()
        if not job:
            return
        if self._analyze_worker and self._analyze_worker.isRunning():
            return
        self.analysis_card.set_busy("Analyzing bitrate, black bars, audio & subtitles…")
        self._analyze_worker = AnalyzeWorker(job.id, job.media, job.config, self.caps, use_ai=use_ai, parent=self)
        self._analyze_worker.status.connect(self.analysis_card.set_busy)
        self._analyze_worker.done.connect(self._on_analysis_done)
        self._analyze_worker.failed.connect(self._on_analysis_failed)
        self._analyze_worker.start()

    def _on_analysis_done(self, job_id: str, rec: AnalysisRecommendation) -> None:
        for j in self.jobs:
            if j.id == job_id:
                j.analysis = rec
                break
        if self.selected_job_id == job_id:
            self.analysis_card.set_recommendation(rec)
            self._refresh_inspector_and_plan()

    def _on_analysis_failed(self, job_id: str, err: str) -> None:
        if self.selected_job_id == job_id:
            self.analysis_card.set_recommendation(None)
            self.status_lbl.setText(f"Analysis failed: {err}")

    def _apply_analysis_recommendation(self) -> None:
        job = self._current_job()
        if not job or not job.analysis:
            return
        rec = job.analysis
        for k, val in rec.suggested_video.items():
            if hasattr(job.config.video, k):
                setattr(job.config.video, k, val)
        if rec.detected_crop and job.config.video.codec != "copy":
            job.config.filters.auto_crop = True
            job.config.filters.crop = None
        job.quick_overrides.speed_quality = None
        if rec.suggested_video.get("codec") == "copy":
            job.quick_overrides.use_hardware = None
        self._refresh_inspector_and_plan()
        self.status_lbl.setText("Applied recommended settings")

    # ------------------------------------------------------------------
    # Preview, Filmstrip, Trim, & Compare
    # ------------------------------------------------------------------
    def _request_frame(self, media_path: str, ts: float) -> None:
        self._frame_worker = FrameWorker(media_path, ts, parent=self)
        self._frame_worker.ready.connect(self._on_frame_ready)
        self._frame_worker.start()

    def _on_frame_ready(self, media_path: str, _ts: float, img_path: str) -> None:
        job = self._current_job()
        if job and job.media.path == media_path:
            self.preview_stage.set_frame(img_path)

    def _request_filmstrip(self, media: MediaInfo) -> None:
        self._filmstrip_worker = FilmstripWorker(media, count=8, parent=self)
        self._filmstrip_worker.ready.connect(self._on_filmstrip_ready)
        self._filmstrip_worker.start()

    def _on_filmstrip_ready(self, media_path: str, thumbs: list) -> None:
        job = self._current_job()
        if job and job.media.path == media_path:
            self.preview_stage.set_filmstrip(thumbs)

    def _on_seek_requested(self, ts: float) -> None:
        job = self._current_job()
        if job and job.media.video:
            self._request_frame(job.media.path, ts)

    def _on_trim_changed(self, start_s: Optional[float], end_s: Optional[float]) -> None:
        job = self._current_job()
        if not job:
            return
        job.config.filters.trim_start_sec = start_s
        job.config.filters.trim_end_sec = end_s
        self._refresh_inspector_and_plan()

    def _on_compare_requested(self, ts: float) -> None:
        job = self._current_job()
        if not job or not job.media.video:
            return
        if self._preview_worker and self._preview_worker.isRunning():
            return
        self.preview_stage.set_compare_busy(True, "Encoding 4-second test snippet & computing VMAF…")
        detected_crop = job.analysis.detected_crop if job.analysis else None
        self._preview_worker = PreviewCompareWorker(
            job.media,
            job.config,
            job.quick_overrides,
            self.caps,
            timestamp_sec=ts,
            detected_crop=detected_crop,
            duration_sec=4.0,
            parent=self,
        )
        self._preview_worker.status.connect(lambda m: self.preview_stage.set_compare_busy(True, m))
        self._preview_worker.done.connect(self._on_compare_done)
        self._preview_worker.failed.connect(self._on_compare_failed)
        self._preview_worker.start()

    def _on_compare_done(self, res: PreviewCompareResult) -> None:
        self.preview_stage.show_compare_result(res)

    def _on_compare_failed(self, err: str) -> None:
        self.preview_stage.set_compare_busy(False, f"Compare failed: {err}")

    # ------------------------------------------------------------------
    # OCR Inspector Modal
    # ------------------------------------------------------------------
    def _open_ocr_inspector(self, stream: SubtitleStreamInfo) -> None:
        job = self._current_job()
        if not job:
            return
        dlg = OcrInspectDialog(
            video_path=job.source_path,
            stream=stream,
            duration_sec=job.media.duration_sec,
            caps=self.caps,
            default_engine=job.config.subtitles.ocr_engine,
            default_batch=min(20, job.config.subtitles.ocr_batch_size),
            default_model=job.config.subtitles.ocr_model,
            parent=self,
        )
        dlg.exec()

    # ------------------------------------------------------------------
    # Queue Execution
    # ------------------------------------------------------------------
    def _start_queue(self) -> None:
        if self._queue_running:
            return
        next_job = next((j for j in self.jobs if j.status in ("queued", "failed", "cancelled")), None)
        if not next_job:
            return
        self._queue_running = True
        self._queue_paused = False
        self._run_job(next_job)

    def _run_job(self, job: TranscodeJob) -> None:
        job.error = ""
        job.progress = JobProgress(stage="Starting…", percent=0.0)
        self.queue_rail.sync_jobs(self.jobs, self.selected_job_id, self._queue_running, self._queue_paused)
        self._sync_encode_cta()
        self.status_lbl.setText(f"Encoding {job.media.file_name}…")
        self._append_log(f"=== Starting: {job.media.file_name} ===")

        self._encode_worker = EncodeJobWorker(job, self.caps, parent=self)
        self._encode_worker.status_changed.connect(self._on_job_status)
        self._encode_worker.progress.connect(self._on_job_progress)
        self._encode_worker.log_line.connect(lambda _jid, line: self._append_log(line))
        self._encode_worker.completed.connect(self._on_job_completed)
        self._encode_worker.failed.connect(self._on_job_failed)
        self._encode_worker.start()

    def _toggle_pause_queue(self) -> None:
        if not self._encode_worker or not self._encode_worker.isRunning():
            return
        self._queue_paused = not self._queue_paused
        self._encode_worker.set_paused(self._queue_paused)
        self.queue_rail.sync_jobs(self.jobs, self.selected_job_id, self._queue_running, self._queue_paused)
        self.status_lbl.setText("Paused" if self._queue_paused else "Resumed")

    def _stop_active_job(self) -> None:
        if self._encode_worker and self._encode_worker.isRunning():
            self._queue_running = False
            self._queue_paused = False
            self._encode_worker.cancel()
            self.status_lbl.setText("Stopping…")

    def _find_job(self, job_id: str) -> Optional[TranscodeJob]:
        for j in self.jobs:
            if j.id == job_id:
                return j
        return None

    def _on_job_status(self, job_id: str, status: str) -> None:
        j = self._find_job(job_id)
        if not j:
            return
        j.status = status
        if status == "cancelled":
            self._queue_running = False
            self._queue_paused = False
            self.status_lbl.setText("Stopped")
        self.queue_rail.sync_jobs(self.jobs, self.selected_job_id, self._queue_running, self._queue_paused)
        self._sync_encode_cta()

    def _on_job_progress(self, job_id: str, prog: JobProgress) -> None:
        j = self._find_job(job_id)
        if not j:
            return
        j.progress = prog
        self.queue_rail.refresh_single_job(j, self.selected_job_id)
        if prog.ocr_detail:
            self.status_lbl.setText(prog.ocr_detail[:55])
        else:
            spd = f" · {prog.speed}" if prog.speed else ""
            self.status_lbl.setText(f"{prog.percent:.0f}%{spd}")

    def _on_job_completed(self, job_id: str, out_path: str, out_bytes: int) -> None:
        j = self._find_job(job_id)
        if j:
            j.status = "completed"
            j.output_path = out_path
            j.output_size_bytes = out_bytes
            sav = j.media.size_bytes - out_bytes
            self._append_log(f"=== Done: {Path(out_path).name} ({format_bytes(out_bytes)}, saved {format_bytes(sav)}) ===")
        self._advance_queue()

    def _on_job_failed(self, job_id: str, err: str) -> None:
        j = self._find_job(job_id)
        if j:
            j.status = "failed"
            j.error = err
            self._append_log(f"[ERROR] {j.media.file_name}: {err}")
        self._advance_queue()

    def _advance_queue(self) -> None:
        if not self._queue_running:
            self.queue_rail.sync_jobs(self.jobs, self.selected_job_id, False, False)
            self._sync_encode_cta()
            return
        nxt = next((j for j in self.jobs if j.status == "queued"), None)
        if nxt:
            self._run_job(nxt)
        else:
            self._queue_running = False
            self._queue_paused = False
            self.queue_rail.sync_jobs(self.jobs, self.selected_job_id, False, False)
            self._sync_encode_cta()
            done_n = sum(1 for j in self.jobs if j.status == "completed")
            fail_n = sum(1 for j in self.jobs if j.status == "failed")
            self.status_lbl.setText(f"Done · {done_n} finished" + (f", {fail_n} failed" if fail_n else ""))

    def _append_log(self, text: str) -> None:
        self.log_text.appendPlainText(text)
