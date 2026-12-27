"""Private WebKitGTK window for one explicitly opened Codex HTML file.

Embedded in the host binary and run with isolated Python. No terminal bridge,
HTTP listener, saved browser profile or access to the user's browsing session.
"""
import os
from pathlib import Path
import stat
import sys
from urllib.parse import quote, unquote, urlsplit

ORIGIN = "preview://local/"
MIN_ZOOM, MAX_ZOOM = .3, 3.0
FORMATS = {
    ".html": "text/html", ".htm": "text/html", ".xhtml": "application/xhtml+xml",
    ".css": "text/css", ".js": "text/javascript", ".mjs": "text/javascript",
    ".json": "application/json", ".wasm": "application/wasm", ".svg": "image/svg+xml",
    ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".png": "image/png",
    ".gif": "image/gif", ".webp": "image/webp", ".avif": "image/avif",
    ".ico": "image/x-icon", ".woff2": "font/woff2", ".woff": "font/woff",
    ".ttf": "font/ttf", ".otf": "font/otf", ".mp4": "video/mp4", ".webm": "video/webm",
    ".mp3": "audio/mpeg", ".ogg": "audio/ogg", ".wav": "audio/wav",
    ".glb": "model/gltf-binary", ".gltf": "model/gltf+json", ".bin": "application/octet-stream",
}
POLICY = (
    "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; "
    "img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; "
    "connect-src 'self'; worker-src 'self' blob:; base-uri 'self'; form-action 'none'"
)


def local_asset(uri, entry=None):
    if not uri.startswith(ORIGIN):
        raise ValueError("outside preview")
    name = unquote(urlsplit(uri).path[1:], errors="strict")
    if name != entry and (
        any(not part or part.startswith(".") for part in name.split("/")) or "\\" in name
    ):
        raise ValueError("invalid asset path")
    path = Path(name)
    return path, FORMATS[path.suffix.lower()]


def read_asset(root, relative):
    # Walk from the selected directory by descriptor. Never follow a page's
    # symlink out of the preview tree or block on a named pipe.
    flags = os.O_RDONLY | os.O_NOFOLLOW
    directory = os.open(root, flags | os.O_DIRECTORY)
    try:
        for part in relative.parts[:-1]:
            child = os.open(part, flags | os.O_DIRECTORY, dir_fd=directory)
            os.close(directory)
            directory = child
        fd = os.open(relative.name, flags | os.O_NONBLOCK, dir_fd=directory)
    finally:
        os.close(directory)
    with os.fdopen(fd, "rb") as stream:
        limit = 64 * 1024 * 1024
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
            raise ValueError("invalid resource")
        data = stream.read(info.st_size + 1)
        if len(data) != info.st_size:
            raise ValueError("resource changed during read")
        return data


# Use an isolated WebKit world. Only the current document's position crosses
# the reload, never a page script, a DOM reference or a persisted preference.
WORLD = "codex-local-reading-position"
CAPTURE = """
(() => {
    const position = {x: scrollX, y: scrollY};
    if (scrollY > 0) {
        const stack = document.elementsFromPoint(innerWidth / 2, innerHeight / 4);
        for (const element of stack) {
            if (!element.id || element.id.length > 512 ||
                element === document.body || element === document.documentElement ||
                /^(sticky|fixed)$/.test(getComputedStyle(element).position)) continue;
            if (document.getElementById(element.id) !== element) continue;
            position.id = element.id;
            position.top = element.getBoundingClientRect().top;
            break;
        }
    }
    return JSON.stringify(position);
})()
"""
RESTORE = """
const saved = JSON.parse(position);
const anchor = saved.id && document.getElementById(saved.id);
let top = saved.y;
if (anchor && anchor.getClientRects().length &&
    !/^(sticky|fixed)$/.test(getComputedStyle(anchor).position)) {
    top = scrollY + anchor.getBoundingClientRect().top - saved.top;
}
scrollTo({left: saved.x, top, behavior: "instant"});
"""


