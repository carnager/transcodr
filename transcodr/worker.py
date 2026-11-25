from __future__ import annotations

import os
import signal
import shutil
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Optional

from PySide6.QtCore import QThread, Signal

from .analyzer import analyze_media
from .models import (
    AnalysisRecommendation,
    CropRect,
    EncodingConfig,
    ExecutionPlan,
    JobProgress,
    MediaInfo,
    OcrPreviewResult,
    PreviewCompareResult,
    QuickOverrides,
    SubtitleStreamInfo,
    SystemCapabilities,
    TranscodeJob,
)
from .planner import build_execution_plan
from .preview import extract_filmstrip, extract_frame, run_compare_preview
from .probe import probe_media
from .sub_ocr import preview_ocr_batch, run_full_subtitle_ocr


class ProbeWorker(QThread):
    probed = Signal(object)  # MediaInfo
    failed = Signal(str, str)  # path, error
    finished_all = Signal()

    def __init__(self, paths: list[str], parent=None) -> None:
        super().__init__(parent)
        self.paths = paths

    def run(self) -> None:
        for p in self.paths:
            try:
                info = probe_media(p)
                self.probed.emit(info)
            except Exception as exc:
                self.failed.emit(p, str(exc))
        self.finished_all.emit()


class AnalyzeWorker(QThread):
    status = Signal(str)
    done = Signal(str, object)  # job_id, AnalysisRecommendation
    failed = Signal(str, str)

    def __init__(
        self,
        job_id: str,
        media: MediaInfo,
        config: EncodingConfig,
        caps: SystemCapabilities,
        use_ai: bool = False,
        parent=None,
    ) -> None:
        super().__init__(parent)
        self.job_id = job_id
        self.media = media
        self.config = config.clone()
        self.caps = caps
        self.use_ai = use_ai

    def run(self) -> None:
        try:
            rec = analyze_media(
                self.media,
                self.config,
                self.caps,
                run_crop_probe=True,
                use_ai_advisor=self.use_ai,
                progress_cb=lambda msg: self.status.emit(msg),
            )
            self.done.emit(self.job_id, rec)
        except Exception as exc:
            self.failed.emit(self.job_id, str(exc))


class FrameWorker(QThread):
    ready = Signal(str, float, str)  # media_path, ts, image_path
    failed = Signal(str)

    def __init__(self, media_path: str, timestamp_sec: float, parent=None) -> None:
        super().__init__(parent)
        self.media_path = media_path
        self.timestamp_sec = timestamp_sec

    def run(self) -> None:
        try:
            img = extract_frame(self.media_path, self.timestamp_sec)
            self.ready.emit(self.media_path, self.timestamp_sec, img)
        except Exception as exc:
            self.failed.emit(str(exc))


class FilmstripWorker(QThread):
    ready = Signal(str, list)  # media_path, list[(ts, path)]

    def __init__(self, media: MediaInfo, count: int = 8, parent=None) -> None:
        super().__init__(parent)
        self.media = media
        self.count = count

    def run(self) -> None:
        thumbs = extract_filmstrip(self.media, count=self.count)
        self.ready.emit(self.media.path, thumbs)


class PreviewCompareWorker(QThread):
    status = Signal(str)
    done = Signal(object)  # PreviewCompareResult
    failed = Signal(str)

    def __init__(
        self,
        media: MediaInfo,
        config: EncodingConfig,
        quick: QuickOverrides,
        caps: SystemCapabilities,
        timestamp_sec: float,
        detected_crop: Optional[CropRect] = None,
        duration_sec: float = 4.0,
        parent=None,
    ) -> None:
        super().__init__(parent)
        self.media = media
        self.config = config.clone()
        self.quick = quick
        self.caps = caps
        self.timestamp_sec = timestamp_sec
        self.detected_crop = detected_crop
        self.duration_sec = duration_sec

    def run(self) -> None:
        try:
            res = run_compare_preview(
                self.media,
                self.config,
                self.quick,
                self.caps,
                self.timestamp_sec,
                detected_crop=self.detected_crop,
                duration_sec=self.duration_sec,
                progress_cb=lambda m: self.status.emit(m),
            )
            self.done.emit(res)
        except Exception as exc:
            self.failed.emit(str(exc))


