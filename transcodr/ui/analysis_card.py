from __future__ import annotations

from typing import Optional

from PySide6.QtCore import Signal
from PySide6.QtWidgets import QFrame, QHBoxLayout, QLabel, QPushButton, QVBoxLayout, QWidget

from ..models import AnalysisRecommendation, format_bytes
from .theme import make_chip, set_chip


class AnalysisCardWidget(QFrame):
    """Compact, calm Smart Analysis strip with expandable details and optional Codex AI advisor."""

    analyze_requested = Signal(bool)  # use_ai
    apply_recommended = Signal()

    def __init__(self, has_codex: bool = False, parent=None) -> None:
        super().__init__(parent)
        self.setObjectName("Surface")
        self._has_codex = has_codex
        self._rec: Optional[AnalysisRecommendation] = None
        self._expanded = False

        root = QVBoxLayout(self)
        root.setContentsMargins(12, 9, 12, 9)
        root.setSpacing(6)

        # Single-line compact header
        top = QHBoxLayout()
        top.setSpacing(8)

        self.verdict_chip = make_chip("SMART", "accent")
        top.addWidget(self.verdict_chip)

        self.headline_lbl = QLabel("Run analysis to check compression headroom and optimal settings.")
        self.headline_lbl.setStyleSheet("font-size: 13px; font-weight: 500; color: #E6EAF2;")
        self.headline_lbl.setWordWrap(False)
        top.addWidget(self.headline_lbl, 1)

        self.apply_btn = QPushButton("Apply")
        self.apply_btn.setProperty("variant", "primary")
        self.apply_btn.hide()
        self.apply_btn.clicked.connect(self.apply_recommended.emit)
        top.addWidget(self.apply_btn)

        self.details_btn = QPushButton("Details ▾")
        self.details_btn.setProperty("variant", "subtle")
        self.details_btn.hide()
        self.details_btn.clicked.connect(self._toggle_details)
        top.addWidget(self.details_btn)

        self.ai_btn = QPushButton("Ask Codex")
        self.ai_btn.setProperty("variant", "subtle")
        self.ai_btn.setVisible(has_codex)
        self.ai_btn.setToolTip("Consult Codex CLI for a tailored second opinion on codec, CRF & audio/subs")
        self.ai_btn.clicked.connect(lambda: self.analyze_requested.emit(True))
        top.addWidget(self.ai_btn)

        self.analyze_btn = QPushButton("Analyze")
        self.analyze_btn.setProperty("variant", "subtle")
        self.analyze_btn.clicked.connect(lambda: self.analyze_requested.emit(False))
        top.addWidget(self.analyze_btn)

        root.addLayout(top)

        # Collapsible details body
        self.details_box = QWidget()
        dl = QVBoxLayout(self.details_box)
        dl.setContentsMargins(2, 4, 2, 2)
        dl.setSpacing(6)

        self.reasons_lbl = QLabel("")
        self.reasons_lbl.setObjectName("Muted")
        self.reasons_lbl.setWordWrap(True)
        dl.addWidget(self.reasons_lbl)

        self.ai_notes_lbl = QLabel("")
        self.ai_notes_lbl.setWordWrap(True)
        self.ai_notes_lbl.setStyleSheet(
            "background-color: #181D29; border: 1px solid #2A3245; "
            "border-radius: 6px; padding: 7px 10px; color: #D7E2F8; font-size: 12px;"
        )
        self.ai_notes_lbl.hide()
        dl.addWidget(self.ai_notes_lbl)

        self.details_box.hide()
        root.addWidget(self.details_box)

        self.hide()

    def set_has_media(self, enabled: bool) -> None:
        self.setVisible(enabled)
        self.analyze_btn.setEnabled(enabled)
        self.ai_btn.setEnabled(enabled and self._has_codex)
        if not enabled:
            self.clear()

    def clear(self) -> None:
        self._rec = None
        self._expanded = False
        set_chip(self.verdict_chip, "SMART", "accent")
        self.headline_lbl.setText("Analyze file to inspect codec headroom, black bars, audio bloat & subtitles.")
        self.details_box.hide()
        self.details_btn.hide()
        self.ai_notes_lbl.hide()
        self.apply_btn.hide()

    def set_busy(self, status_text: str) -> None:
        self.show()
        set_chip(self.verdict_chip, "ANALYZING", "warn")
        self.headline_lbl.setText(status_text)
        self.analyze_btn.setEnabled(False)
        self.ai_btn.setEnabled(False)
        self.apply_btn.hide()

    def set_recommendation(self, rec: Optional[AnalysisRecommendation]) -> None:
        self._rec = rec
        self.analyze_btn.setEnabled(True)
        self.ai_btn.setEnabled(self._has_codex)

        if rec is None:
            set_chip(self.verdict_chip, "SMART", "accent")
            self.headline_lbl.setText("Click Analyze to inspect bitrate headroom, crop bars, audio & subtitles.")
            self.details_btn.hide()
            self.details_box.hide()
            self.apply_btn.hide()
            return

        if rec.verdict == "transcode":
            set_chip(self.verdict_chip, f"SAVE ~{rec.estimated_savings_pct:.0f}%", "success")
        elif rec.verdict == "copy_video":
            set_chip(self.verdict_chip, "COPY VIDEO", "accent")
        else:
            set_chip(self.verdict_chip, "OPTIMAL", "neutral")

        self.headline_lbl.setText(rec.headline)
        bullet_lines = [f"• {r}" for r in rec.reasons]
        if rec.estimated_output_bytes > 0:
            bullet_lines.append(
                f"• Projected output: ~{format_bytes(rec.estimated_output_bytes)} "
                f"(BPP {rec.bits_per_pixel:.3f} · Complexity {rec.complexity_score}/100)"
            )
        self.reasons_lbl.setText("\n".join(bullet_lines))

        if rec.ai_notes:
            self.ai_notes_lbl.setText(f"Codex Advisor: {rec.ai_notes}")
            self.ai_notes_lbl.show()
            self._expanded = True
        else:
            self.ai_notes_lbl.hide()

        self.apply_btn.show()
        self.details_btn.show()
        self.details_box.setVisible(self._expanded)
        self.details_btn.setText("Details ▴" if self._expanded else "Details ▾")

    def _toggle_details(self) -> None:
        self._expanded = not self._expanded
        self.details_box.setVisible(self._expanded)
        self.details_btn.setText("Details ▴" if self._expanded else "Details ▾")
