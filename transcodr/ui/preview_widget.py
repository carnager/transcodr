from __future__ import annotations

from typing import Optional

from PySide6.QtCore import QPointF, QRect, QRectF, Qt, QUrl, Signal
from PySide6.QtGui import QColor, QFont, QMouseEvent, QPainter, QPen, QPixmap
from PySide6.QtMultimedia import QAudioOutput, QMediaPlayer
from PySide6.QtMultimediaWidgets import QVideoWidget
from PySide6.QtWidgets import (
    QFrame,
    QHBoxLayout,
    QLabel,
    QPushButton,
    QSlider,
    QStackedWidget,
    QVBoxLayout,
    QWidget,
)

from ..models import CropRect, MediaInfo, PreviewCompareResult, format_bytes, format_duration
from .theme import make_chip, set_chip


class FrameCompareCanvas(QWidget):
    """Custom QPainter viewport supporting single-frame preview, crop guide, and Before/After split slider."""

    def __init__(self, parent=None) -> None:
        super().__init__(parent)
        self.setMinimumHeight(260)
        self.setMouseTracking(True)
        self._base_pixmap: Optional[QPixmap] = None
        self._after_pixmap: Optional[QPixmap] = None
        self._split_ratio: float = 0.5
        self._dragging_split: bool = False
        self._compare_mode: bool = False
        self._crop: Optional[CropRect] = None
        self._source_size: tuple[int, int] = (0, 0)

    def set_single_frame(self, pixmap: QPixmap, source_size: tuple[int, int]) -> None:
        self._base_pixmap = pixmap
        self._after_pixmap = None
        self._compare_mode = False
        self._source_size = source_size
        self.update()

    def set_compare_frames(self, before_pix: QPixmap, after_pix: QPixmap) -> None:
        self._base_pixmap = before_pix
        self._after_pixmap = after_pix
        self._compare_mode = True
        self._split_ratio = 0.5
        self.update()

    def exit_compare(self) -> None:
        self._compare_mode = False
        self._after_pixmap = None
        self.update()

    def set_crop(self, crop: Optional[CropRect]) -> None:
        self._crop = crop
        self.update()

    def _target_rect(self, pix: QPixmap) -> QRect:
        avail = self.rect().adjusted(6, 6, -6, -6)
        scaled = pix.size().scaled(avail.size(), Qt.KeepAspectRatio)
        x = avail.x() + (avail.width() - scaled.width()) // 2
        y = avail.y() + (avail.height() - scaled.height()) // 2
        return QRect(x, y, scaled.width(), scaled.height())

    def paintEvent(self, event) -> None:
        p = QPainter(self)
        p.setRenderHint(QPainter.Antialiasing, True)
        p.setRenderHint(QPainter.SmoothPixmapTransform, True)

        p.fillRect(self.rect(), QColor("#090B0F"))

        if self._base_pixmap is None or self._base_pixmap.isNull():
            p.setPen(QColor("#5C6780"))
            p.drawText(self.rect(), Qt.AlignCenter, "Loading frame…")
            return

        target = self._target_rect(self._base_pixmap)
        p.drawPixmap(target, self._base_pixmap)

        if self._compare_mode and self._after_pixmap and not self._after_pixmap.isNull():
            split_x = int(target.left() + target.width() * self._split_ratio)
            p.save()
            p.setClipRect(QRect(split_x, target.top(), target.right() - split_x + 1, target.height()))
            p.drawPixmap(target, self._after_pixmap)
            p.restore()

            # Sleek split divider
            p.setPen(QPen(QColor("#E2E8F0"), 1.5))
            p.drawLine(split_x, target.top(), split_x, target.bottom())

            cy = target.center().y()
            p.setBrush(QColor(15, 19, 28, 230))
            p.setPen(QPen(QColor("#E2E8F0"), 1.5))
            p.drawEllipse(QPointF(split_x, cy), 13, 13)
            p.setPen(QColor("#F8FAFC"))
            p.drawText(QRect(split_x - 13, cy - 13, 26, 26), Qt.AlignCenter, "↔")

            self._draw_label(p, target.left() + 10, target.top() + 10, "Original", QColor(13, 15, 20, 200), QColor("#E2E8F0"))
            self._draw_label(p, target.right() - 84, target.top() + 10, "Encoded", QColor(37, 99, 235, 215), QColor("#FFFFFF"))
        elif self._crop and self._source_size[0] > 0 and self._source_size[1] > 0:
            sw, sh = self._source_size
            sx = target.width() / sw
            sy = target.height() / sh
            cx = int(target.left() + self._crop.x * sx)
            cy = int(target.top() + self._crop.y * sy)
            cw = int(self._crop.w * sx)
            ch = int(self._crop.h * sy)
            crop_rect = QRect(cx, cy, cw, ch).intersected(target)

            shade = QColor(0, 0, 0, 150)
            p.fillRect(QRect(target.left(), target.top(), target.width(), max(0, crop_rect.top() - target.top())), shade)
            p.fillRect(QRect(target.left(), crop_rect.bottom() + 1, target.width(), max(0, target.bottom() - crop_rect.bottom())), shade)
            p.fillRect(QRect(target.left(), crop_rect.top(), max(0, crop_rect.left() - target.left()), crop_rect.height()), shade)
            p.fillRect(QRect(crop_rect.right() + 1, crop_rect.top(), max(0, target.right() - crop_rect.right()), crop_rect.height()), shade)

            p.setPen(QPen(QColor("#60A5FA"), 1.5, Qt.DashLine))
            p.setBrush(Qt.NoBrush)
            p.drawRect(crop_rect)
            self._draw_label(
                p,
                crop_rect.left() + 8,
                crop_rect.top() + 8,
                f"Crop {self._crop.w}×{self._crop.h}",
                QColor(13, 15, 20, 205),
                QColor("#93C5FD"),
            )

    def _draw_label(self, p: QPainter, x: int, y: int, text: str, bg: QColor, fg: QColor) -> None:
        font = p.font()
        font.setPointSize(9)
        font.setWeight(QFont.DemiBold)
        p.setFont(font)
        fm = p.fontMetrics()
        w = fm.horizontalAdvance(text) + 16
        h = fm.height() + 6
        p.setPen(Qt.NoPen)
        p.setBrush(bg)
        p.drawRoundedRect(QRectF(x, y, w, h), 5, 5)
        p.setPen(fg)
        p.drawText(QRect(x, y, w, h), Qt.AlignCenter, text)

    def mousePressEvent(self, event: QMouseEvent) -> None:
        if self._compare_mode and self._base_pixmap:
            self._dragging_split = True
            self._update_split(event.position().x())

    def mouseMoveEvent(self, event: QMouseEvent) -> None:
        if self._compare_mode:
            self.setCursor(Qt.SplitHCursor)
            if self._dragging_split:
                self._update_split(event.position().x())
        else:
            self.setCursor(Qt.ArrowCursor)

    def mouseReleaseEvent(self, event: QMouseEvent) -> None:
        self._dragging_split = False

    def _update_split(self, mouse_x: float) -> None:
        if not self._base_pixmap:
            return
        target = self._target_rect(self._base_pixmap)
        if target.width() <= 0:
            return
        self._split_ratio = max(0.02, min(0.98, (mouse_x - target.left()) / target.width()))
        self.update()


