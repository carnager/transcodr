from __future__ import annotations

from PySide6.QtCore import Qt
from PySide6.QtGui import QColor, QPalette
from PySide6.QtWidgets import QApplication, QLabel, QPushButton, QSizePolicy

STUDIO_QSS = """
* {
    font-family: "Inter", "Cantarell", "Noto Sans", "Segoe UI", sans-serif;
    font-size: 13px;
    color: #E6EAF2;
    outline: none;
}

QMainWindow, QDialog {
    background-color: #0D0F14;
}

QWidget#CentralRoot {
    background-color: #0D0F14;
}

/* Top Toolbar */
QFrame#TopBar {
    background-color: #13161E;
    border-bottom: 1px solid #222734;
}

/* Main Panes */
QFrame#RightDrawer {
    background-color: #12151C;
    border-left: 1px solid #222734;
}

QFrame#Surface {
    background-color: #141821;
    border: 1px solid #222734;
    border-radius: 10px;
}

QFrame#SoftSurface {
    background-color: #171B25;
    border: 1px solid #252B3A;
    border-radius: 8px;
}

QFrame#SegmentTrack {
    background-color: #0D0F14;
    border: 1px solid #232836;
    border-radius: 7px;
}

QFrame#DropHero {
    background-color: #11141C;
    border: 1.5px dashed #2B3245;
    border-radius: 12px;
}
QFrame#DropHero:hover {
    border-color: #3B82F6;
    background-color: #141925;
}

QSplitter::handle {
    background-color: transparent;
}
QSplitter::handle:hover {
    background-color: rgba(59, 130, 246, 0.45);
}

/* Typography */
QLabel#BrandTitle {
    font-size: 15px;
    font-weight: 700;
    color: #F8FAFC;
    letter-spacing: 0.6px;
}
QLabel#SectionLabel {
    font-size: 11px;
    font-weight: 600;
    color: #717D96;
    letter-spacing: 0.7px;
}
QLabel#Title {
    font-size: 14px;
    font-weight: 600;
    color: #F1F5F9;
}
QLabel#Muted {
    color: #828FA8;
    font-size: 12px;
}
QLabel#Subtle {
    color: #636F87;
    font-size: 11px;
}
QLabel#Mono {
    font-family: "JetBrains Mono", "Fira Code", "DejaVu Sans Mono", monospace;
    font-size: 12px;
    color: #B4C0D4;
}
QLabel#PositiveText {
    color: #34D399;
    font-weight: 600;
    font-size: 12px;
}
QLabel#AccentText {
    color: #60A5FA;
    font-weight: 600;
    font-size: 12px;
}
QLabel#WarnText {
    color: #FBBF24;
    font-weight: 600;
    font-size: 12px;
}

/* Minimal status dots & subtle chips */
QLabel[chip="neutral"] {
    background-color: #1B202C;
    color: #A0ACC2;
    border: 1px solid #2A3142;
    border-radius: 5px;
    padding: 2px 7px;
    font-size: 11px;
    font-weight: 600;
}
QLabel[chip="accent"] {
    background-color: rgba(59, 130, 246, 0.14);
    color: #7BB4FF;
    border: 1px solid rgba(59, 130, 246, 0.28);
    border-radius: 5px;
    padding: 2px 7px;
    font-size: 11px;
    font-weight: 600;
}
QLabel[chip="success"] {
    background-color: rgba(16, 185, 129, 0.14);
    color: #34D399;
    border: 1px solid rgba(16, 185, 129, 0.28);
    border-radius: 5px;
    padding: 2px 7px;
    font-size: 11px;
    font-weight: 600;
}
QLabel[chip="warn"] {
    background-color: rgba(245, 158, 11, 0.14);
    color: #FBBF24;
    border: 1px solid rgba(245, 158, 11, 0.28);
    border-radius: 5px;
    padding: 2px 7px;
    font-size: 11px;
    font-weight: 600;
}
QLabel[chip="danger"] {
    background-color: rgba(239, 68, 68, 0.14);
    color: #F87171;
    border: 1px solid rgba(239, 68, 68, 0.28);
    border-radius: 5px;
    padding: 2px 7px;
    font-size: 11px;
    font-weight: 600;
}

/* Buttons */
QPushButton {
    background-color: #1B202C;
    border: 1px solid #2A3142;
    border-radius: 7px;
    padding: 5px 11px;
    font-weight: 500;
    color: #DCE2EE;
}
QPushButton:hover {
    background-color: #232938;
    border-color: #394259;
}
QPushButton:pressed {
    background-color: #171B25;
}
QPushButton:disabled {
    background-color: #141720;
    color: #505A6E;
    border-color: #1E2330;
}

QPushButton[variant="primary"] {
    background-color: #2563EB;
    border: 1px solid #3B82F6;
    color: #FFFFFF;
    font-weight: 600;
    padding: 6px 14px;
}
QPushButton[variant="primary"]:hover {
    background-color: #3B82F6;
}
QPushButton[variant="primary"]:disabled {
    background-color: #1D2D4C;
    border-color: #253A63;
    color: #6B7FA3;
}

QPushButton[variant="subtle"] {
    background-color: transparent;
    border: 1px solid transparent;
    color: #93A0B8;
    padding: 4px 8px;
}
QPushButton[variant="subtle"]:hover {
    background-color: #1D2230;
    color: #F1F5F9;
}
QPushButton[variant="subtle"]:checked {
    background-color: #222838;
    color: #F8FAFC;
}

QPushButton[variant="danger"] {
    background-color: transparent;
    border: 1px solid rgba(239, 68, 68, 0.35);
    color: #F87171;
}
QPushButton[variant="danger"]:hover {
    background-color: rgba(239, 68, 68, 0.16);
}

/* Segmented Control Buttons (inside SegmentTrack) */
QPushButton[seg="true"] {
    background-color: transparent;
    border: none;
    border-radius: 5px;
    padding: 4px 8px;
    font-size: 12px;
    font-weight: 500;
    color: #828FA8;
}
QPushButton[seg="true"]:hover {
    color: #E2E8F0;
}
QPushButton[seg="true"]:checked {
    background-color: #2563EB;
    color: #FFFFFF;
    font-weight: 600;
}

/* Toggle Chip (e.g. GPU) */
QPushButton[toggle="true"] {
    background-color: #161A24;
    border: 1px solid #282F40;
    border-radius: 6px;
    padding: 4px 10px;
    font-size: 12px;
    font-weight: 500;
    color: #8A97B0;
}
QPushButton[toggle="true"]:hover {
    border-color: #3B4660;
    color: #E2E8F0;
}
QPushButton[toggle="true"]:checked {
    background-color: rgba(59, 130, 246, 0.16);
    border: 1px solid #3B82F6;
    color: #93C5FD;
    font-weight: 600;
}

/* Underline Tabs */
QPushButton[tab="true"] {
    background-color: transparent;
    border: none;
    border-bottom: 2px solid transparent;
    border-radius: 0px;
    padding: 8px 6px;
    font-size: 12px;
    font-weight: 600;
    color: #748099;
}
QPushButton[tab="true"]:hover {
    color: #CBD5E1;
}
QPushButton[tab="true"]:checked {
    color: #F8FAFC;
    border-bottom: 2px solid #3B82F6;
}

/* Inputs */
QLineEdit, QSpinBox, QDoubleSpinBox, QComboBox, QPlainTextEdit, QTextEdit {
    background-color: #0E1118;
    border: 1px solid #262C3B;
    border-radius: 6px;
    padding: 5px 9px;
    color: #EEF2F7;
    selection-background-color: #2563EB;
}
QLineEdit:focus, QSpinBox:focus, QComboBox:focus, QPlainTextEdit:focus {
    border-color: #3B82F6;
}
QComboBox::drop-down {
    border: none;
    width: 22px;
}
QComboBox QAbstractItemView {
    background-color: #161A24;
    border: 1px solid #2E364A;
    selection-background-color: #2563EB;
    selection-color: #FFFFFF;
    padding: 4px;
}

/* Sliders */
QSlider::groove:horizontal {
    height: 4px;
    background: #232938;
    border-radius: 2px;
}
QSlider::sub-page:horizontal {
    background: #3B82F6;
    border-radius: 2px;
}
QSlider::handle:horizontal {
    background: #F8FAFC;
    border: 2px solid #3B82F6;
    width: 13px;
    height: 13px;
    margin: -5px 0;
    border-radius: 7px;
}
QSlider::handle:horizontal:hover {
    background: #BFDBFE;
}

/* Checkboxes */
QCheckBox {
    spacing: 8px;
    color: #CBD5E1;
}
QCheckBox::indicator {
    width: 15px;
    height: 15px;
    border-radius: 4px;
    border: 1px solid #353E54;
    background-color: #0E1118;
}
QCheckBox::indicator:checked {
    background-color: #2563EB;
    border-color: #3B82F6;
}

/* Tables */
QTableWidget {
    background-color: #0F1219;
    alternate-background-color: #131720;
    border: 1px solid #222734;
    border-radius: 7px;
    gridline-color: #1C212E;
}
QTableWidget::item {
    padding: 4px 6px;
}
QTableWidget::item:selected {
    background-color: rgba(59, 130, 246, 0.18);
    color: #F8FAFC;
}
QHeaderView::section {
    background-color: #141821;
    color: #76829B;
    border: none;
    border-bottom: 1px solid #222734;
    padding: 5px 6px;
    font-size: 11px;
    font-weight: 600;
}

/* Queue Row Items */
QFrame#QueueRow {
    background-color: #151923;
    border: 1px solid #222734;
    border-radius: 8px;
}
QFrame#QueueRow:hover {
    background-color: #191E2A;
    border-color: #30384D;
}
QFrame#QueueRow[selected="true"] {
    background-color: #1A2233;
    border: 1px solid #3B82F6;
}

/* Progress Bar */
QProgressBar {
    background-color: #1F2533;
    border: none;
    border-radius: 3px;
    height: 5px;
    text-align: center;
}
QProgressBar::chunk {
    background-color: #3B82F6;
    border-radius: 3px;
}

/* ScrollAreas */
QScrollArea {
    background: transparent;
    border: none;
}
QScrollBar:vertical {
    background: transparent;
    width: 7px;
    margin: 2px;
}
QScrollBar::handle:vertical {
    background: #2A3142;
    border-radius: 3px;
    min-height: 28px;
}
QScrollBar::handle:vertical:hover {
    background: #3D4760;
}
QScrollBar::add-line:vertical, QScrollBar::sub-line:vertical,
QScrollBar::add-line:horizontal, QScrollBar::sub-line:horizontal {
    width: 0px;
    height: 0px;
}

QToolTip {
    background-color: #1B202C;
    color: #F1F5F9;
    border: 1px solid #333C52;
    padding: 5px 8px;
    border-radius: 6px;
}
"""


