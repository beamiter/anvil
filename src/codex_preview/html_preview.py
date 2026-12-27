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
    window.add(view)

    def serve(request):
        try:
            relative, mime = local_asset(request.get_uri(), path.name)
            data = read_asset(root, relative)
            status = 200
        except (ValueError, KeyError, OSError):
            status, mime, data = 404, "text/plain", b"Local resource unavailable"
            if request.get_uri() == uri:
                header.set_subtitle("Cannot read page — try the system browser")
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

    back = add_button("go-previous-symbolic", "Back", lambda _: view.go_back())
    back.set_sensitive(False)
    add_button("view-refresh-symbolic", "Reload (Ctrl+R)", lambda _: view.reload_bypass_cache())
    external = add_button("web-browser-symbolic", "Open original file in browser (Ctrl+O)", open_browser, True)
    external.set_label("Open in browser")
    external.set_always_show_image(True)

    def key(_window, event):
        if event.keyval == Gdk.KEY_Escape:
            window.destroy()
        elif event.keyval == Gdk.KEY_F5:
            view.reload_bypass_cache()
        elif event.state & Gdk.ModifierType.CONTROL_MASK:
            k = Gdk.keyval_to_lower(event.keyval)
            if k == Gdk.KEY_w:
                window.destroy()
            elif k == Gdk.KEY_r:
                view.reload_bypass_cache()
            elif k == Gdk.KEY_o:
                open_browser()
            elif k in (Gdk.KEY_plus, Gdk.KEY_equal, Gdk.KEY_minus, Gdk.KEY_0):
                factor = 1 / 1.15 if k == Gdk.KEY_minus else 1.15
                zoom = 1 if k == Gdk.KEY_0 else view.get_zoom_level() * factor
                view.set_zoom_level(min(3, max(.3, zoom)))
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
    view.connect("load-changed", lambda v, _: back.set_sensitive(v.can_go_back()))
    view.connect("web-process-terminated", lambda *_: header.set_subtitle("Page stopped — reload or open in browser"))
    window.connect("key-press-event", key)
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