class LiveReload:
    """Watch only files successfully served for the current local page."""

    LIMIT = 128

    def __init__(self, root, reload_page, warn, gio, glib):
        self.root = root
        self.reload_page = reload_page
        self.warn = warn
        self.gio = gio
        self.glib = glib
        self.enabled = False
        self.page = None
        self.page_missing = False
        self.files = set()
        self.overflow = False
        self.monitors = {}
        self.pending = None

    def reset(self, page=None):
        # During a same-page reload a build may still be replacing the HTML
        # or one of its assets. Keep the old watches until we know which of
        # those files this request still needs, including transient failures.
        if page is not None and page == self.page:
            self.cancel_pending()
        else:
            self.stop()
        self.page = page
        self.page_missing = False
        self.files.clear()
        self.overflow = False

    def unavailable(self, relative):
        # Never start a new watch on an unreadable or untrusted path.
        if relative in self.monitors:
            self.served(relative)
            if relative == self.page:
                self.page_missing = True

    def finished(self):
        # A 404 page cannot tell us which dependencies are still in use.
        # Leave their previous watches dormant until the HTML returns.
        if self.page_missing:
            return
        for relative in self.monitors.keys() - self.files:
            self.monitors.pop(relative).cancel()

    def cancel_pending(self):
        if self.pending is not None:
            self.glib.source_remove(self.pending)
            self.pending = None

    def stop(self):
        self.cancel_pending()
        monitors, self.monitors = self.monitors, {}
        for monitor in monitors.values():
            monitor.cancel()

    def enable(self, active):
        self.enabled = active
        if active:
            for relative in self.files:
                self.watch(relative)
            if self.overflow:
                self.warn("Live preview limit reached — use Reload for other files")
        else:
            self.stop()

    def served(self, relative):
        if relative in self.files:
            return
        if len(self.files) >= self.LIMIT:
            if self.enabled and not self.overflow:
                self.warn("Live preview limit reached — use Reload for other files")
            self.overflow = True
            return
        self.files.add(relative)
        if self.enabled:
            self.watch(relative)

    def watch(self, relative):
        if relative in self.monitors:
            return
        if len(self.monitors) >= self.LIMIT:
            # Make room for a new dependency without exceeding the cap,
            # even while a previous page's watches await reconciliation.
            stale = next(name for name in self.monitors if name not in self.files)
            self.monitors.pop(stale).cancel()
        try:
            file = self.gio.File.new_for_path(str(self.root / relative))
            monitor = file.monitor_file(self.gio.FileMonitorFlags.NONE, None)
        except self.glib.Error:
            self.warn("Live preview unavailable for some files — use Reload")
            return
        self.monitors[relative] = monitor
        monitor.connect("changed", self.changed, relative)

    def changed(self, monitor, file, _other, event, relative):
        if relative not in self.files or self.monitors.get(relative) is not monitor:
            return
        # GIO can report both names of a rename to a single-file monitor.
        # Moving index.html to index.bak must not reload the missing page.
        if file is not None and file.get_path() != str(self.root / relative):
            return
        events = self.gio.FileMonitorEvent
        if relative == self.page and event == events.DELETED:
            self.page_missing = True
            self.cancel_pending()
            return
        if event not in (events.CHANGED, events.CHANGES_DONE_HINT, events.CREATED):
            return
        if relative == self.page:
            self.page_missing = False
        if self.page_missing:
            return
        # Editors may replace a file atomically or save several assets together.
        self.cancel_pending()
        self.pending = self.glib.timeout_add(300, self.flush)

    def flush(self):
        self.pending = None
        self.reload_page()
        return False


