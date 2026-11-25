from __future__ import annotations

from pathlib import Path
from typing import Optional

from PySide6.QtCore import Qt
from PySide6.QtGui import QPixmap
from PySide6.QtWidgets import (
    QComboBox,
    QDialog,
    QFileDialog,
    QFrame,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QMessageBox,
    QPushButton,
    QScrollArea,
    QSpinBox,
    QSplitter,
    QTableWidget,
    QTableWidgetItem,
    QVBoxLayout,
    QWidget,
    QHeaderView,
)

from ..models import OcrPreviewResult, SubtitleStreamInfo, SystemCapabilities, format_srt_time, lang_display
from ..sub_ocr import write_srt
from ..worker import OcrPreviewWorker
from .theme import make_badge, set_badge


class OcrInspectDialog(QDialog):
    """Interactive dialog to test-run batched Vision OCR on a bitmap subtitle track and inspect the contact sheet."""

    def __init__(
        self,
        video_path: str,
        stream: SubtitleStreamInfo,
        duration_sec: float,
        caps: SystemCapabilities,
        default_engine: str = "codex",
        default_batch: int = 12,
        default_model: str = "",
        parent=None,
    ) -> None:
        super().__init__(parent)
        self.setWindowTitle(f"Vision Subtitle OCR Inspector — Track #{stream.index} ({lang_display(stream.language)})")
        self.resize(1120, 720)

        self._video_path = video_path
        self._stream = stream
        self._duration_sec = duration_sec
        self._caps = caps
        self._worker: Optional[OcrPreviewWorker] = None
        self._result: Optional[OcrPreviewResult] = None

        root = QVBoxLayout(self)
        root.setContentsMargins(14, 14, 14, 14)
        root.setSpacing(10)

        # Top control bar
        bar = QFrame()
        bar.setObjectName("Surface")
        bl = QHBoxLayout(bar)
        bl.setContentsMargins(12, 8, 12, 8)
        bl.setSpacing(10)

        bl.addWidget(make_badge(f"{stream.codec.upper()} · {stream.language.upper()}", "accent"))
        bl.addWidget(QLabel("Engine:"))
        self.engine_combo = QComboBox()
        engines = [
            ("codex", f"Codex CLI (Vision){'' if caps.tools.get('codex') else ' [missing]'}"),
            ("gemini", f"Gemini CLI{'' if caps.tools.get('gemini') else ' [missing]'}"),
            ("claude", f"Claude CLI{'' if caps.tools.get('claude') else ' [missing]'}"),
            ("tesseract", f"Tesseract (Offline){'' if caps.tools.get('tesseract') else ' [missing]'}"),
        ]
        sel_i = 0
        for i, (val, label) in enumerate(engines):
            self.engine_combo.addItem(label, val)
            if val == default_engine:
                sel_i = i
        self.engine_combo.setCurrentIndex(sel_i)
        bl.addWidget(self.engine_combo)

        bl.addWidget(QLabel("Cues/sheet:"))
        self.batch_spin = QSpinBox()
        self.batch_spin.setRange(4, 25)
        self.batch_spin.setValue(max(4, min(25, default_batch)))
        bl.addWidget(self.batch_spin)

        bl.addWidget(QLabel("Model:"))
        self.model_edit = QLineEdit(default_model)
        self.model_edit.setPlaceholderText("CLI default")
        self.model_edit.setFixedWidth(130)
        bl.addWidget(self.model_edit)

        bl.addStretch(1)

        self.run_btn = QPushButton("▶ Run Batch Preview")
        self.run_btn.setProperty("variant", "primary")
        self.run_btn.clicked.connect(self._run_preview)
        bl.addWidget(self.run_btn)

        self.export_btn = QPushButton("Export Preview SRT…")
        self.export_btn.setEnabled(False)
        self.export_btn.clicked.connect(self._export_srt)
        bl.addWidget(self.export_btn)

        root.addWidget(bar)

        # Status banner
        self.status_lbl = QLabel("Click 'Run Batch Preview' to stitch consecutive subtitle bitmaps into a numbered contact sheet and transcribe them with AI.")
        self.status_lbl.setObjectName("Muted")
        root.addWidget(self.status_lbl)

        # Main splitter: Left = Contact Sheet Image, Right = Transcribed Cues Table
        split = QSplitter(Qt.Horizontal)

        left_card = QFrame()
        left_card.setObjectName("Surface")
        ll = QVBoxLayout(left_card)
        ll.setContentsMargins(10, 8, 10, 8)
        ll.addWidget(QLabel("STITCHED COMPOSITE SHEET SENT TO MODEL", objectName="SectionLabel"))

        self.sheet_scroll = QScrollArea()
        self.sheet_scroll.setWidgetResizable(True)
        self.sheet_img_lbl = QLabel("Composite subtitle sheet will appear here.")
        self.sheet_img_lbl.setAlignment(Qt.AlignCenter)
        self.sheet_img_lbl.setObjectName("Muted")
        self.sheet_scroll.setWidget(self.sheet_img_lbl)
        ll.addWidget(self.sheet_scroll, 1)

        right_card = QFrame()
        right_card.setObjectName("Surface")
        rl = QVBoxLayout(right_card)
        rl.setContentsMargins(10, 8, 10, 8)
        rl.addWidget(QLabel("TRANSCRIBED TEXT SUBTITLES (EDITABLE)", objectName="SectionLabel"))

        self.table = QTableWidget(0, 3)
        self.table.setHorizontalHeaderLabels(["ID", "Timestamp", "Transcribed Text"])
        self.table.horizontalHeader().setSectionResizeMode(0, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(1, QHeaderView.ResizeToContents)
        self.table.horizontalHeader().setSectionResizeMode(2, QHeaderView.Stretch)
        self.table.verticalHeader().setVisible(False)
        self.table.setAlternatingRowColors(True)
        rl.addWidget(self.table, 1)

        split.addWidget(left_card)
        split.addWidget(right_card)
        split.setSizes([580, 520])
        root.addWidget(split, 1)

    def _run_preview(self) -> None:
        if self._worker and self._worker.isRunning():
            return
        self.run_btn.setEnabled(False)
        self.export_btn.setEnabled(False)
        self.status_lbl.setText("Extracting bitmap cues and building composite contact sheet...")
        engine = self.engine_combo.currentData()
        self._worker = OcrPreviewWorker(
            self._video_path,
            self._stream,
            engine=engine,
            batch_size=self.batch_spin.value(),
            model=self.model_edit.text().strip(),
            duration_sec=self._duration_sec,
            parent=self,
        )
        self._worker.status.connect(self.status_lbl.setText)
        self._worker.done.connect(self._on_done)
        self._worker.failed.connect(self._on_failed)
        self._worker.start()

    def _on_done(self, res: OcrPreviewResult) -> None:
        self._result = res
        self.run_btn.setEnabled(True)
        self.export_btn.setEnabled(True)
        extra = f" · {res.notice}" if res.notice else ""
        self.status_lbl.setText(
            f"✓ Transcribed {len(res.cues)} cues in {res.elapsed_ms / 1000:.1f}s using {res.engine.upper()}{extra}"
        )

        pix = QPixmap(res.sheet_path)
        if not pix.isNull():
            # Fit smoothly to ~540px wide while keeping full sharpness
            if pix.width() > 640:
                pix = pix.scaledToWidth(640, Qt.SmoothTransformation)
            self.sheet_img_lbl.setPixmap(pix)

        self.table.setRowCount(len(res.cues))
        for row, cue in enumerate(res.cues):
            id_item = QTableWidgetItem(f"[{cue.id:03d}]")
            id_item.setFlags(id_item.flags() & ~Qt.ItemIsEditable)
            ts_item = QTableWidgetItem(f"{format_srt_time(cue.start_ms)[:8]} → {format_srt_time(cue.end_ms)[:8]}")
            ts_item.setFlags(ts_item.flags() & ~Qt.ItemIsEditable)
            txt_item = QTableWidgetItem(cue.text)
            self.table.setItem(row, 0, id_item)
            self.table.setItem(row, 1, ts_item)
            self.table.setItem(row, 2, txt_item)
        self.table.resizeRowsToContents()

    def _on_failed(self, err: str) -> None:
        self.run_btn.setEnabled(True)
        self.status_lbl.setText(f"✕ OCR preview failed: {err}")

    def _export_srt(self) -> None:
        if not self._result:
            return
        # Sync any user edits in the table back to cues
        for row, cue in enumerate(self._result.cues):
            item = self.table.item(row, 2)
            if item:
                cue.text = item.text()
        out, _ = QFileDialog.getSaveFileName(
            self,
            "Save Preview SRT",
            str(Path(self._video_path).with_suffix(f".{self._stream.language}.preview.srt")),
            "SubRip Subtitles (*.srt)",
        )
        if out:
            write_srt(self._result.cues, Path(out))
            QMessageBox.information(self, "Saved", f"Saved preview SRT to:\n{out}")
