#!/usr/bin/env python3
"""Test the embedded viewer, optionally with a real WebKitGTK window.

CODEX_TEST_WEBKIT=1 xvfb-run -a /usr/bin/python3 -I scripts/test-codex-html-preview.py
"""
import importlib.util
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest.mock import patch
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[1]
if (ROOT / "src-tauri").is_dir():
    ROOT /= "src-tauri"
spec = importlib.util.spec_from_file_location("viewer", ROOT / "src/codex_preview/html_preview.py")
viewer = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(viewer)


class HtmlPreview(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.page = self.root / "天文 100% #1 '图'.HTML"
        self.page.write_bytes(b"<h1>Preview</h1>")

    def test_local_files_and_mime_types(self):
        for name, mime in [
            (self.page.name, "text/html"),
            ("页.xhtml", "application/xhtml+xml"),
            ("资源/样式 #1%.css", "text/css"),
            ("assets/chart.mjs", "text/javascript"),
            ("data.json", "application/json"),
            ("images/景色.svg", "image/svg+xml"),
        ]:
            with self.subTest(name=name):
                relative, kind = viewer.local_asset(viewer.ORIGIN + quote(name) + "?v=1#title")
                self.assertEqual((relative, kind), (Path(name), mime))
                path = self.root / name
                path.parent.mkdir(exist_ok=True)
                path.write_bytes(b"first")
                self.assertEqual(viewer.read_asset(self.root, relative), b"first")
                path.write_bytes(b"next")
                self.assertEqual(viewer.read_asset(self.root, relative), b"next")

    def test_only_the_selected_page_can_be_hidden(self):
        uri = viewer.ORIGIN + ".draft.html"
        self.assertEqual(viewer.local_asset(uri, ".draft.html")[0], Path(".draft.html"))
        with self.assertRaises(ValueError):
            viewer.local_asset(uri, "index.html")

    def test_reject_outside_or_unsupported_assets(self):
        for name in [
            "../a.js", "%2e%2e/a.js", "a/%2Ftest.css", "%2Ffile.js", ".config/app.json",
            "dir%5Cfile.js", "file.txt", "a/%ff.js", "",
        ]:
            with self.subTest(name=name), self.assertRaises((ValueError, KeyError)):
                viewer.local_asset(viewer.ORIGIN + name)
        for uri in ["file:///tmp/index.html", "https://example.invalid/", "preview://other/x.js"]:
            with self.subTest(uri=uri), self.assertRaises(ValueError):
                viewer.local_asset(uri)

    def test_reject_symlinks_pipes_and_oversized_files(self):
        (self.root / "link.js").symlink_to(self.page)
        (self.root / "dir").symlink_to(self.root)
        os.mkfifo(self.root / "pipe.js")
        with (self.root / "large.png").open("wb") as stream:
            stream.truncate(64 * 1024 * 1024 + 1)
        for path in ["link.js", "dir/link.js", "pipe.js", "large.png"]:
            with self.subTest(path=path), self.assertRaises((ValueError, OSError)):
                viewer.read_asset(self.root, Path(path))

    def test_launch_order_and_no_fallback_after_normal_close(self):
        with patch.object(sys, "argv", ["-c", str(self.page)]), \
                patch.object(viewer, "preview", return_value=True) as preview, \
                patch.object(viewer, "browser", return_value=True) as browser, \
                patch.object(os, "execlp") as desktop:
            self.assertEqual(viewer.main(), 0)
            preview.assert_called_once_with(self.page)
            browser.assert_not_called()
            preview.side_effect = ImportError
            self.assertEqual(viewer.main(), 0)
            browser.assert_called_once_with(self.page)
            desktop.assert_not_called()
            browser.return_value = False
            viewer.main()
            desktop.assert_called_once_with("xdg-open", "xdg-open", str(self.page))

    def test_invalid_page_never_launches(self):
        with patch.object(viewer, "preview") as preview, patch.object(viewer, "browser") as browser:
            for path in ["relative.html", self.root, self.root / "missing.htm", Path(__file__)]:
                with patch.object(sys, "argv", ["-c", str(path)]):
                    self.assertEqual(viewer.main(), 1)
            preview.assert_not_called()
            browser.assert_not_called()

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_webkit_renders_local_styles_scripts_and_utf8(self):
        from gi.repository import GLib

        # Deliberately omit charset. The external script must see both the
        # original UTF-8 title and a style supplied by the custom URI scheme.
        self.page.write_text(
            '<!doctype html><title>测试</title><link rel="stylesheet" href="chart.css">'
            '<body><script src="chart.js"></script>', encoding="utf-8"
        )
        (self.root / "chart.css").write_text("body { color: rgb(15, 66, 88) }")
        (self.root / "chart.js").write_text(
            "document.title += getComputedStyle(document.body).color"
        )
        expected = "测试rgb(15, 66, 88)"
        deadline = time.monotonic() + 15
        titles = []

        def check_page():
            from gi.repository import Gtk, WebKit2

            for window in Gtk.Window.list_toplevels():
                view = window.get_child()
                if isinstance(view, WebKit2.WebView):
                    titles.append(view.get_title())
                    if titles[-1] == expected or time.monotonic() >= deadline:
                        window.destroy()
                        return False
            if time.monotonic() >= deadline:
                Gtk.main_quit()
                return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertIn(expected, titles)


if __name__ == "__main__":
    unittest.main()