class OcrPreviewWorker(QThread):
    status = Signal(str)
    done = Signal(object)  # OcrPreviewResult
    failed = Signal(str)

    def __init__(
        self,
        video_path: str,
        stream: SubtitleStreamInfo,
        engine: str,
        batch_size: int,
        model: str,
        duration_sec: float,
        parent=None,
    ) -> None:
        super().__init__(parent)
        self.video_path = video_path
        self.stream = stream
        self.engine = engine
        self.batch_size = batch_size
        self.model = model
        self.duration_sec = duration_sec

    def run(self) -> None:
        try:
            res = preview_ocr_batch(
                self.video_path,
                self.stream,
                engine=self.engine,
                batch_size=self.batch_size,
                model=self.model,
                duration_sec=self.duration_sec,
                progress_cb=lambda m: self.status.emit(m),
            )
            self.done.emit(res)
        except Exception as exc:
            self.failed.emit(str(exc))


class EncodeJobWorker(QThread):
    progress = Signal(str, object)  # job_id, JobProgress
    log_line = Signal(str, str)  # job_id, text
    status_changed = Signal(str, str)  # job_id, status
    completed = Signal(str, str, int)  # job_id, output_path, output_bytes
    failed = Signal(str, str)  # job_id, error

    def __init__(self, job: TranscodeJob, caps: SystemCapabilities, parent=None) -> None:
        super().__init__(parent)
        self.job = job
        self.caps = caps
        self._cancel = False
        self._paused = False
        self._proc: Optional[subprocess.Popen] = None

    def cancel(self) -> None:
        self._cancel = True
        if self._proc and self._proc.poll() is None:
            try:
                if self._paused:
                    self._proc.send_signal(signal.SIGCONT)
                self._proc.terminate()
            except Exception:
                pass

    def set_paused(self, paused: bool) -> None:
        self._paused = paused
        if self._proc and self._proc.poll() is None:
            try:
                self._proc.send_signal(signal.SIGSTOP if paused else signal.SIGCONT)
            except Exception:
                pass

    def run(self) -> None:
        jid = self.job.id
        temp_dir = Path(tempfile.mkdtemp(prefix=f"transcodr_job_{jid}_"))
        try:
            detected_crop = self.job.analysis.detected_crop if self.job.analysis else None
            initial_plan = build_execution_plan(
                self.job.media,
                self.job.config,
                self.job.quick_overrides,
                self.job.audio_overrides,
                self.job.subtitle_overrides,
                self.caps,
                detected_crop=detected_crop,
            )

            ocr_srt_files: dict[int, str] = {}
            sub_overrides = dict(self.job.subtitle_overrides)

            # Step 1: Run Vision AI OCR for any bitmap subtitle tracks marked 'ocr_srt'
            if initial_plan.ocr_tracks:
                self.status_changed.emit(jid, "ocr_subs")
                total_ocr = len(initial_plan.ocr_tracks)
                for idx, sub_stream in enumerate(initial_plan.ocr_tracks, start=1):
                    if self._cancel:
                        self.status_changed.emit(jid, "cancelled")
                        return
                    srt_out = temp_dir / f"ocr_s{sub_stream.index}_{sub_stream.language}.srt"
                    self.log_line.emit(
                        jid,
                        f"[OCR {idx}/{total_ocr}] Starting {self.job.config.subtitles.ocr_engine.upper()} "
                        f"Vision OCR for track #{sub_stream.index} ({sub_stream.language.upper()} {sub_stream.codec})...",
                    )
                    try:
                        run_full_subtitle_ocr(
                            self.job.source_path,
                            sub_stream,
                            srt_out,
                            engine=self.job.config.subtitles.ocr_engine,
                            batch_size=self.job.config.subtitles.ocr_batch_size,
                            context_lines=self.job.config.subtitles.ocr_context_lines,
                            model=self.job.config.subtitles.ocr_model,
                            duration_sec=self.job.media.duration_sec,
                            cancel_check=lambda: self._cancel,
                            progress_cb=lambda msg, pct, _i=idx, _t=total_ocr: self._emit_ocr_progress(
                                msg, ((_i - 1) + pct / 100.0) / max(1, _t) * 100.0
                            ),
                        )
                        ocr_srt_files[sub_stream.index] = str(srt_out)
                        self.log_line.emit(jid, f"[OCR {idx}/{total_ocr}] Saved SRT: {srt_out.name}")
                    except Exception as exc:
                        self.log_line.emit(jid, f"[OCR WARNING] Track #{sub_stream.index} failed: {exc}")
                        if self.job.config.subtitles.ocr_keep_original_on_fail and initial_plan.effective_container != "mp4":
                            from .models import SubtitleTrackOverride
                            sub_overrides[sub_stream.index] = SubtitleTrackOverride(
                                stream_index=sub_stream.index,
                                action="copy",
                                is_default=sub_stream.is_default,
                                is_forced=sub_stream.is_forced,
                                title=sub_stream.title,
                            )
                        else:
                            from .models import SubtitleTrackOverride
                            sub_overrides[sub_stream.index] = SubtitleTrackOverride(
                                stream_index=sub_stream.index,
                                action="drop",
                            )

            if self._cancel:
                self.status_changed.emit(jid, "cancelled")
                return

            # Step 2: Build final concrete FFmpeg command with real OCR SRT files
            final_plan = build_execution_plan(
                self.job.media,
                self.job.config,
                self.job.quick_overrides,
                self.job.audio_overrides,
                sub_overrides,
                self.caps,
                detected_crop=detected_crop,
                ocr_srt_files=ocr_srt_files,
            )

            out_path = Path(final_plan.output_path)
            out_path.parent.mkdir(parents=True, exist_ok=True)

            # Inject -progress pipe:1 -nostats right after ffmpeg -hide_banner
            cmd = list(final_plan.ffmpeg_args)
            cmd[2:2] = ["-progress", "pipe:1", "-nostats"]

            self.status_changed.emit(jid, "encoding")
            self.log_line.emit(jid, f"$ {final_plan.ffmpeg_command_display}")

            trim_s = self.job.config.filters.trim_start_sec or 0.0
            trim_e = self.job.config.filters.trim_end_sec or self.job.media.duration_sec
            target_dur = max(0.5, trim_e - trim_s)

            self._proc = subprocess.Popen(
                cmd,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                bufsize=1,
            )

            # Drain stderr in a lightweight reader so FFmpeg never blocks on stderr pipe
            stderr_lines: list[str] = []
            import threading

            def _read_stderr() -> None:
                assert self._proc and self._proc.stderr
                for line in self._proc.stderr:
                    s = line.rstrip()
                    if s:
                        stderr_lines.append(s)
                        if len(stderr_lines) > 120:
                            stderr_lines.pop(0)
                        self.log_line.emit(jid, s)

            t_err = threading.Thread(target=_read_stderr, daemon=True)
            t_err.start()

            prog = JobProgress(stage="Encoding", percent=0.0)
            t_start = time.monotonic()
            assert self._proc.stdout is not None
            for raw_line in self._proc.stdout:
                if self._cancel:
                    break
                line = raw_line.strip()
                if "=" not in line:
                    continue
                k, v = line.split("=", 1)
                if k == "fps":
                    try:
                        prog.fps = float(v)
                    except ValueError:
                        pass
                elif k == "speed":
                    prog.speed = v.strip()
                elif k == "total_size":
                    try:
                        prog.out_size_bytes = int(v)
                    except ValueError:
                        pass
                elif k == "out_time_us":
                    try:
                        cur_sec = int(v) / 1_000_000.0
                        prog.current_time_sec = cur_sec
                        prog.percent = max(0.0, min(99.5, (cur_sec / target_dur) * 100.0))
                        elapsed = time.monotonic() - t_start
                        if prog.percent > 1.0 and elapsed > 0.5:
                            prog.eta_sec = (elapsed / (prog.percent / 100.0)) - elapsed
                    except ValueError:
                        pass
                elif k == "progress":
                    prog.stage = "Paused" if self._paused else "Encoding"
                    self.progress.emit(jid, JobProgress(**prog.__dict__))
                    if v == "end":
                        break

            ret = self._proc.wait()
            t_err.join(timeout=2.0)

            if self._cancel:
                if out_path.exists():
                    out_path.unlink(missing_ok=True)
                self.status_changed.emit(jid, "cancelled")
                return

            if ret != 0:
                tail = "\n".join(stderr_lines[-6:])
                self.failed.emit(jid, f"FFmpeg exited with code {ret}:\n{tail}")
                return

            final_size = out_path.stat().st_size if out_path.exists() else 0
            self.progress.emit(
                jid,
                JobProgress(stage="Completed", percent=100.0, out_size_bytes=final_size),
            )
            self.completed.emit(jid, str(out_path), final_size)
        except Exception as exc:
            self.failed.emit(jid, str(exc))
        finally:
            shutil.rmtree(temp_dir, ignore_errors=True)

    def _emit_ocr_progress(self, msg: str, pct: float) -> None:
        self.log_line.emit(self.job.id, f"[OCR] {msg}")
        self.progress.emit(
            self.job.id,
            JobProgress(stage="AI Subtitle OCR", percent=pct, ocr_detail=msg),
        )
