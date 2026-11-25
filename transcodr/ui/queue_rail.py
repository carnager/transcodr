from __future__ import annotations

from typing import Optional

from PySide6.QtCore import Qt, Signal
from PySide6.QtWidgets import (
    QFrame,
    QHBoxLayout,
    QLabel,
    QProgressBar,
    QPushButton,
    QScrollArea,
    QVBoxLayout,
    QWidget,
)

from ..models import TranscodeJob, format_bytes, format_duration
from .theme import make_chip, set_chip


class QueueRowWidget(QFrame):
    clicked = Signal(str)
    remove_clicked = Signal(str)

    def __init__(self, job: TranscodeJob, selected: bool = False, parent=None) -> None:
        super().__init__(parent)
        self.job_id = job.id
        self.setObjectName("QueueRow")
        self.setProperty("selected", "true" if selected else "false")
        self.setCursor(Qt.PointingHandCursor)

        outer = QVBoxLayout(self)
        outer.setContentsMargins(10, 7, 10, 7)
        outer.setSpacing(5)

        row = QHBoxLayout()
        row.setSpacing(10)

        # Left: Filename + Source info
        info_col = QVBoxLayout()
        info_col.setContentsMargins(0, 0, 0, 0)
        info_col.setSpacing(1)

        self.name_lbl = QLabel(job.media.file_name)
        self.name_lbl.setStyleSheet("font-size: 13px; font-weight: 500; color: #EEF2F7;")
        self.name_lbl.setToolTip(job.source_path)
        info_col.addWidget(self.name_lbl)

        self.meta_lbl = QLabel("")
        self.meta_lbl.setObjectName("Muted")
        info_col.addWidget(self.meta_lbl)
        row.addLayout(info_col, 1)

        # Right: Target summary + status chip + remove button
        self.target_lbl = QLabel("")
        self.target_lbl.setObjectName("Mono")
        row.addWidget(self.target_lbl)

        self.status_chip = make_chip("Queued", "neutral")
        row.addWidget(self.status_chip)

        self.rm_btn = QPushButton("✕")
        self.rm_btn.setProperty("variant", "subtle")
        self.rm_btn.setFixedSize(24, 24)
        self.rm_btn.setToolTip("Remove from queue")
        self.rm_btn.clicked.connect(lambda: self.remove_clicked.emit(self.job_id))
        row.addWidget(self.rm_btn)

        outer.addLayout(row)

        # Progress bar + live speed/ETA (only visible when running)
        self.prog_wrap = QWidget()
        pl = QHBoxLayout(self.prog_wrap)
        pl.setContentsMargins(0, 0, 0, 0)
        pl.setSpacing(8)
        self.pbar = QProgressBar()
        self.pbar.setRange(0, 100)
        self.pbar.setTextVisible(False)
        self.pbar.setFixedHeight(5)
        pl.addWidget(self.pbar, 1)
        self.detail_lbl = QLabel("")
        self.detail_lbl.setObjectName("Subtle")
        pl.addWidget(self.detail_lbl)
        self.prog_wrap.hide()
        outer.addWidget(self.prog_wrap)

        self.update_from_job(job, selected)

    def mousePressEvent(self, event) -> None:
        self.clicked.emit(self.job_id)
        super().mousePressEvent(event)

    def update_from_job(self, job: TranscodeJob, selected: bool) -> None:
        self.setProperty("selected", "true" if selected else "false")
        self.style().unpolish(self)
        self.style().polish(self)

        m = job.media
        fname = m.file_name if len(m.file_name) <= 44 else m.file_name[:41] + "…"
        self.name_lbl.setText(fname)

        res = f"{m.video.height}p {m.video.codec.upper()}" if m.video else "Audio"
        self.meta_lbl.setText(f"{res} · {format_bytes(m.size_bytes)} · {format_duration(m.duration_sec)}")

        ov_res = job.quick_overrides.resolution_cap or job.config.video.resolution_cap
        ov_fmt = (job.quick_overrides.container or job.config.output.container).upper()
        codec_short = job.config.video.codec.replace("libsvt", "").replace("lib", "")
        if job.quick_overrides.use_hardware:
            codec_short = "vaapi"
        self.target_lbl.setText(f"→ {ov_res} · {codec_short} · {ov_fmt}")

        st = job.status
        chip_map = {
            "queued": ("Queued", "neutral"),
            "analyzing": ("Analyzing", "warn"),
            "extracting_subs": ("Subs", "accent"),
            "ocr_subs": ("AI OCR", "accent"),
            "encoding": (f"{job.progress.percent:.0f}%", "accent"),
            "completed": ("Done", "success"),
            "failed": ("Failed", "danger"),
            "cancelled": ("Stopped", "warn"),
        }
        c_text, c_style = chip_map.get(st, (st.title(), "neutral"))
        if st == "completed" and job.output_size_bytes > 0 and m.size_bytes > 0:
            sav = ((m.size_bytes - job.output_size_bytes) / m.size_bytes) * 100.0
            c_text = f"Done ({'-' if sav >= 0 else '+'}{abs(sav):.0f}%)"
        set_chip(self.status_chip, c_text, c_style)

        active = st in ("encoding", "ocr_subs", "extracting_subs")
        self.prog_wrap.setVisible(active)
        if active:
            self.pbar.setValue(int(job.progress.percent))
            if job.progress.ocr_detail:
                self.detail_lbl.setText(job.progress.ocr_detail)
            else:
                parts = []
                if job.progress.fps > 0:
                    parts.append(f"{job.progress.fps:.0f} fps")
                if job.progress.speed:
                    parts.append(job.progress.speed)
                if job.progress.eta_sec is not None:
                    parts.append(f"ETA {format_duration(job.progress.eta_sec)}")
                self.detail_lbl.setText(" · ".join(parts) or job.progress.stage)
        elif st == "completed" and job.output_size_bytes > 0:
            self.target_lbl.setText(f"→ {format_bytes(job.output_size_bytes)}")
        elif st == "failed" and job.error:
            self.meta_lbl.setText(f"Error: {job.error.splitlines()[0][:85]}")

        self.rm_btn.setEnabled(not active)