class PageFind:
    """Keep the search inside WebKit. Never send the query to a page script."""

    LIMIT = 1000

    def __init__(self, controller, options, report):
        self.controller = controller
        self.options = options
        self.report = report
        self.query = None
        self.counting = False
        self.loading = None
        self.pending = None
        controller.connect("found-text", self.found)
        controller.connect("failed-to-find-text", self.found)
        controller.connect("counted-matches", self.counted)

    def clear(self):
        self.pending = None
        if self.query is not None:
            self.query = None
            self.controller.search_finish()
            self.report("")

    def begin_load(self):
        if self.loading is None:
            previous = self.query
            self.clear()
            self.pending = previous, 0
        self.loading = object()

    def finish_load(self, token, text, match_case):
        if token is None or token is not self.loading:
            return  # A newer navigation superseded this scroll restoration.
        self.loading = None
        previous, step = self.pending or (None, 0)
        self.pending = None
        unchanged = previous == (text, match_case)
        self.search(text, match_case, step if unchanged else 0, count_only=unchanged and not step)

    def search(self, text, match_case, step=0, count_only=False):
        if not text:
            self.clear()
            return
        if self.loading is not None:
            # A delayed search-changed must not erase an explicit direction.
            if step:
                self.pending = (text, match_case), step
            return
        if self.query == (text, match_case):
            if not step:
                return  # A delayed SearchEntry update after an explicit Enter.
            if not self.counting:
                if step < 0:
                    self.controller.search_previous()
                else:
                    self.controller.search_next()
                return
        self.clear()
        self.query = text, match_case
        self.counting = count_only
        flags = self.options.WRAP_AROUND
        if not match_case:
            flags |= self.options.CASE_INSENSITIVE
        self.report("Searching…")
        if count_only:
            # Starting a new search would scroll to the first match, overriding
            # the reading position restored after a save.
            self.controller.count_matches(text, flags, self.LIMIT)
        else:
            if step < 0:
                flags |= self.options.BACKWARDS
            self.controller.search(text, flags, self.LIMIT)

    def found(self, _controller, count=0):
        if self.query is not None and not self.counting:
            self.show_count(count)

    def counted(self, _controller, count):
        if self.query is not None and self.counting:
            self.show_count(count)

    def show_count(self, count):
        if count > self.LIMIT:  # WebKit returns G_MAXUINT on overflow.
            self.report(f"{self.LIMIT}+ matches")
        elif count == 0:
            self.report("No matches")
        else:
            self.report("1 match" if count == 1 else f"{count} matches")


def zoom_level(current, direction):
    """Keep the original 15% steps, with an exact reset and bounded ends."""
    if not direction:
        return 1.0
    level = current * 1.15 if direction > 0 else current / 1.15
    return max(MIN_ZOOM, min(MAX_ZOOM, round(level, 6)))


def install_zoom(header, view, gtk):
    group = gtk.Box()
    group.get_style_context().add_class("linked")
    smaller = gtk.Button.new_from_icon_name("zoom-out-symbolic", gtk.IconSize.BUTTON)
    reset = gtk.Button(label="100%")
    larger = gtk.Button.new_from_icon_name("zoom-in-symbolic", gtk.IconSize.BUTTON)

    def zoom(direction):
        view.set_zoom_level(zoom_level(view.get_zoom_level(), direction))

    for button, step, label in [
        (smaller, -1, "Zoom out (Ctrl+−)"),
        (reset, 0, "Reset zoom to 100% (Ctrl+0)"),
        (larger, 1, "Zoom in (Ctrl++)"),
    ]:
        button.set_focus_on_click(False)
        button.set_tooltip_text(label)
        button.get_accessible().set_name(label)
        button.connect("clicked", lambda _, direction=step: zoom(direction))
        group.add(button)
    header.pack_end(group)

    def sync(*_):
        # WebKit may store the requested level at single precision.
        level = round(view.get_zoom_level(), 6)
        smaller.set_sensitive(level > MIN_ZOOM)
        larger.set_sensitive(level < MAX_ZOOM)
        reset.set_label(f"{level:.0%}")
        reset.get_child().set_width_chars(5)
        reset.get_accessible().set_name(f"Zoom {level:.0%}, reset to 100% (Ctrl+0)")

    view.connect("notify::zoom-level", sync)
    sync()
    return zoom


def browser(path):
    # Some desktops associate text/html with an editor. Ask for the default
    # web browser explicitly and pass the original file as one encoded URI.
    try:
        from gi.repository import Gio, GLib
    except ImportError:
        return False
    try:
        app = Gio.AppInfo.get_default_for_uri_scheme("https")
        return bool(app and app.launch_uris([path.as_uri()], None))
    except GLib.Error:
        return False


