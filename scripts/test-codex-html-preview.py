#!/usr/bin/env python3
"""Exercise the HTML viewer embedded by this host's exact jterm_core revision."""
from pathlib import Path
import runpy
import subprocess
import sys

locator = Path(__file__).with_name("shared-core-path.py")
core = Path(subprocess.check_output([sys.executable, "-I", locator], text=True).strip())
runpy.run_path(str(core / "scripts/test-codex-html-preview.py"), run_name="__main__")