class QueueRailWidget(QFrame):
    """Clean horizontal Queue tray situated below the Preview stage."""

    add_files_clicked = Signal()
    add_folder_clicked = Signal()
    job_selected = Signal(str)
    job_removed = Signal(str)
    start_queue_clicked = Signal()
    pause_queue_clicked = Signal()
    stop_queue_clicked = Signal()
    apply_preset_all_clicked = Signal()
    clear_done_clicked = Signal()

    def __init__(self, parent=None) -> None:
        super().__init__(parent)
        self.setObjectName("Surface")
        self.setMinimumHeight(110)
        self._rows: dict[str, QueueRowWidget] = {}

        root = QVBoxLayout(self)
        root.setContentsMargins(12, 9, 12, 9)
        root.setSpacing(6)

        # Compact Queue Header Bar
        hdr = QHBoxLayout()
        hdr.setSpacing(8)
        self.title_lbl = QLabel("QUEUE")
        self.title_lbl.setObjectName("SectionLabel")
        hdr.addWidget(self.title_lbl)

        self.summary_lbl = QLabel("")
        self.summary_lbl.setObjectName("Muted")
        hdr.addWidget(self.summary_lbl)

        hdr.addStretch(1)

        self.batch_btn = QPushButton("Apply Settings to All")
        self.batch_btn.setProperty("variant", "subtle")
        self.batch_btn.hide()
        self.batch_btn.clicked.connect(self.apply_preset_all_clicked.emit)
        hdr.addWidget(self.batch_btn)

        self.pause_btn = QPushButton("Pause")
        self.pause_btn.setProperty("toggle", "true")
        self.pause_btn.setCheckable(True)
        self.pause_btn.hide()
        self.pause_btn.clicked.connect(self.pause_queue_clicked.emit)
        hdr.addWidget(self.pause_btn)

        self.stop_btn = QPushButton("Stop")
        self.stop_btn.setProperty("variant", "danger")
        self.stop_btn.hide()
        self.stop_btn.clicked.connect(self.stop_queue_clicked.emit)
        hdr.addWidget(self.stop_btn)

        self.clear_done_btn = QPushButton("Clear Done")
        self.clear_done_btn.setProperty("variant", "subtle")
        self.clear_done_btn.hide()
        self.clear_done_btn.clicked.connect(self.clear_done_clicked.emit)
        hdr.addWidget(self.clear_done_btn)

        root.addLayout(hdr)

        # Scrollable queue list
        self.scroll = QScrollArea()
        self.scroll.setWidgetResizable(True)
        self.scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        self.scroll.setFrameShape(QFrame.NoFrame)
        self.list_container = QWidget()
        self.list_layout = QVBoxLayout(self.list_container)
        self.list_layout.setContentsMargins(0, 0, 2, 0)
        self.list_layout.setSpacing(5)
        self.list_layout.addStretch(1)
        self.scroll.setWidget(self.list_container)
        root.addWidget(self.scroll, 1)

        self.hide()

    def sync_jobs(self, jobs: list[TranscodeJob], selected_id: Optional[str], running: bool, paused: bool) -> None:
        self.setVisible(len(jobs) > 0)
        if not jobs:
            return

        total_bytes = sum(j.media.size_bytes for j in jobs)
        done_n = sum(1 for j in jobs if j.status == "completed")
        self.title_lbl.setText(f"QUEUE · {len(jobs)}")
        self.summary_lbl.setText(
            f"{format_bytes(total_bytes)} total" + (f" · {done_n} done" if done_n else "")
        )

        existing_ids = set(self._rows.keys())
        new_ids = {j.id for j in jobs}
        for stale in existing_ids - new_ids:
            w = self._rows.pop(stale)
            self.list_layout.removeWidget(w)
            w.hide()
            w.setParent(None)
            w.deleteLater()

        if self.list_layout.count() > 0:
            item = self.list_layout.takeAt(self.list_layout.count() - 1)
            del item

        for idx, job in enumerate(jobs):
            if job.id not in self._rows:
                w = QueueRowWidget(job, selected=(job.id == selected_id))
                w.clicked.connect(self.job_selected.emit)
                w.remove_clicked.connect(self.job_removed.emit)
                self._rows[job.id] = w
                self.list_layout.insertWidget(idx, w)
            else:
                self._rows[job.id].update_from_job(job, selected=(job.id == selected_id))

        self.list_layout.addStretch(1)

        self.batch_btn.setVisible(len(jobs) > 1 and not running)
        self.pause_btn.setVisible(running)
        self.pause_btn.setChecked(paused)
        self.pause_btn.setText("Resume" if paused else "Pause")
        self.stop_btn.setVisible(running)
        self.clear_done_btn.setVisible(done_n > 0)

    def refresh_single_job(self, job: TranscodeJob, selected_id: Optional[str]) -> None:
        w = self._rows.get(job.id)
        if w:
            w.update_from_job(job, selected=(job.id == selected_id))