def preview(path):
    import gi
    gi.require_version("Gdk", "3.0")
    gi.require_version("Gtk", "3.0")
    gi.require_version("WebKit2", "4.1")
    gi.require_version("Soup", "3.0")
    from gi.repository import Gdk, Gio, GLib, Gtk, Soup, WebKit2

    if not Gtk.init_check()[0]:
        return False
    root = path.parent.resolve(strict=True)
    uri = ORIGIN + quote(path.name, safe="")
    context = WebKit2.WebContext.new_ephemeral()
    manager = context.get_security_manager()
    manager.register_uri_scheme_as_secure("preview")
    manager.register_uri_scheme_as_cors_enabled("preview")
    window = Gtk.Window()
    window.set_default_size(1120, 760)
    window.set_position(Gtk.WindowPosition.CENTER)
    header = Gtk.HeaderBar(title=path.name, subtitle="Local web preview", show_close_button=True)
    window.set_titlebar(header)
    view = WebKit2.WebView.new_with_context(context)
    settings = view.get_settings()
    settings.set_default_charset("UTF-8")
    settings.set_enable_webgl(True)
    settings.set_javascript_can_open_windows_automatically(False)
    settings.set_javascript_can_access_clipboard(False)
    if hasattr(settings, "set_enable_webrtc"):
        settings.set_enable_webrtc(False)
    settings.set_allow_file_access_from_file_urls(False)
    settings.set_allow_universal_access_from_file_urls(False)
    content = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    window.add(content)
    search_bar = Gtk.SearchBar(show_close_button=True)
    content.pack_start(search_bar, False, False, 0)
    content.pack_start(view, True, True, 0)
    revision = 0
    saved = None

    def reload_on_save():
        nonlocal revision
        revision += 1
        token, page = revision, view.get_uri()
        if (view.is_loading() or not hasattr(view, "evaluate_javascript")
                or not hasattr(view, "call_async_javascript_function")):
            view.reload_bypass_cache()
            return

        def captured(web, result):
            nonlocal saved
            if token != revision or not live.enabled or live.page_missing or web.get_uri() != page:
                return
            try:
                value = web.evaluate_javascript_finish(result)
                if value.is_string():
                    saved = (page, value.to_string())
            except GLib.Error:
                pass  # WebKit still has its normal scroll restoration.
            web.reload_bypass_cache()

        view.evaluate_javascript(CAPTURE, -1, WORLD, None, None, captured)

    live = LiveReload(root, reload_on_save, header.set_subtitle, Gio, GLib)

    def serve(request):
        relative = None
        try:
            relative, mime = local_asset(request.get_uri(), path.name)
            data = read_asset(root, relative)
            live.served(relative)
            status = 200
        except (ValueError, KeyError, OSError):
            status, mime, data = 404, "text/plain", b"Local resource unavailable"
            live.unavailable(relative)
            if relative is not None and relative == live.page:
                header.set_subtitle("Cannot read page — Reload to retry")
        stream = Gio.MemoryInputStream.new_from_bytes(GLib.Bytes.new(data))
        response = WebKit2.URISchemeResponse.new(stream, len(data))
        response.set_status(status, None)
        response.set_content_type(mime)
        headers = Soup.MessageHeaders.new(Soup.MessageHeadersType.RESPONSE)
        headers.replace("Content-Type", mime)
        headers.append("Content-Security-Policy", POLICY)
        headers.append("Cache-Control", "no-store")
        headers.append("X-Content-Type-Options", "nosniff")
        response.set_http_headers(headers)
        request.finish_with_response(response)

    def decide(_view, decision, kind):
        if kind == WebKit2.PolicyDecisionType.RESPONSE:
            if decision.is_mime_type_supported():
                return False
        elif kind == WebKit2.PolicyDecisionType.NAVIGATION_ACTION:
            target = decision.get_navigation_action().get_request().get_uri()
            if target.startswith(ORIGIN):
                return False
        decision.ignore()
        header.set_subtitle("Local preview only — use the browser for external pages")
        return True

    def open_browser(*_):
        if not browser(path):
            try:
                Gio.AppInfo.launch_default_for_uri(path.as_uri(), None)
            except GLib.Error:
                header.set_subtitle("Could not launch the system browser")

    def add_button(icon, label, callback, end=False):
        button = Gtk.Button.new_from_icon_name(icon, Gtk.IconSize.BUTTON)
        button.set_tooltip_text(label)
        button.get_accessible().set_name(label)
        button.connect("clicked", callback)
        (header.pack_end if end else header.pack_start)(button)
        return button

    back = add_button("go-previous-symbolic", "Back (Alt+Left)", lambda _: view.go_back())
    forward = add_button("go-next-symbolic", "Forward (Alt+Right)", lambda _: view.go_forward())
    add_button("view-refresh-symbolic", "Reload (Ctrl+R)", lambda _: view.reload_bypass_cache())
    toggle = Gtk.ToggleButton(label="Live")
    toggle.set_tooltip_text("Reload on save (Ctrl+Shift+R)")
    toggle.set_focus_on_click(False)

    def toggle_live(button):
        nonlocal revision, saved
        revision += 1
        saved = None
        header.set_subtitle("Local web preview")
        live.enable(button.get_active())

    toggle.connect("toggled", toggle_live)
    toggle.set_active(True)
    header.pack_start(toggle)

    search_tools = Gtk.Box(spacing=6)
    search_bar.add(search_tools)
    query = Gtk.SearchEntry(placeholder_text="Find in page…", max_length=256)
    search_bar.connect_entry(query)
    search_tools.pack_start(query, True, True, 0)
    match_case = Gtk.ToggleButton(label="Aa")
    match_case.set_tooltip_text("Match case")
    match_case.get_accessible().set_name("Match case")
    search_tools.pack_start(match_case, False, False, 0)
    result = Gtk.Label(width_chars=16)
    search_tools.pack_end(result, False, False, 0)
    find = PageFind(view.get_find_controller(), WebKit2.FindOptions, result.set_text)

    def open_find(*_):
        search_bar.set_search_mode(True)
        query.grab_focus()
        query.select_region(0, -1)

    def close_find(*_):
        search_bar.set_search_mode(False)

    def search_mode(*_):
        if not search_bar.get_search_mode():
            find.clear()
            view.grab_focus()

    def search(step=0):
        if search_bar.get_search_mode():
            if view.is_loading() and find.loading is None:
                find.begin_load()  # A reload can precede the STARTED signal.
            find.search(query.get_text(), match_case.get_active(), step)

    def entry_key(_entry, event):
        # GTK 3 emits activate for Return but not Shift+Return. Give the input
        # method the first opportunity to consume both keys.
        if (event.keyval in (Gdk.KEY_Return, Gdk.KEY_KP_Enter)
                and event.state & Gdk.ModifierType.SHIFT_MASK):
            search(-1)
            return True
        return False

    search_bar.connect("notify::search-mode-enabled", search_mode)
    query.connect("search-changed", lambda _: search())
    query.connect("activate", lambda _: search(1))
    query.connect_after("key-press-event", entry_key)
    query.connect("stop-search", close_find)
    query.connect("next-match", lambda _: search(1))
    query.connect("previous-match", lambda _: search(-1))
    match_case.connect("toggled", lambda _: search())
    for step, icon, label in [
        (-1, "go-up-symbolic", "Previous match (Shift+Enter or Shift+F3)"),
        (1, "go-down-symbolic", "Next match (Enter or F3)"),
    ]:
        button = Gtk.Button.new_from_icon_name(icon, Gtk.IconSize.BUTTON)
        button.set_tooltip_text(label)
        button.get_accessible().set_name(label)
        button.connect("clicked", lambda _, direction=step: search(direction))
        search_tools.pack_start(button, False, False, 0)

    add_button("edit-find-symbolic", "Find in page (Ctrl+F)", open_find)
    external = add_button("web-browser-symbolic", "Open original file in browser (Ctrl+O)", open_browser, True)
    external.set_always_show_image(True)
    zoom = install_zoom(header, view, Gtk)

    def update_header(width):
        # Keep zoom and active history controls usable in a narrow window.
        label = "Open in browser" if width >= 840 else ""
        if external.get_label() != label:
            external.set_label(label)
        for button, available in [(back, view.can_go_back()), (forward, view.can_go_forward())]:
            button.set_sensitive(available)
            button.set_visible(available or width >= 700)

    def loading(_view, event):
        nonlocal revision, saved
        if event == WebKit2.LoadEvent.STARTED:
            revision += 1
            find.begin_load()
            if saved and saved[0] != view.get_uri():
                saved = None
            try:
                page, _ = local_asset(view.get_uri() or "", path.name)
            except (ValueError, KeyError):
                page = None
            live.reset(page)
            header.set_subtitle("Local web preview")
        elif event == WebKit2.LoadEvent.COMMITTED:
            try:
                current, _ = local_asset(view.get_uri(), path.name)
                header.set_title(str(current))
            except (ValueError, KeyError):
                header.set_title(path.name)
        elif event == WebKit2.LoadEvent.FINISHED:
            live.finished()
            token = find.loading

            def ready(*_):
                text = query.get_text() if search_bar.get_search_mode() else ""
                find.finish_load(token, text, match_case.get_active())

            position, saved = saved, None
            if position and live.enabled and view.get_uri() == position[0]:
                # IDs may contain quotes and Unicode. Pass them as data, never code.
                args = GLib.Variant("a{sv}", {"position": GLib.Variant("s", position[1])})
                view.call_async_javascript_function(RESTORE, -1, args, WORLD, None, None, ready)
            else:
                ready()

    def key(_window, event):
        if event.keyval == Gdk.KEY_Escape:
            if search_bar.get_search_mode():
                if query.has_focus():
                    return False  # Let the input method or SearchEntry handle Escape.
                close_find()
            else:
                window.destroy()
        elif event.keyval == Gdk.KEY_F3 and search_bar.get_search_mode():
            search(-1 if event.state & Gdk.ModifierType.SHIFT_MASK else 1)
        elif event.keyval == Gdk.KEY_F5:
            view.reload_bypass_cache()
        elif event.state & Gdk.ModifierType.MOD1_MASK and event.keyval == Gdk.KEY_Left:
            if view.can_go_back():
                view.go_back()
        elif event.state & Gdk.ModifierType.MOD1_MASK and event.keyval == Gdk.KEY_Right:
            if view.can_go_forward():
                view.go_forward()
        elif event.state & Gdk.ModifierType.CONTROL_MASK:
            k = Gdk.keyval_to_lower(event.keyval)
            if k == Gdk.KEY_w:
                window.destroy()
            elif k == Gdk.KEY_f:
                open_find()
            elif k == Gdk.KEY_r and event.state & Gdk.ModifierType.SHIFT_MASK:
                toggle.set_active(not toggle.get_active())
            elif k == Gdk.KEY_r:
                view.reload_bypass_cache()
            elif k == Gdk.KEY_o:
                open_browser()
            elif k in (Gdk.KEY_plus, Gdk.KEY_equal, Gdk.KEY_KP_Add, Gdk.KEY_KP_Equal):
                zoom(1)
            elif k in (Gdk.KEY_minus, Gdk.KEY_KP_Subtract):
                zoom(-1)
            elif k in (Gdk.KEY_0, Gdk.KEY_KP_0):
                zoom(0)
            else:
                return False
        else:
            return False
        return True

    context.register_uri_scheme("preview", serve)
    context.connect("download-started", lambda _, download: download.cancel())
    view.connect("decide-policy", decide)
    view.connect("permission-request", lambda _, permission: permission.deny() or True)
    view.connect("run-file-chooser", lambda _, request: request.cancel() or True)
    update_header(window.get_default_size().width)
    window.connect("configure-event", lambda _, event: update_header(event.width))
    view.get_back_forward_list().connect("changed", lambda *_: update_header(window.get_size().width))
    view.connect("load-changed", loading)
    view.connect("web-process-terminated", lambda *_: header.set_subtitle("Page stopped — reload or open in browser"))
    window.connect("key-press-event", key)
    window.connect("destroy", lambda *_: live.enable(False))
    window.connect("destroy", Gtk.main_quit)
    window.show_all()
    view.grab_focus()
    view.load_uri(uri)
    Gtk.main()
    return True


def main():
    if len(sys.argv) != 2:
        return 1
    path = Path(sys.argv[1])
    if not path.is_absolute() or path.suffix.lower() not in (".html", ".htm", ".xhtml") or not path.is_file():
        return 1
    try:
        if preview(path):
            return 0
    except (ImportError, ValueError, AttributeError, OSError, RuntimeError, TypeError):
        pass
    if browser(path):
        return 0
    os.execlp("xdg-open", "xdg-open", str(path))


if __name__ == "__main__":
    sys.exit(main())