def apply_studio_theme(app: QApplication) -> None:
    app.setStyle("Fusion")
    pal = QPalette()
    pal.setColor(QPalette.Window, QColor("#0D0F14"))
    pal.setColor(QPalette.WindowText, QColor("#E6EAF2"))
    pal.setColor(QPalette.Base, QColor("#0E1118"))
    pal.setColor(QPalette.AlternateBase, QColor("#141821"))
    pal.setColor(QPalette.Text, QColor("#E6EAF2"))
    pal.setColor(QPalette.Button, QColor("#1B202C"))
    pal.setColor(QPalette.ButtonText, QColor("#E6EAF2"))
    pal.setColor(QPalette.Highlight, QColor("#2563EB"))
    pal.setColor(QPalette.HighlightedText, QColor("#FFFFFF"))
    app.setPalette(pal)
    app.setStyleSheet(STUDIO_QSS)


def make_chip(text: str, style: str = "neutral") -> QLabel:
    lbl = QLabel(text)
    lbl.setProperty("chip", style)
    lbl.setAlignment(Qt.AlignCenter)
    lbl.setSizePolicy(QSizePolicy.Fixed, QSizePolicy.Fixed)
    return lbl


def set_chip(lbl: QLabel, text: str, style: str) -> None:
    lbl.setText(text)
    lbl.setProperty("chip", style)
    lbl.style().unpolish(lbl)
    lbl.style().polish(lbl)


# Backward-compatible aliases for OCR dialog
make_badge = make_chip
set_badge = set_chip


def make_seg_btn(text: str, checked: bool = False) -> QPushButton:
    btn = QPushButton(text)
    btn.setProperty("seg", "true")
    btn.setCheckable(True)
    btn.setChecked(checked)
    btn.setCursor(Qt.PointingHandCursor)
    return btn