class PreviewStageWidget(QFrame):
    """Clean hero media stage: empty drop hero when idle, cinema viewport + scrubber + compare when loaded."""

    add_files_requested = Signal()
    add_folder_requested = Signal()
    seek_requested = Signal(float)
    compare_requested = Signal(float)
    trim_changed = Signal(object, object)

    def __init__(self, parent=None) -> None:
        super().__init__(parent)
        self.setObjectName("Surface")
        self._media: Optional[MediaInfo] = None
        self._current_ts: float = 0.0
        self._trim_start: Optional[float] = None
        self._trim_end: Optional[float] = None
        self._last_compare: Optional[PreviewCompareResult] = None
        self._playing_clip: bool = False

        outer = QVBoxLayout(self)
        outer.setContentsMargins(12, 12, 12, 12)
        outer.setSpacing(0)

        self.mode_stack = QStackedWidget()
        outer.addWidget(self.mode_stack, 1)

        # ---- Page 0: Clean Empty Drop Hero ----
        empty_wrap = QFrame()
        empty_wrap.setObjectName("DropHero")
        el = QVBoxLayout(empty_wrap)
        el.setAlignment(Qt.AlignCenter)
        el.setSpacing(10)

        ico = QLabel("◈")
        ico.setAlignment(Qt.AlignCenter)
        ico.setStyleSheet("font-size: 36px; color: #3B82F6;")
        el.addWidget(ico)

        et = QLabel("Drop video files or folders here")
        et.setAlignment(Qt.AlignCenter)
        et.setStyleSheet("font-size: 16px; font-weight: 600; color: #F1F5F9;")
        el.addWidget(et)

        es = QLabel("MKV · MP4 · MOV · AVI · TS · WebM — Smart analysis runs automatically")
        es.setAlignment(Qt.AlignCenter)
        es.setObjectName("Muted")
        el.addWidget(es)

        eb_row = QHBoxLayout()
        eb_row.setSpacing(8)
        eb_row.setAlignment(Qt.AlignCenter)
        b_files = QPushButton("+ Choose Files")
        b_files.setProperty("variant", "primary")
        b_files.clicked.connect(self.add_files_requested.emit)
        b_folder = QPushButton("+ Add Folder")
        b_folder.clicked.connect(self.add_folder_requested.emit)
        eb_row.addWidget(b_files)
        eb_row.addWidget(b_folder)
        el.addSpacing(6)
        el.addLayout(eb_row)

        self.mode_stack.addWidget(empty_wrap)

        # ---- Page 1: Active Cinema Preview Stage ----
        active = QWidget()
        lay = QVBoxLayout(active)
        lay.setContentsMargins(0, 0, 0, 0)
        lay.setSpacing(8)

        # Clean header: Title + spec caption on left, subtle actions on right
        hdr = QHBoxLayout()
        hdr.setSpacing(10)

        title_col = QVBoxLayout()
        title_col.setContentsMargins(0, 0, 0, 0)
        title_col.setSpacing(1)

        trow = QHBoxLayout()
        trow.setSpacing(6)
        self.title_lbl = QLabel("")
        self.title_lbl.setObjectName("Title")
        trow.addWidget(self.title_lbl)
        self.hdr_chip = make_chip("HDR", "warn")
        self.hdr_chip.hide()
        trow.addWidget(self.hdr_chip)
        trow.addStretch(1)
        title_col.addLayout(trow)

        self.meta_lbl = QLabel("")
        self.meta_lbl.setObjectName("Muted")
        title_col.addWidget(self.meta_lbl)
        hdr.addLayout(title_col, 1)

        self.play_clip_btn = QPushButton("▶ Play Clip")
        self.play_clip_btn.setProperty("toggle", "true")
        self.play_clip_btn.setCheckable(True)
        self.play_clip_btn.hide()
        self.play_clip_btn.clicked.connect(self._toggle_play_clip)
        hdr.addWidget(self.play_clip_btn)

        self.exit_cmp_btn = QPushButton("Exit Split")
        self.exit_cmp_btn.setProperty("variant", "subtle")
        self.exit_cmp_btn.hide()
        self.exit_cmp_btn.clicked.connect(self._exit_compare)
        hdr.addWidget(self.exit_cmp_btn)

        self.compare_btn = QPushButton("Compare Quality (4s)")
        self.compare_btn.setToolTip("Encode a 4-second snippet at the playhead, compute VMAF/SSIM, and compare side-by-side")
        self.compare_btn.clicked.connect(lambda: self.compare_requested.emit(self._current_ts))
        hdr.addWidget(self.compare_btn)

        lay.addLayout(hdr)

        # Viewport Stack (0 = Canvas, 1 = QtMultimedia Player)
        viewport_frame = QFrame()
        viewport_frame.setStyleSheet("QFrame { background-color: #090B0F; border-radius: 8px; border: 1px solid #1E2330; }")
        vl = QVBoxLayout(viewport_frame)
        vl.setContentsMargins(0, 0, 0, 0)

        self.view_stack = QStackedWidget()
        self.canvas = FrameCompareCanvas()
        self.view_stack.addWidget(self.canvas)

        self.video_widget = QVideoWidget()
        self.player = QMediaPlayer(self)
        self.audio_out = QAudioOutput(self)
        self.player.setAudioOutput(self.audio_out)
        self.player.setVideoOutput(self.video_widget)
        self.player.setLoops(QMediaPlayer.Infinite)
        self.view_stack.addWidget(self.video_widget)
        vl.addWidget(self.view_stack)
        lay.addWidget(viewport_frame, 1)

        # Quiet single-line metrics readout (shown after Compare completes or during compare)
        self.cmp_info_row = QHBoxLayout()
        self.cmp_info_row.setSpacing(12)
        self.cmp_metrics_lbl = QLabel("")
        self.cmp_metrics_lbl.setObjectName("Muted")
        self.cmp_metrics_lbl.hide()
        self.cmp_info_row.addWidget(self.cmp_metrics_lbl, 1)
        lay.addLayout(self.cmp_info_row)

        # Optional Filmstrip Strip
        self.filmstrip_box = QWidget()
        self.filmstrip_box.setFixedHeight(38)
        self.filmstrip_box.hide()
        self.filmstrip_row = QHBoxLayout(self.filmstrip_box)
        self.filmstrip_row.setContentsMargins(0, 0, 0, 0)
        self.filmstrip_row.setSpacing(4)
        self._thumb_buttons: list[QPushButton] = []
        lay.addWidget(self.filmstrip_box)

        # Clean Scrubber + Trim Row
        scrub = QHBoxLayout()
        scrub.setSpacing(8)

        self.time_lbl = QLabel("0:00 / 0:00")
        self.time_lbl.setObjectName("Mono")
        self.time_lbl.setMinimumWidth(88)
        scrub.addWidget(self.time_lbl)

        self.scrubber = QSlider(Qt.Horizontal)
        self.scrubber.setRange(0, 1000)
        self.scrubber.sliderReleased.connect(self._on_scrub_released)
        self.scrubber.valueChanged.connect(self._on_scrub_moved)
        scrub.addWidget(self.scrubber, 1)

        self.in_btn = QPushButton("[ In")
        self.in_btn.setProperty("variant", "subtle")
        self.in_btn.setToolTip("Set trim start to current timestamp")
        self.in_btn.clicked.connect(self._set_trim_in)
        scrub.addWidget(self.in_btn)

        self.out_btn = QPushButton("Out ]")
        self.out_btn.setProperty("variant", "subtle")
        self.out_btn.setToolTip("Set trim end to current timestamp")
        self.out_btn.clicked.connect(self._set_trim_out)
        scrub.addWidget(self.out_btn)

        self.clear_trim_btn = QPushButton("✕")
        self.clear_trim_btn.setProperty("variant", "subtle")
        self.clear_trim_btn.setFixedWidth(26)
        self.clear_trim_btn.setToolTip("Reset trim")
        self.clear_trim_btn.hide()
        self.clear_trim_btn.clicked.connect(self._clear_trim)
        scrub.addWidget(self.clear_trim_btn)

        lay.addLayout(scrub)

        self.mode_stack.addWidget(active)
        self.mode_stack.setCurrentIndex(0)

    def set_media(self, media: Optional[MediaInfo], trim_start: Optional[float] = None, trim_end: Optional[float] = None) -> None:
        self._stop_player()
        self._media = media
        self._last_compare = None
        self._trim_start = trim_start
        self._trim_end = trim_end
        self.cmp_metrics_lbl.hide()
        self.play_clip_btn.hide()
        self.exit_cmp_btn.hide()
        self._clear_filmstrip()

        if media is None:
            self.mode_stack.setCurrentIndex(0)
            return

        self.mode_stack.setCurrentIndex(1)
        short_name = media.file_name if len(media.file_name) <= 44 else media.file_name[:41] + "…"
        self.title_lbl.setText(short_name)
        self.title_lbl.setToolTip(media.path)

        if media.video:
            v = media.video
            mbps = (v.bitrate_bps or media.bitrate_bps) / 1_000_000.0
            self.meta_lbl.setText(
                f"{v.width}×{v.height} · {v.codec.upper()} · {v.fps:.2f} fps · {mbps:.1f} Mbps · {format_bytes(media.size_bytes)}"
            )
            self.hdr_chip.setVisible(v.is_hdr)
        else:
            self.meta_lbl.setText(f"Audio only · {format_bytes(media.size_bytes)}")
            self.hdr_chip.hide()

        self.compare_btn.setEnabled(media.video is not None)
        self._current_ts = min(media.duration_sec * 0.25, max(0.0, media.duration_sec - 1.0))
        self.scrubber.blockSignals(True)
        self.scrubber.setValue(int((self._current_ts / max(0.1, media.duration_sec)) * 1000))
        self.scrubber.blockSignals(False)
        self._update_time_label()
        self._update_trim_buttons()

    def set_frame(self, image_path: str) -> None:
        if self._playing_clip or self.canvas._compare_mode:
            return
        pix = QPixmap(image_path)
        src_sz = (self._media.video.width, self._media.video.height) if (self._media and self._media.video) else (0, 0)
        self.canvas.set_single_frame(pix, src_sz)

    def set_crop_overlay(self, crop: Optional[CropRect]) -> None:
        self.canvas.set_crop(crop)

    def set_filmstrip(self, thumbs: list[tuple[float, str]]) -> None:
        self._clear_filmstrip()
        if not thumbs:
            self.filmstrip_box.hide()
            return
        self.filmstrip_box.show()
        for ts, img_path in thumbs:
            btn = QPushButton(self.filmstrip_box)
            btn.setFixedHeight(36)
            btn.setCursor(Qt.PointingHandCursor)
            btn.setStyleSheet(
                "QPushButton { background: #0C0E13; border: 1px solid #202533; border-radius: 4px; padding: 1px; }"
                "QPushButton:hover { border-color: #3B82F6; }"
            )
            pix = QPixmap(img_path)
            if not pix.isNull():
                btn.setIcon(pix)
                btn.setIconSize(pix.size().scaled(82, 32, Qt.KeepAspectRatio))
            btn.setToolTip(f"Jump to {format_duration(ts)}")
            btn.clicked.connect(lambda _=False, t=ts: self._jump_to(t))
            self.filmstrip_row.addWidget(btn, 1)
            self._thumb_buttons.append(btn)

    def set_compare_busy(self, busy: bool, msg: str = "") -> None:
        self.compare_btn.setEnabled(not busy and self._media is not None and self._media.video is not None)
        self.compare_btn.setText("Comparing…" if busy else "Compare Quality (4s)")
        if msg:
            self.cmp_metrics_lbl.setText(msg)
            self.cmp_metrics_lbl.show()
        elif not busy and self._last_compare is None:
            self.cmp_metrics_lbl.hide()

    def show_compare_result(self, res: PreviewCompareResult) -> None:
        self._last_compare = res
        self.set_compare_busy(False, "")
        self._stop_player()

        self.canvas.set_compare_frames(QPixmap(res.original_frame_path), QPixmap(res.encoded_frame_path))
        self.exit_cmp_btn.show()
        self.play_clip_btn.show()
        self.play_clip_btn.setChecked(False)

        parts: list[str] = []
        if res.vmaf_score is not None:
            grade = "Transparent" if res.vmaf_score >= 93 else ("Great" if res.vmaf_score >= 88 else "Noticeable")
            parts.append(f"<span style='color:#34D399;font-weight:600;'>VMAF {res.vmaf_score:.1f}</span> ({grade})")
        if res.ssim_score is not None:
            parts.append(f"SSIM {res.ssim_score:.4f}")
        save_txt = f"-{res.projected_savings_pct:.0f}%" if res.projected_savings_pct >= 0 else f"+{abs(res.projected_savings_pct):.0f}%"
        parts.append(f"Projected: <span style='color:#E2E8F0;font-weight:600;'>{format_bytes(res.projected_total_bytes)}</span> ({save_txt})")
        parts.append("<span style='color:#636F87;'>Drag divider to inspect detail</span>")
        self.cmp_metrics_lbl.setText("  ·  ".join(parts))
        self.cmp_metrics_lbl.show()

    def _clear_filmstrip(self) -> None:
        for b in self._thumb_buttons:
            self.filmstrip_row.removeWidget(b)
            b.hide()
            b.setParent(None)
            b.deleteLater()
        self._thumb_buttons.clear()
        self.filmstrip_box.hide()

    def _jump_to(self, ts: float) -> None:
        if not self._media:
            return
        self._stop_player()
        self._exit_compare()
        self._current_ts = ts
        self.scrubber.blockSignals(True)
        self.scrubber.setValue(int((ts / max(0.1, self._media.duration_sec)) * 1000))
        self.scrubber.blockSignals(False)
        self._update_time_label()
        self.seek_requested.emit(ts)

    def _on_scrub_moved(self, val: int) -> None:
        if not self._media:
            return
        self._current_ts = (val / 1000.0) * self._media.duration_sec
        self._update_time_label()

    def _on_scrub_released(self) -> None:
        if not self._media:
            return
        self._stop_player()
        self._exit_compare()
        self.seek_requested.emit(self._current_ts)

    def _update_time_label(self) -> None:
        dur = self._media.duration_sec if self._media else 0.0
        self.time_lbl.setText(f"{format_duration(self._current_ts)} / {format_duration(dur)}")

    def _set_trim_in(self) -> None:
        self._trim_start = round(self._current_ts, 2)
        if self._trim_end is not None and self._trim_end <= self._trim_start:
            self._trim_end = None
        self._update_trim_buttons()
        self.trim_changed.emit(self._trim_start, self._trim_end)

    def _set_trim_out(self) -> None:
        self._trim_end = round(self._current_ts, 2)
        if self._trim_start is not None and self._trim_start >= self._trim_end:
            self._trim_start = None
        self._update_trim_buttons()
        self.trim_changed.emit(self._trim_start, self._trim_end)

    def _clear_trim(self) -> None:
        self._trim_start = None
        self._trim_end = None
        self._update_trim_buttons()
        self.trim_changed.emit(None, None)

    def _update_trim_buttons(self) -> None:
        self.in_btn.setText(f"[ {format_duration(self._trim_start)}" if self._trim_start is not None else "[ In")
        self.out_btn.setText(f"{format_duration(self._trim_end)} ]" if self._trim_end is not None else "Out ]")
        self.clear_trim_btn.setVisible(self._trim_start is not None or self._trim_end is not None)

    def _exit_compare(self) -> None:
        self._stop_player()
        self.canvas.exit_compare()
        self.exit_cmp_btn.hide()

    def _toggle_play_clip(self, checked: bool) -> None:
        if checked and self._last_compare:
            self._playing_clip = True
            self.view_stack.setCurrentIndex(1)
            self.player.setSource(QUrl.fromLocalFile(self._last_compare.preview_clip_path))
            self.player.play()
            self.play_clip_btn.setText("■ Stop Clip")
        else:
            self._stop_player()

    def _stop_player(self) -> None:
        self._playing_clip = False
        self.player.stop()
        self.view_stack.setCurrentIndex(0)
        self.play_clip_btn.setChecked(False)
        self.play_clip_btn.setText("▶ Play Clip")
