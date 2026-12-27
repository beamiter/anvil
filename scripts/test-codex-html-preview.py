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
from unittest.mock import Mock, patch
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[1]
if (ROOT / "src-tauri").is_dir():
    ROOT /= "src-tauri"
spec = importlib.util.spec_from_file_location("viewer", ROOT / "src/codex_preview/html_preview.py")
viewer = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(viewer)


def descendants(container):
    from gi.repository import Gtk
    for child in container.get_children():
        yield child
        if isinstance(child, Gtk.Container):
            yield from descendants(child)


def page_windows():
    from gi.repository import Gtk, WebKit2
    for window in Gtk.Window.list_toplevels():
        content = window.get_child()
        if isinstance(content, Gtk.Box):
            for view in content.get_children():
                if isinstance(view, WebKit2.WebView):
                    yield window, view


def key(window, keyval, modifiers=0):
    from gi.repository import Gdk, Gtk
    event = Gdk.Event.new(Gdk.EventType.KEY_PRESS)
    event.window = window.get_window()
    event.set_device(window.get_display().get_default_seat().get_keyboard())
    event.keyval = keyval
    event.state = Gdk.ModifierType(modifiers)
    keymap = Gdk.Keymap.get_for_display(window.get_display())
    event.hardware_keycode = keymap.get_entries_for_keyval(keyval).keys[0].keycode
    Gtk.main_do_event(event)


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

    def test_live_reload_is_bounded_and_cancels_pending_work(self):
        gio, glib, refresh, warn = Mock(), Mock(), Mock(), Mock()
        monitor = gio.File.new_for_path.return_value.monitor_file.return_value
        live = viewer.LiveReload(self.root, refresh, warn, gio, glib)
        live.LIMIT = 1
        relative = Path("a.css")
        live.served(relative)
        gio.File.new_for_path.assert_not_called()
        live.enable(True)
        live.served(relative)
        live.served(Path("other.js"))
        gio.File.new_for_path.assert_called_once_with(str(self.root / relative))
        warn.assert_called_once()
        changed = gio.FileMonitorEvent.CHANGED
        live.changed(monitor, None, None, changed, relative)
        live.changed(monitor, None, None, changed, relative)
        glib.source_remove.assert_called_once_with(glib.timeout_add.return_value)
        self.assertFalse(live.flush())
        refresh.assert_called_once()
        live.changed(monitor, None, None, changed, relative)
        live.enable(False)
        monitor.cancel.assert_called_once()
        self.assertIsNone(live.pending)
        self.assertEqual(glib.source_remove.call_count, 2)
        live.changed(monitor, None, None, changed, relative)
        self.assertIsNone(live.pending)
        live.enable(True)
        live.reset()
        self.assertFalse(live.files)
        self.assertFalse(live.monitors)

    def test_live_reload_reuses_only_approved_watches_and_ignores_backup_names(self):
        gio, glib, refresh = Mock(), Mock(), Mock()
        gio.File.new_for_path.side_effect = lambda _: Mock()
        events = gio.FileMonitorEvent
        live = viewer.LiveReload(self.root, refresh, Mock(), gio, glib)
        page, style, script = Path("page.html"), Path("theme.css"), Path("main.js")
        live.LIMIT = 2
        live.enable(True)
        live.reset(page)
        live.served(page)
        live.served(style)
        original, css = live.monitors[page], live.monitors[style]
        backup = Mock()
        backup.get_path.return_value = str(self.root / "page.bak")
        live.changed(original, None, None, events.CHANGED, page)
        live.changed(original, None, None, events.DELETED, page)
        live.changed(original, backup, None, events.CREATED, page)
        live.changed(css, None, None, events.CHANGED, style)
        self.assertIsNone(live.pending)
        live.reset(page)
        live.unavailable(page)
        live.unavailable(script)
        live.finished()
        self.assertEqual(live.files, {page})
        self.assertEqual(live.monitors, {page: original, style: css})
        live.changed(css, None, None, events.CREATED, style)
        self.assertIsNone(live.pending)
        live.changed(original, None, None, events.CREATED, page)
        self.assertIsNotNone(live.pending)
        live.flush()
        refresh.assert_called_once()
        live.reset(page)
        live.served(page)
        live.served(script)
        css.cancel.assert_called_once()
        self.assertEqual(set(live.monitors), {page, script})
        live.reset(Path("elsewhere.html"))
        live.unavailable(script)
        self.assertFalse(live.monitors)
        original.cancel.assert_called_once()

    def test_page_find_debounces_steps_and_reports_bounded_counts(self):
        controller, status = Mock(), Mock()
        options = Mock(WRAP_AROUND=1, CASE_INSENSITIVE=2, BACKWARDS=4)
        find = viewer.PageFind(controller, options, status)
        find.search("中文", False, -1)
        find.search("中文", False)
        controller.search.assert_called_once_with("中文", 7, find.LIMIT)
        find.found(controller, 1)
        status.assert_called_with("1 match")
        find.search("中文", False, 1)
        controller.search_next.assert_called_once_with()
        find.search("中文", False, -1)
        controller.search_previous.assert_called_once_with()
        find.search("new", True, 1)
        controller.search.assert_called_with("new", 1, find.LIMIT)
        find.found(controller, 2**32 - 1)
        status.assert_called_with(f"{find.LIMIT}+ matches")
        find.found(controller)
        status.assert_called_with("No matches")
        find.search("", True)
        find.found(controller, 42)
        status.assert_called_with("")

    def test_page_find_reload_counts_only_until_navigation(self):
        controller, status = Mock(), Mock()
        options = Mock(WRAP_AROUND=1, CASE_INSENSITIVE=2, BACKWARDS=4)
        find = viewer.PageFind(controller, options, status)
        find.search("text", False)
        controller.reset_mock()
        find.begin_load()
        find.finish_load(find.loading, "text", False)
        controller.count_matches.assert_called_once_with("text", 3, find.LIMIT)
        controller.search.assert_not_called()
        find.counted(controller, 3)
        find.found(controller, 9)
        status.assert_called_with("3 matches")
        find.search("text", False, 1)
        controller.search.assert_called_once_with("text", 3, find.LIMIT)
        find.found(controller, 2)
        find.counted(controller, 7)
        status.assert_called_with("2 matches")
        find.clear()
        find.counted(controller, 12)
        status.assert_called_with("")

    def test_page_find_uses_latest_intent_after_loading(self):
        controller = Mock()
        options = Mock(WRAP_AROUND=1, CASE_INSENSITIVE=2, BACKWARDS=4)
        find = viewer.PageFind(controller, options, Mock())
        find.begin_load()
        first = find.loading
        find.search("text", False, 1)
        find.search("text", False, -1)
        find.search("text", False)
        find.begin_load()
        find.finish_load(first, "text", False)
        controller.search.assert_not_called()
        find.finish_load(find.loading, "text", False)
        controller.search.assert_called_once_with("text", 7, find.LIMIT)
        find.begin_load()
        find.search("text", False, -1)
        find.finish_load(find.loading, "new", True)
        controller.search.assert_called_with("new", 1, find.LIMIT)
        find.begin_load()
        find.search("new", True, -1)
        find.clear()
        find.finish_load(find.loading, "", True)
        self.assertEqual(controller.search.call_count, 2)
        controller.count_matches.assert_not_called()

    def test_zoom_step_reset_and_bounds(self):
        self.assertEqual(viewer.zoom_level(1, 1), 1.15)
        self.assertEqual(viewer.zoom_level(1.15, -1), 1)
        for step, limit in [(1, 3), (-1, .3)]:
            level = 1
            for _ in range(20):
                level = viewer.zoom_level(level, step)
                self.assertLessEqual(level, 3)
                self.assertGreaterEqual(level, .3)
            self.assertEqual(level, limit)
            self.assertEqual(viewer.zoom_level(level, 0), 1)

    def preview_until(self, check_page):
        from gi.repository import GLib
        deadline = time.monotonic() + 15
        errors = []

        def tick():
            from gi.repository import Gtk
            try:
                if time.monotonic() >= deadline:
                    self.fail("Timed out waiting for the WebKit preview")
                for window, view in page_windows():
                    if check_page(window, view):
                        window.destroy()
                        return False
            except Exception as error:
                # GLib otherwise drops the callback and keeps Gtk.main running.
                errors.append(error)
                Gtk.main_quit()
                for window in Gtk.Window.list_toplevels():
                    window.destroy()
                return False
            return True

        source = GLib.timeout_add(100, tick)
        try:
            self.assertTrue(viewer.preview(self.page))
        finally:
            if GLib.MainContext.default().find_source_by_id(source):
                GLib.source_remove(source)
        if errors:
            raise errors[0]

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_zoom_toolbar_and_shortcuts_share_level_across_live_reload(self):
        self.page.write_text("<title>before</title>preview")
        stage = 0

        def check_page(window, view):
            nonlocal stage
            from gi.repository import Gdk, Gtk
            header = window.get_titlebar()
            children = header.get_children()
            external = next(b for b in children if (b.get_tooltip_text() or "").startswith("Open original"))
            group = next(child for child in children if isinstance(child, Gtk.Box))
            smaller, reset, larger = group.get_children()
            entry = next(c for c in descendants(window) if isinstance(c, Gtk.SearchEntry))
            ctrl = Gdk.ModifierType.CONTROL_MASK

            def check_level(percent):
                self.assertEqual(round(view.get_zoom_level() * 100), percent)
                self.assertEqual(reset.get_label(), f"{percent}%")
                self.assertEqual(smaller.get_sensitive(), percent > 30)
                self.assertEqual(larger.get_sensitive(), percent < 300)
                self.assertTrue(entry.is_focus())

            if stage == 0 and view.get_title() == "before":
                key(window, Gdk.KEY_f, ctrl)
                entry.set_text("preview")
                check_level(100)
                for k, percent in [
                    (Gdk.KEY_equal, 115), (Gdk.KEY_minus, 100), (Gdk.KEY_plus, 115),
                    (Gdk.KEY_KP_0, 100), (Gdk.KEY_KP_Add, 115), (Gdk.KEY_KP_Subtract, 100),
                ]:
                    key(window, k, ctrl)
                    check_level(percent)
                stage = 1
            elif stage == 1:
                if window.get_size().width > 640:
                    window.resize(620, 540)
                    return False
                self.assertFalse(external.get_label())
                self.assertIsNotNone(external.get_image())
                self.assertTrue(all(b.get_mapped() for b in group.get_children()))
                self.assertGreaterEqual(group.get_allocated_width(), group.get_preferred_width().minimum_width)
                for _ in range(12):
                    smaller.clicked()
                check_level(30)
                key(window, Gdk.KEY_minus, ctrl)
                check_level(30)
                for _ in range(20):
                    larger.clicked()
                check_level(300)
                reset.clicked()
                check_level(100)
                larger.clicked()
                check_level(115)
                self.page.write_text("<title>after</title>preview updated")
                stage = 2
            elif stage == 2 and view.get_title() == "after" and not view.is_loading():
                check_level(115)
                self.assertEqual(entry.get_text(), "preview")
                key(window, Gdk.KEY_0, ctrl)
                check_level(100)
                window.resize(1120, 760)
                stage = 3
            return stage == 3 and external.get_label() == "Open in browser"

        self.preview_until(check_page)
        self.assertEqual(stage, 3)

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_find_navigates_rendered_text_and_preserves_scroll_on_save(self):
        def write_page(extra):
            self.page.write_text(
                '<!doctype html><body style="height:4600px">测试 Alpha'
                '<div style="margin-top:2100px">测试 ALPHA</div>'
                f'<p>{extra}</p>'
                '<script>history.scrollRestoration = "manual";'
                'setInterval(() => document.title = String(scrollY), 50)</script>'
            )

        write_page("")
        steps = []

        def check_page(window, view):
            from gi.repository import Gdk, Gtk, WebKit2
            bar = window.get_child().get_children()[0]
            query = next(child for child in descendants(bar) if isinstance(child, Gtk.SearchEntry))
            _, case, _, _, result = query.get_parent().get_children()
            count = result.get_text()
            top = view.get_title() or ""
            if not steps and top == "0":
                key(window, Gdk.KEY_f, Gdk.ModifierType.CONTROL_MASK)
                for _ in range(2):
                    key(window, Gdk.KEY_R, Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.SHIFT_MASK)
                    self.assertTrue(query.is_focus())
                query.set_text("测试 Alpha")
                steps.append("open")
            elif steps == ["open"] and count == "2 matches":
                case.set_active(True)
                steps.append("case")
            elif len(steps) == 2 and count == "1 match":
                query.set_text("测试")
                steps.append("edit")
            elif len(steps) == 3 and count == "2 matches":
                key(window, Gdk.KEY_Return)
                steps.append("next")
            elif len(steps) == 4 and top.isdigit() and int(top) > 1000:
                key(window, Gdk.KEY_Return, Gdk.ModifierType.SHIFT_MASK)
                steps.append("previous")
            elif len(steps) == 5 and top == "0":
                key(window, Gdk.KEY_F3)
                steps.append("F3")
            elif len(steps) == 6 and top.isdigit() and int(top) > 1000:
                write_page("测试")
                steps.append("save")
            elif len(steps) == 7 and count == "3 matches" and top.isdigit() and int(top) > 1000:
                def find_while_loading(_view, event):
                    if event == WebKit2.LoadEvent.STARTED:
                        query.set_text("测试 Alpha")
                        key(window, Gdk.KEY_F3)
                        steps.append("loading")

                view.connect("load-changed", find_while_loading)
                write_page("updated")
                steps.append("reload")
            elif len(steps) == 9 and count == "1 match" and top == "0":
                key(window, Gdk.KEY_Escape)
                steps.append((bar.get_search_mode(), result.get_text()))
            return len(steps) == 10

        self.preview_until(check_page)
        self.assertEqual(steps, [
            "open", "case", "edit", "next", "previous", "F3", "save", "reload", "loading", (False, "")
        ])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_live_recovers_missing_page_and_styles_after_atomic_replacements(self):
        style = self.root / "theme.css"
        backup = self.root / "page.bak"
        self.page.write_text(
            '<!doctype html><link rel="stylesheet" href="theme.css">'
            '<body><script>document.title = getComputedStyle(document.body)'
            '.getPropertyValue("--theme") || "missing"</script>'
        )

        def replace(name):
            temp = style.with_suffix(".tmp")
            temp.write_text(f"body{{--theme:{name}}}")
            temp.replace(style)

        replace("original")
        loads = []
        stage = 0
        since = 0

        def check_page(window, view):
            nonlocal stage, since
            from gi.repository import WebKit2
            title = view.get_title()
            if stage == 0 and title == "original":
                def record(_view, event):
                    if event == WebKit2.LoadEvent.STARTED:
                        loads.append(event)

                view.connect("load-changed", record)
                self.page.rename(backup)
                replace("duringGap")
                since = time.monotonic()
                stage = 1
            elif stage == 1 and time.monotonic() - since > .8:
                self.assertEqual(loads, [], "keep the last good page during a rename")
                self.assertEqual(title, "original")
                view.reload_bypass_cache()
                stage = 2
            elif stage == 2 and loads and not view.is_loading():
                self.assertIn("Cannot read page", window.get_titlebar().get_subtitle())
                style.unlink()
                backup.replace(self.page)
                stage = 3
            elif stage == 3 and title == "missing":
                for name in ("first", "second", "third"):
                    replace(name)
                stage = 4
            elif stage == 4 and title == "third":
                replace("final")
                stage = 5
            elif stage == 5 and title == "final":
                self.page.write_text("<title>standalone</title>")
                stage = 6
            elif stage == 6 and title == "standalone" and not view.is_loading():
                replace("unused")
                since = time.monotonic()
                stage = 7
            return stage == 7 and time.monotonic() - since > .8

        self.preview_until(check_page)
        self.assertEqual(len(loads), 5)

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_live_updates_keep_scroll_and_follow_atomic_saves(self):
        css = self.root / "theme.css"
        css.write_text("body { color: rgb(1, 2, 3) }")
        self.page.write_text(
            '<!doctype html><link rel="stylesheet" href="theme.css?v=1">'
            '<body style="height:4000px"><script>'
            'const color = getComputedStyle(document.body).color;'
            'if (color === "rgb(1, 2, 3)") scrollTo(0, 900);'
            'setTimeout(() => document.title = color + "/" + scrollY, 450);'
            '</script></body>'
        )
        titles = []
        saved = 0

        def check_page(window, view):
            nonlocal saved
            from gi.repository import Gtk

            title = view.get_title()
            if title and title.startswith("rgb(") and title not in titles:
                titles.append(title)
            if not saved and title == "rgb(1, 2, 3)/900":
                for button in window.get_titlebar().get_children():
                    if isinstance(button, Gtk.ToggleButton) and button.get_label() == "Live":
                        if not button.get_active():
                            self.fail("Live should be active by default")
                        saved = 1
                        temp = css.with_suffix(".tmp")
                        temp.write_text("body { color: rgb(11, 22, 33) }")
                        temp.replace(css)
            if saved == 1 and title == "rgb(11, 22, 33)/900":
                saved = 2
                self.page.write_text(self.page.read_text().replace(
                    "const color = getComputedStyle(document.body).color;",
                    "const color = 'rgb(7, 8, 9)';"
                ))
            return len(titles) == 3

        self.preview_until(check_page)
        self.assertEqual(titles, ["rgb(1, 2, 3)/900", "rgb(11, 22, 33)/900", "rgb(7, 8, 9)/900"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_reading_anchor_survives_insertions_above_it_and_live_can_pause(self):
        def write_page(height):
            self.page.write_text(
                '<!doctype html><body style="margin:0">'
                f'<div style="height:{height}px"></div>'
                '<section id="章节 &quot;A&quot;" style="height:3000px">Reading</section>'
                '<script>history.scrollRestoration = "manual";'
                f'const height = {height};'
                'if (height === 800) scrollTo(0, 900);'
                'setTimeout(() => document.title = height + "/" + scrollY, 450);'
                '</script></body>'
            )

        write_page(800)
        titles = []
        paused = None

        def check_page(window, view):
            nonlocal paused
            from gi.repository import Gtk

            title = view.get_title()
            if title and title[:1].isdigit() and title not in titles:
                titles.append(title)
                if title == "800/900":
                    write_page(1100)
                elif title == "1100/1200":
                    for button in window.get_titlebar().get_children():
                        if isinstance(button, Gtk.ToggleButton) and button.get_label() == "Live":
                            button.set_active(False)
                            paused = time.monotonic()
                            write_page(1400)
            return (paused and time.monotonic() - paused > 1.4)

        self.preview_until(check_page)
        self.assertIsNotNone(paused, titles)
        self.assertEqual(titles, ["800/900", "1100/1200"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_webkit_renders_local_styles_scripts_and_utf8(self):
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
        titles = []

        def check_page(window, view):
            titles.append(view.get_title())
            return titles[-1] == expected

        self.preview_until(check_page)
        self.assertIn(expected, titles)


if __name__ == "__main__":
    unittest.main()
