#!/usr/bin/env python3
from __future__ import annotations

import sys
from pathlib import Path

from PySide6.QtGui import QIcon
from PySide6.QtWidgets import QApplication

from transcodr.ui.main_window import TranscodrMainWindow
from transcodr.ui.theme import apply_studio_theme


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv if argv is None else argv)
    app = QApplication(args)
    app.setApplicationName("Transcodr")
    app.setOrganizationName("Transcodr")
    apply_studio_theme(app)

    initial_files = [a for a in args[1:] if Path(a).exists()]
    win = TranscodrMainWindow(initial_files=initial_files)
    win.show()
    return app.exec()


if __name__ == "__main__":
    raise SystemExit(main())
