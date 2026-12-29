"""Isolated, read-only decoder for one page of a held file descriptor.

Invoked via /usr/bin/python3 -I -B -c. No file names, shell, extraction,
office automation, embedded scripts, playlist loading or browser navigation.
Only a bounded UTF-8 or RGBA snapshot crosses back to the native UI.
"""
import io
import itertools
import re
import resource
import signal
import subprocess
import sys

MIB = 1024 * 1024
source = sys.stdin.buffer
kind, ext, number = sys.argv[1:]
page = int(number)
signal.alarm(12)
for key, limit in [(resource.RLIMIT_AS, 512 * MIB), (resource.RLIMIT_CPU, 6),
                   (resource.RLIMIT_FSIZE, 0), (resource.RLIMIT_CORE, 0)]:
    resource.setrlimit(key, (limit, limit))


def check_page(pages):
    if not 1 <= pages <= 10000 or page < 0:
        raise ValueError("invalid page count")
    if page >= pages:
        # Distinguish a stale page from an unreadable or damaged document.
        raise SystemExit(42)


def window(records, per_page):
    # Scan the bounded input once, retaining only the requested page.
    start = page * per_page
    items = []
    count = 0
    for count, record in enumerate(records, 1):
        if start < count <= start + per_page:
            items.append(record)
        if count > per_page * 10000:
            raise ValueError("too many pages")
    pages = max(1, (count + per_page - 1) // per_page)
    check_page(pages)
    span = f" · {start + 1}–{start + len(items)} / {count}" if pages > 1 else ""
    return items, pages, span


def emit(label, data, pages=1, width=0, height=0):
    check_page(pages)
    if isinstance(data, str):
        data = data.encode("utf-8", "replace")
        if len(data) > 180 * 1024:
            data = data[:180 * 1024].decode("utf-8", "ignore").encode() + b"\n... [preview truncated]"
    elif len(data) != width * height * 4 or len(data) > 16 * MIB:
        raise ValueError("pixels")
    header = f"{pages} {width} {height} {label}\n"
    sys.stdout.buffer.write(header.encode() + data)


def read_bounded(stream, limit):
    data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError("entry too large")
    return data


def run(*args, env=None):
    source.seek(0)
    return subprocess.run(args, check=True, timeout=5, stdin=source, env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL).stdout


def pdf():
    info = run("/usr/bin/pdfinfo", "-")
    pages = int(re.search(rb"^Pages:\s+(\d+)", info, re.M)[1])
    check_page(pages)
    n = str(page + 1)
    data = run("/usr/bin/pdftoppm", "-scale-to", "1600", "-singlefile", "-f", n, "-l", n, "-")
    header = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    width, height = int(header[1]), int(header[2])
    rgb = data[header.end():]
    if len(rgb) != width * height * 3 or width * height > 1600 ** 2:
        raise ValueError("invalid raster")
    rgba = bytearray(b"\xff" * (width * height * 4))
    for i in range(3):
        rgba[i::4] = rgb[i::3]
    emit("PDF", bytes(rgba), pages, width, height)


def enabled_formats(image, names):
    # Pillow can raise KeyError on an absent optional codec (e.g. AVIF)
    # before it reaches a supported format later in the list.
    image.init()
    return [name for name in names if name in image.OPEN]


def image():
    # Never let Pillow auto-select document / external-command plugins.
    if ext not in ("svg", "svgz"):
        try:
            from PIL import Image, ImageOps
            codecs = "PNG JPEG GIF WEBP BMP ICO ICNS TIFF AVIF JPEG2000 PPM TGA PSD XBM XPM PCX DDS"
            with Image.open(source, formats=enabled_formats(Image, codecs.split())) as pic:
                if pic.width * pic.height > 32 * MIB:
                    raise ValueError("image too large")
                pages = min(getattr(pic, "n_frames", 1), 128)
                check_page(pages)
                pic.seek(page)
                label = f"{pic.format} · {pic.width} × {pic.height}"
                pic.thumbnail((2048, 2048))
                pic = ImageOps.exif_transpose(pic).convert("RGBA")
                return emit(label, pic.tobytes(), pages, *pic.size)
        except (ImportError, KeyError, OSError):
            source.seek(0)
    # Stream without a base URI so librsvg cannot resolve external files.
    import gi
    gi.require_version("GdkPixbuf", "2.0")
    from gi.repository import GdkPixbuf
    loader = GdkPixbuf.PixbufLoader.new()

    def size(loader, w, h):
        ratio = min(1, 2048 / max(w, h))
        loader.set_size(max(1, int(w * ratio)), max(1, int(h * ratio)))

    loader.connect("size-prepared", size)
    loader.write(read_bounded(source, 64 * MIB))
    loader.close()
    pic = loader.get_pixbuf().add_alpha(False, 0, 0, 0)
    emit(ext.upper(), pic.get_pixels(), 1, pic.get_width(), pic.get_height())


def media():
    # Some distribution builds load OpenBLAS before FFmpeg can honor
    # -threads. Keep its workers within the decoder's existing memory budget.
    env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "OPENBLAS_NUM_THREADS": "1"}
    binary = "/usr/bin/ffmpeg"
    # Prefer seekable fd input. Older FFmpeg can stream from the same stdin
    # via pipe:0. Probe without media and never retry a failed decode.
    protocols = subprocess.run(
        [binary, "-hide_banner", "-protocols"], check=True, timeout=2, env=env,
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    ).stdout.partition(b"Output:")[0].split()
    if b"fd" in protocols:
        protocol, location = "fd", ["-fd", "0", "-i", "fd:"]
    elif b"pipe" in protocols:
        protocol, location = "pipe", ["-i", "pipe:0"]
    else:
        raise ValueError("no available stdin protocol")
    # Only the selected input protocol and ordinary media formats are allowed.
    args = [binary, "-v", "error", "-nostdin", "-threads", "1",
            "-filter_threads", "1", "-protocol_whitelist", protocol,
            "-format_whitelist", "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,flv,mpeg,mpegts,ogg,asf,mp3,wav,flac,aac,aiff,ac3",
            *location]
    if kind == "video":
        width, height = 960, 540
        args += ["-map", "0:v:0", "-vf",
                 "scale=960:540:force_original_aspect_ratio=decrease,pad=960:540:(ow-iw)/2:(oh-ih)/2"]
        label = "Video · first frame"
    else:
        width, height = 960, 240
        args += ["-filter_complex_threads", "1", "-filter_complex",
                 "[0:a:0]atrim=duration=60,aresample=8000,apad=whole_len=960,showwavespic=s=960x240:colors=0x2299dd"]
        label = "Audio · waveform · up to 60 s"
    rgba = run(*args, "-an", "-sn", "-frames:v", "1", "-threads", "1",
               "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1", env=env)
    # showwavespic returns a fully transparent frame for digital silence
    # and signals below its drawing resolution. Keep a visible zero line.
    if kind == "audio" and len(rgba) == width * height * 4 and not any(rgba[3::4]):
        start = (height // 2 - 1) * width * 4
        line = bytes((34, 153, 221, 255)) * width * 2
        rgba = rgba[:start] + line + rgba[start + len(line):]
        label = "Audio · flat waveform · up to 60 s"
    emit(label, rgba, 1, width, height)


def font():
    from PIL import Image, ImageDraw, ImageFont
    data = read_bounded(source, 16 * MIB)
    pic = Image.new("RGBA", (1000, 420), "#fafafa")
    draw = ImageDraw.Draw(pic)
    for y, size, line in [(10, 100, "Aa Bb Cc  0123"), (156, 42, "ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
                          (228, 42, "abcdefghijklmnopqrstuvwxyz"),
                          (310, 42, "0123456789   &?!@#$%   中文预览")]:
        face = ImageFont.truetype(io.BytesIO(data), size)
        draw.text((28, y), line, fill="#182031", font=face)
    emit(ext.upper(), pic.tobytes(), 1, *pic.size)


def table(rows, limit=200):
    import unicodedata

    def width(s):
        return sum(2 if unicodedata.east_asian_width(c) in "WF" else 1 for c in s)

    def cell(s):
        # Bound work before replacing newlines on repeated spreadsheet cells.
        return s[:49].replace("\n", " ↵ ").replace("\r", " ").replace("\t", " ")

    data = [[cell(v) for v in row] for row in itertools.islice(rows, limit + 1)]
    clipped = len(data) > limit
    data = data[:limit]
    # emit() caps text by UTF-8 bytes. Shorten long cells before that cap
    # can hide whole records, including on pages of wide CJK or emoji text.
    # Leave room for the sheet/table name and keep short cells intact.
    for size in (48, 32, 24, 16, 12, 8):
        view = [[s if len(s) <= size else s[:size - 1] + "…" for s in row] for row in data]
        widths = [max(map(width, col)) for col in itertools.zip_longest(*view, fillvalue="")]
        lines = [" │ ".join(s + " " * (w - width(s)) for s, w in zip(row, widths)).rstrip() for row in view]
        if len(lines) > 1:
            lines.insert(1, "─┼─".join("─" * w for w in widths))
        if clipped:
            lines.append(f"… [first {limit} rows]")
        body = "\n".join(lines)
        if len(body.encode("utf-8", "replace")) <= 176 * 1024:
            return body
    raise ValueError("oversized table page")


def data_file():
    import csv
    import json
    data = read_bounded(source, (16 if kind == "records" else 4) * MIB)
    if ext == "plist":
        import plistlib

        def display(value):
            if isinstance(value, bytes):
                return f"<{len(value)} bytes>"
            return str(value)

        value = plistlib.loads(data)
        return emit("PLIST", json.dumps(value, ensure_ascii=False, indent=2, default=display))
    if data.startswith((b"\xff\xfe", b"\xfe\xff")):
        raw = data.decode("utf-16")
    else:
        try:
            raw = data.decode("utf-8-sig")
        except UnicodeDecodeError:
            raw = data.decode("gb18030")
    if ext in ("csv", "tsv", "tab", "psv"):
        delimiter = "|" if ext == "psv" else "\t"
        if ext == "csv":
            # Compare logical rows. Sniffer counts physical lines on some
            # Python versions, misreading quoted multiline exports as commas.
            def score(candidate):
                sample = csv.reader(io.StringIO(raw[:8192], newline=""), delimiter=candidate)
                widths = [len(row) for row in itertools.islice(sample, 32) if row]
                if not widths or widths[0] < 2:
                    return (0, 0)
                return (widths.count(widths[0]) / len(widths), widths[0])

            scores = {candidate: score(candidate) for candidate in (",", ";", "\t")}
            best = max(scores.values())
            tied = [candidate for candidate, rank in scores.items() if rank == best]
            # Decimal commas may look as consistent as field separators.
            # A quoted field later in the file can resolve the ambiguity.
            delimiter = tied[0] if len(tied) == 1 else max(tied, key=lambda c: raw.count(c + '"'))
        # A half-written quoted record must not swallow the remaining rows
        # and turn a failed refresh into a seemingly shorter document.
        stream = io.StringIO(raw, newline="")
        reader = csv.reader(stream, delimiter=delimiter, strict=True)
        # Determine shape from every logical record, including ragged exports.
        # Validate through EOF before treating a page as stale on refresh.
        header = next(reader, [])
        count, width = 0, len(header)
        for count, row in enumerate(reader, 1):
            width = max(width, len(row))
            if count > 200 * 10000:
                raise ValueError("too many rows")
        _, offset, columns, pages, span = table_page([(count, width)])
        stream.seek(0)
        records = csv.reader(stream, delimiter=delimiter, strict=True)
        rows = itertools.islice(records, offset + 1, offset + 201)

        def project(row):
            return [row[i] if i < len(row) else "" for i in columns]

        body = table(itertools.chain([project(header)], map(project, rows)), limit=201)
        return emit(ext.upper() + span, body, pages)
    if ext in ("log", "srt", "vtt", "lrc"):
        if "\0" in raw:
            raise ValueError("binary input")
        lines, pages, span = window(io.StringIO(raw, newline=""), 300)
        return emit(ext.upper() + span, "".join(lines), pages)
    if ext in ("jsonl", "ndjson"):
        lines = (line for line in io.StringIO(raw) if line.strip())
        rows, pages, span = window(lines, 100)
        try:
            value = [json.loads(line) for line in rows]
            body = json.dumps(value, ensure_ascii=False, indent=2)
        except (ValueError, RecursionError):
            return emit(ext.upper() + span + " · unformatted", "".join(rows), pages)
        return emit(ext.upper() + span, body, pages)
    if ext == "ipynb":
        # Validate every cell before declaring a page missing. Never fall
        # back to raw JSON, which would include outputs and attachments.
        def sources():
            cells = json.loads(raw)["cells"]
            if not isinstance(cells, list):
                raise ValueError("invalid notebook cells")
            for cell in cells:
                kind, body = cell["cell_type"], cell["source"]
                if not isinstance(kind, str) or not isinstance(body, (list, str)):
                    raise ValueError("invalid notebook source")
                yield f"[{kind}]\n" + ("".join(body) if isinstance(body, list) else body)

        parts, pages, span = window(sources(), 20)
        return emit("Notebook · source cells" + span, "\n\n".join(parts), pages)
    try:
        value = json.loads(raw)
        emit(ext.upper(), json.dumps(value, ensure_ascii=False, indent=2))
    except (ValueError, KeyError, TypeError, RecursionError):
        if page:
            raise
        emit("Source · unformatted", raw)


def table_page(shapes):
    """Visit all column groups in a 200-row block before advancing rows."""
    sizes = []
    for rows, width in shapes:
        groups = max(1, (width + 15) // 16)
        sizes.append((max(1, (rows + 199) // 200) * groups, groups))
    pages = sum(size for size, _ in sizes)
    check_page(pages)
    remaining = page
    for index, (size, groups) in enumerate(sizes):
        if remaining < size:
            total, width = shapes[index]
            block, group = divmod(remaining, groups)
            offset, start = block * 200, group * 16
            end = min(width, start + 16)
            # Retain the first column for orientation, in addition to (not
            # instead of) all 16 data columns of a continuation page.
            columns = ([0] if group else []) + list(range(start, end))
            span = f" · {offset + 1}–{min(total, offset + 200)} / {total}" if total else ""
            if groups > 1:
                span += f" · cols {start + 1}–{end} / {width}"
                if group:
                    span += " + col 1"
            return index, offset, columns, pages, span
        remaining -= size


def database():
    import sqlite3
    from contextlib import closing
    data = read_bounded(source, 32 * MIB)
    # Only a self-contained main database. Never open WALs, journals or paths.
    if not data.startswith(b"SQLite format 3\0") or data[18:20] != b"\1\1":
        raise ValueError("not a standalone SQLite snapshot")

    def quote(name):
        return '"' + name.replace('"', '""') + '"'

    def display(value):
        if isinstance(value, bytes):
            return f"<BLOB {len(value)} B>"
        return "NULL" if value is None else str(value)

    with closing(sqlite3.connect(":memory:")) as db:
        db.deserialize(data)
        db.execute("PRAGMA trusted_schema=OFF")
        db.execute("PRAGMA temp_store=MEMORY")
        db.execute("PRAGMA query_only=ON")
        db.setlimit(sqlite3.SQLITE_LIMIT_LENGTH, 4 * MIB)
        without_rowid = {name: wr for schema, name, kind, _, wr, *_ in db.execute("PRAGMA main.table_list")
                         if schema == "main" and kind == "table" and not name.lower().startswith("sqlite_")}
        tables = sorted(without_rowid)
        if not tables:
            return emit("SQLite", "(no ordinary tables)")
        if len(tables) > 10000:
            raise ValueError("too many tables")
        # Count only physical tables and never evaluate a view or generated
        # column. Use the same table scan for each window, even with indexes.
        def physical_columns(table_name):
            return [row for row in db.execute(f"PRAGMA main.table_xinfo({quote(table_name)})")
                    if row[6] == 0]

        shapes = [(db.execute(f"SELECT count(*) FROM main.{quote(t)} NOT INDEXED").fetchone()[0],
                   len(physical_columns(t))) for t in tables]
        index, offset, selected, pages, span = table_page(shapes)
        name = quote(tables[index])
        # Exclude generated and hidden columns. Do not run views or functions.
        info = physical_columns(tables[index])
        columns = [info[i][1] for i in selected]
        order = ""
        if without_rowid[tables[index]]:
            # SQLite may choose a covering index despite NOT INDEXED for
            # WITHOUT ROWID tables. Use the complete declared key in order.
            keys = sorted((row[5], row[1]) for row in info if row[5])
            order = " ORDER BY " + ", ".join(quote(key) for _, key in keys)
        if not columns:
            raise ValueError("no ordinary columns")
        db.set_authorizer(lambda op, *_: sqlite3.SQLITE_OK if op in (sqlite3.SQLITE_SELECT, sqlite3.SQLITE_READ)
                          else sqlite3.SQLITE_DENY)
        fields = ", ".join(map(quote, columns))
        rows = db.execute(f"SELECT {fields} FROM main.{name} NOT INDEXED{order} LIMIT 200 OFFSET ?", (offset,))
        body = table(itertools.chain([columns], ([display(v) for v in row] for row in rows)), limit=201)
        emit(f"SQLite · table {index + 1}/{len(tables)}" + span, f"{tables[index][:128]!r}\n\n{body}", pages)


def message():
    from email import policy
    from email.parser import BytesParser
    from html.parser import HTMLParser

    class PlainText(HTMLParser):
        def __init__(self):
            super().__init__()
            self.lines = []
            self.skip = 0

        def handle_starttag(self, tag, attrs):
            if tag in ("script", "style", "head"):
                self.skip += 1
            elif tag in ("br", "p", "li", "div", "tr") and not self.skip:
                self.lines.append("\n")

        def handle_endtag(self, tag):
            if tag in ("script", "style", "head") and self.skip:
                self.skip -= 1

        def handle_data(self, data):
            if not self.skip:
                self.lines.append(data)

    mail = BytesParser(policy=policy.default).parsebytes(read_bounded(source, 4 * MIB))
    lines = [f"{k}: {mail[k]}" for k in ("Subject", "From", "To", "Cc", "Date") if k in mail]
    for part in mail.iter_attachments():
        lines.append(f"Attachment: {part.get_filename() or part.get_content_type()!r}")
    body = mail.get_body(preferencelist=("plain", "html"))
    if body:
        text = body.get_content()
        if body.get_content_type() == "text/html":
            parser = PlainText()
            parser.feed(text)
            parser.close()
            text = "".join(parser.lines).strip()
        lines.extend(["", text])
    emit("EML · text", "\n".join(lines))


# Only read a saved composite or thumbnail. Never open the document itself
# in an editor, render a scene, or follow links in a package manifest.
ART_PREVIEWS = {
    "kra": ("mergedimage.png", "preview.png"),
    "krz": ("mergedimage.png", "preview.png"),
    "ora": ("mergedimage.png", "Thumbnails/thumbnail.png"),
    "sketch": ("previews/preview@2x.png", "previews/preview.png"),
    "odg": ("Thumbnails/thumbnail.png",),
    "otg": ("Thumbnails/thumbnail.png",),
    "fcstd": ("thumbnails/Thumbnail.png",),
    "3mf": ("Metadata/thumbnail.png", "Metadata/plate_1.png", "Thumbnails/thumbnail.png"),
}


def packed_image(z, item, comic=False):
    import stat
    import zipfile
    import zlib

    # Never extract. Limit inflation before decoding, not just after it.
    mode = item.external_attr >> 16
    if (item.flag_bits & 1 or item.file_size > 32 * MIB
            or item.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
            or (item.create_system == 3 and stat.S_IFMT(mode) and not stat.S_ISREG(mode))):
        return None
    try:
        from PIL import Image, ImageOps
    except ImportError:
        return None
    try:
        with z.open(item) as part:
            data = read_bounded(part, 32 * MIB)
        formats = ["PNG", "JPEG", "WEBP", "GIF", "BMP", "AVIF", "TIFF"] if comic else ["PNG"]
        with Image.open(io.BytesIO(data), formats=enabled_formats(Image, formats)) as pic:
            width, height = pic.size
            if width * height > 32 * MIB:
                return None
            pic.thumbnail((2048, 2048))
            result = ImageOps.exif_transpose(pic).convert("RGBA")
            return f"{width} × {height}", result
    except (OSError, ValueError, SyntaxError, EOFError, RuntimeError, OverflowError,
            IndexError, KeyError, zipfile.BadZipFile, zlib.error, Image.DecompressionBombError):
        # A broken thumbnail or comic page must not hide the rest of the file.
        return None


def drawing():
    import zipfile
    with zipfile.ZipFile(source) as z:
        for name in ART_PREVIEWS[ext]:
            matches = [info for info in z.infolist() if info.filename == name]
            if len(matches) != 1:
                continue
            rendered = packed_image(z, matches[0])
            if rendered:
                size, pic = rendered
                title = "composite" if name == "mergedimage.png" else "thumbnail"
                return emit(f"{ext.upper()} · {title} · {size}", pic.tobytes(), 1, *pic.size)
    emit(ext.upper() + " · no saved preview",
         "No readable embedded PNG preview. Open the original in the default app to view it.")


def comic_pages(z):
    def parts(info):
        # Some archivers store ./ prefixes. Ignore only current-directory
        # components, keeping hidden names and parent references distinct.
        return [p for p in info.filename.replace("\\", "/").split("/") if p != "."]

    def picture(info):
        if len(info.filename) > 512 or not re.search(
                r"\.(?:png|jpe?g|webp|gif|bmp|avif|tiff?)$", info.filename, re.I):
            return False
        return all(part and not part.startswith(".") and part != "__MACOSX"
                   for part in parts(info))

    def order(info):
        # Alternating strings and integers make 2 sort before 10. Python's
        # stable sort also keeps duplicate entries individually reachable.
        name = "/".join(parts(info)).casefold()
        return [int(s) if i % 2 else s for i, s in enumerate(re.split(r"([0-9]+)", name))]

    return sorted(filter(picture, z.infolist()[:10000]), key=order)


def comic(z, entries):
    # Keep the original archive listing after the picture pages, including
    # metadata. Decode only the selected image, even when jumping to the end.
    items = comic_pages(z)
    count = min(10000, len(entries))
    index_pages = max(1, (count + 199) // 200)
    pages = len(items) + index_pages
    if pages > 10000:
        return archive_list(entries)
    check_page(pages)
    if page >= len(items):
        return archive_list(entries, len(items))
    item = items[page]
    label = f"CBZ · {page + 1}/{len(items)}"
    rendered = packed_image(z, item, comic=True)
    if not rendered:
        return emit(label + " · unavailable",
                    f"Cannot preview {item.filename!r}. Try another page or open the original.", pages)
    size, pic = rendered
    # repr escapes newline and control characters in the one-line header.
    name = repr(item.filename.replace("\\", "/").rsplit("/", 1)[-1])
    if len(name.encode()) > 128:
        name = name.encode()[:125].decode("utf-8", "ignore") + "…"
    emit(f"{label} · {size} · {name}", pic.tobytes(), pages, *pic.size)


def archive_list(entries, offset=0):
    count = min(10000, len(entries))
    pages = offset + max(1, (count + 199) // 200)
    check_page(pages)
    start = (page - offset) * 200
    end = min(count, start + 200)
    span = f" · {start + 1}–{end} / {count}" if count > 200 else ""
    lines = [f"{size:>12,}  {name[:512]!r}" for size, name in entries[start:end]]
    if len(entries) > 10000:
        lines.append("… [first 10,000 entries]")
    emit(ext.upper() + span + " · bytes / name", "\n".join(lines) or "(empty)", pages)


def archive():
    import tarfile
    import zipfile
    if ext in ("zip", "jar", "whl", "apk", "cbz", "ipa", "aab", "vsix", "xpi", "nupkg", "war", "ear", "kmz"):
        with zipfile.ZipFile(source) as z:
            entries = [(item.file_size, item.filename) for item in z.infolist()[:10001]]
            if ext == "cbz":
                return comic(z, entries)
    else:
        try:
            with tarfile.open(fileobj=source, mode="r|*") as tar:
                entries = [(item.size, item.name) for item in itertools.islice(tar, 10001)]
        except tarfile.ReadError:
            import bz2
            import gzip
            import lzma
            source.seek(0)
            opener = {"gz": gzip.GzipFile, "bz2": bz2.BZ2File, "xz": lzma.LZMAFile}[ext]
            with (opener(fileobj=source) if ext == "gz" else opener(source)) as f:
                return emit(ext.upper() + " · text", f.read(192 * 1024).decode("utf-8"))
    archive_list(entries)


def office(file_type=ext):
    ext = {"docm": "docx", "dotx": "docx", "dotm": "docx",
           "xlsm": "xlsx", "xltx": "xlsx", "xltm": "xlsx",
           "pptm": "pptx", "ppsx": "pptx", "ppsm": "pptx",
           "potx": "pptx", "potm": "pptx"}.get(file_type, file_type)
    import zipfile
    import xml.etree.ElementTree as ET

    def tag(el):
        return el.tag.rsplit("}", 1)[-1]

    def xml(name):
        with z.open(name) as part:
            raw = read_bounded(part, 8 * MIB)
        # Only UTF-8 XML; no user-defined entities.
        if b"\0" in raw or b"<!ENTITY" in raw:
            raise ValueError("entities")
        return ET.fromstring(raw.decode("utf-8-sig"))

    def text(el):
        return "".join(t.text or "" for t in el.iter() if tag(t) == "t")

    def sheet_cells(row):
        # Excel omits empty cells. Use references when present, otherwise
        # continue after the preceding column. Skip style-only trailing cells.
        col = -1
        for cell in row:
            if tag(cell) != "c":
                continue
            ref = cell.get("r")
            if ref:
                match = re.fullmatch(r"([A-Z]{1,3})[0-9]+", ref)
                if not match:
                    raise ValueError("invalid cell reference")
                col = 0
                for letter in match[1]:
                    col = col * 26 + ord(letter) - 64
                col -= 1
            else:
                col += 1
            if col >= 16384:
                raise ValueError("invalid column")
            # Use the resolved value, including shared string index 0. A
            # formatted but empty XFD cell must not add 1024 column groups.
            value = next((v.text or "" for v in cell if tag(v) == "v"), "")
            if cell.get("t") == "s" and value:
                value = shared[int(value)]
            elif cell.get("t") == "inlineStr":
                value = text(cell)
            if value or any(tag(item) == "f" for item in cell):
                yield col, value

    def sheet_shape(root):
        count = width = 0
        for row in root.iter():
            if tag(row) == "row":
                count += 1
                for col, _ in sheet_cells(row):
                    width = max(width, col + 1)
        return max(0, count - 1), width

    def sheet_rows(root, columns, offset):
        positions = {col: i for i, col in enumerate(columns)}
        rows = (row for row in root.iter() if tag(row) == "row")
        header = next(rows, None)
        if header is None:
            return
        for row in itertools.chain([header], itertools.islice(rows, offset, offset + 200)):
            cells = [""] * len(columns)
            for col, value in sheet_cells(row):
                if col in positions:
                    cells[positions[col]] = value
            yield cells

    # Package filenames can be unrelated to the displayed order after a
    # slide or sheet move. Resolve only internal members of this same ZIP.
    sheet_names = {}

    def ordered_parts(parts):
        from posixpath import dirname, join, normpath
        from urllib.parse import unquote

        def relative(base, part):
            return normpath(join(dirname(base), unquote(part))).lstrip("/")

        if ext == "epub":
            container = "META-INF/container.xml"
            if container not in z.namelist():
                return parts
            book = next(el.get("full-path") for el in xml(container).iter() if tag(el) == "rootfile")
            package = xml(book)
            links = {el.get("id"): relative(book, el.get("href", ""))
                     for el in package.iter() if tag(el) == "item"}
            refs = [el.get("idref") for el in package.iter() if tag(el) == "itemref"]
        else:
            base, name, item = (("xl", "workbook.xml", "sheet") if ext == "xlsx"
                                else ("ppt", "presentation.xml", "sldId"))
            book = join(base, name)
            rels = join(base, "_rels", name + ".rels")
            if book not in z.namelist() or rels not in z.namelist():
                return parts
            links = {el.get("Id"): relative(book, el.get("Target", ""))
                     for el in xml(rels) if el.get("TargetMode") != "External"}
            refs = []
            for el in xml(book).iter():
                if tag(el) != item:
                    continue
                for key, val in el.items():
                    if key.endswith("}id"):
                        refs.append(val)
                        if ext == "xlsx" and val in links:
                            sheet_names[links[val]] = el.get("name", "")
        members = set(parts)
        return [links[key] for key in refs if links.get(key) in members] or parts

    def ods_runs(root, columns=()):
        def attr(el, name, default=""):
            return next((v for k, v in el.items() if k.rsplit("}", 1)[-1] == name), default)

        # Office suites often encode the unused tail as a million empty
        # rows. Preserve internal gaps without expanding any such runs.
        blank = 0
        for row in root.iter():
            if tag(row) != "table-row":
                continue
            repeat = int(attr(row, "number-rows-repeated", "1"))
            if not 1 <= repeat <= 1048576:
                raise ValueError("invalid row count")
            cells = [""] * len(columns)
            start = width = 0
            for c in row:
                n = int(attr(c, "number-columns-repeated", "1"))
                if n < 1:
                    raise ValueError("invalid column count")
                value = " ".join(c.itertext())
                if not value.strip():
                    value = (attr(c, "value") or attr(c, "date-value") or attr(c, "boolean-value")
                             or attr(c, "time-value") or attr(c, "string-value"))
                # Calculate the extent before projecting. A row with data only
                # beyond column 16 is not blank. Never expand repeated cells.
                if value:
                    width = start + n
                    for i, col in enumerate(columns):
                        if start <= col < width:
                            cells[i] = value
                start += n
            if not width:
                blank += repeat
                continue
            if blank:
                yield blank, 0, [""]
                blank = 0
            yield repeat, width, cells

    def ods_shape(sheet):
        count = width = 0
        for repeat, end, _ in ods_runs(sheet):
            count += repeat
            width = max(width, end)
        return max(0, count - 1), width

    def spreadsheet(parts):
        if len(parts) > 10000:
            raise ValueError("too many sheets")
        if ext == "xlsx":
            # Determine sheet lengths without retaining every parsed tree.
            # Bound aggregate inflation and reject duplicate relationships.
            if len(set(parts)) != len(parts) or sum(z.getinfo(p).file_size for p in parts) > 32 * MIB:
                raise ValueError("invalid or oversized workbook")
            shapes = [sheet_shape(xml(p)) for p in parts]
        else:
            shapes = [ods_shape(sheet) for sheet in parts]
        index, offset, columns, pages, span = table_page(shapes)
        part = parts[index]
        if ext == "xlsx":
            name = sheet_names.get(part)
            data = sheet_rows(xml(part), columns, offset)
            heading = next(data, [])
        else:
            name = next((v for k, v in part.items() if k.rsplit("}", 1)[-1] == "name"), "")
            heading, data = [], []
            pos = 0
            for n, _, cells in ods_runs(part, columns):
                if pos == 0:
                    heading = cells
                lo, hi = max(pos, offset + 1), min(pos + n, offset + 201)
                if lo < hi:
                    data.extend([cells] * (hi - lo))
                pos += n
                if pos >= offset + 201:
                    break
        body = table(itertools.chain([heading], data), limit=201)
        if name:
            body = f"{name[:128]!r}\n\n{body}"
        emit(f"{file_type.upper()} · sheet {index + 1}/{len(parts)}" + span,
             body, pages)

    with zipfile.ZipFile(source) as z:
        if ext in ("pptx", "xlsx"):
            stem = "ppt/slides/slide" if ext == "pptx" else "xl/worksheets/sheet"
            parts = sorted((s for s in z.namelist() if re.fullmatch(stem + r"\d+\.xml", s)),
                           key=lambda s: int(s[len(stem):-4]))
            parts = ordered_parts(parts)
            if ext == "xlsx":
                shared = []
                if "xl/sharedStrings.xml" in z.namelist():
                    shared = [text(si) for si in xml("xl/sharedStrings.xml") if tag(si) == "si"]
                return spreadsheet(parts)
            check_page(len(parts))
            root = xml(parts[page])
            return emit(file_type.upper() + " · slide text", "\n".join(text(p) for p in root.iter() if tag(p) == "p"), len(parts))
        if ext == "docx":
            root = xml("word/document.xml")
            return emit(file_type.upper() + " · text", "\n".join(text(p) for p in root.iter() if tag(p) == "p"))
        if ext == "epub":
            parts = [s for s in z.namelist() if s.lower().endswith((".xhtml", ".html", ".htm"))]
            parts = ordered_parts(parts)
            check_page(len(parts))
            root = xml(parts[page])
        else:
            root = xml("content.xml")
            parts = [root]
            if ext in ("ods", "odp"):
                parts = [el for el in root.iter() if tag(el) == ("table" if ext == "ods" else "page")]
                if ext == "ods":
                    return spreadsheet(parts)
                check_page(len(parts))
                root = parts[page]
        tags = {"p", "h", "h1", "h2", "h3", "h4", "h5", "h6", "pre", "blockquote"}
        lines = ["".join(p.itertext()) for p in root.iter() if tag(p) in tags]
        emit(ext.upper() + " · text", "\n".join(lines), len(parts))


def geography():
    import json
    import math
    raw = read_bounded(source, 4 * MIB)
    if raw.startswith((b"\xff\xfe", b"\xfe\xff")):
        text = raw.decode("utf-16")
    else:
        try:
            text = raw.decode("utf-8-sig")
        except UnicodeDecodeError:
            text = raw.decode("gb18030")

    paths = []
    points = []

    def add(coords, *, closed=False):
        row = []
        for pair in coords:
            x, y = pair[:2]
            if not (-180 <= x <= 180 and -90 <= y <= 90):
                raise ValueError("invalid geographic coordinate")
            if len(points) >= 50000:
                raise ValueError("too many coordinates")
            points.append((x, y))
            row.append((x, y))
        if row:
            if closed and row[-1] != row[0]:
                row.append(row[0])
            paths.append((row, closed))

    def geometry(item):
        if item is None:
            return
        t = item["type"]
        if t == "Feature":
            geometry(item["geometry"])
        elif t in ("GeometryCollection", "FeatureCollection"):
            for child in item["geometries" if t == "GeometryCollection" else "features"]:
                geometry(child)
        elif t == "Point":
            add([item["coordinates"]])
        elif t == "MultiPoint":
            for point in item["coordinates"]:
                add([point])
        elif t == "LineString":
            add(item["coordinates"])
        elif t in ("Polygon", "MultiLineString"):
            for row in item["coordinates"]:
                add(row, closed=t == "Polygon")
        elif t == "MultiPolygon":
            for polygon in item["coordinates"]:
                for row in polygon:
                    add(row, closed=True)
        else:
            raise ValueError("unknown geometry")

    if ext == "geojson":
        value = json.loads(text)
        text = json.dumps(value, ensure_ascii=False, indent=2)
        try:
            geometry(value)
        except (TypeError, KeyError, IndexError, ValueError, RecursionError):
            # Preserve the text view for unsupported CRS or oversized shapes.
            points.clear()
    else:
        import xml.etree.ElementTree as ET
        # Only inline coordinates. No external DTDs, network links or tiles.
        if "\0" in text or "<!DOCTYPE" in text:
            raise ValueError("unsupported XML")
        root = ET.fromstring(text)
        def tag(node):
            return node.tag.rsplit("}", 1)[-1]

        if tag(root) != ext:
            raise ValueError("wrong root")
        for elem in root.iter():
            if ext == "gpx":
                if tag(elem) == "wpt":
                    add([(float(elem.get("lon")), float(elem.get("lat")))])
                elif tag(elem) in ("trkseg", "rte"):
                    add((float(pt.get("lon")), float(pt.get("lat"))) for pt in elem
                        if tag(pt) in ("trkpt", "rtept"))
            elif tag(elem) in ("Point", "LineString", "LinearRing"):
                for child in elem:
                    if tag(child) == "coordinates" and child.text:
                        add((tuple(map(float, pair.split(",")[:2])) for pair in child.text.split()),
                            closed=tag(elem) == "LinearRing")

    if not points or page:
        return emit(ext.upper() + " · source", text, 2 if points else 1)

    from PIL import Image, ImageDraw, ImageFont
    # Cut through the widest empty arc so a track crossing ±180° stays short.
    xs, ys = zip(*points)
    ordered = sorted(set(xs))
    gaps = [(b - a, b) for a, b in zip(ordered, ordered[1:])]
    start = max(gaps + [(360 + ordered[0] - ordered[-1], ordered[0])])[1]
    longitudes = [x + 360 if x < start else x for x in xs]
    lon = (min(longitudes) + max(longitudes)) / 2
    lat = (min(ys) + max(ys)) / 2
    factor = max(0.001, math.cos(math.radians(lat)))
    span = max((max(longitudes) - min(longitudes)) * factor, max(ys) - min(ys), 1e-8)

    def project(p):
        x, y = p
        dx = (x + 360 if x < start else x) - lon
        return (round(512 + dx * factor * 800 / span), round(470 - (y - lat) * 800 / span))

    pic = Image.new("RGBA", (1024, 1024), "#0e1c2d")
    draw = ImageDraw.Draw(pic)
    for n in range(0, 1024, 80):
        draw.line((n + 32, 0, n + 32, 910), "#20364c", 2)
        draw.line((0, n + 70, 1024, n + 70), "#20364c", 2)
    for row, closed in paths:
        if len(row) > 1:
            xy = [project(p) for p in row]
            draw.line(xy, "#0a1728", 16)
            draw.line(xy, "#9bafff" if closed else "#42ddd2", 9)
    for row, closed in paths:
        if not closed:
            for p, color in ((row[0], "#edfbff"), (row[-1], "#ffaf56")):
                x, y = project(p)
                draw.ellipse((x - 15, y - 15, x + 15, y + 15), color, "#0a1728", 4)
    draw.polygon([(948, 74), (926, 141), (948, 127), (970, 141)], "#d0e4f8")
    draw.rectangle((0, 910, 1024, 1024), "#152a40")
    try:
        font = ImageFont.truetype("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 36)
    except OSError:
        font = ImageFont.load_default()
    draw.text((948, 42), "N", font=font, fill="#d0e4f8", anchor="mm")
    center = f"{lat:.5f}, {(lon + 180) % 360 - 180:.5f}"
    draw.text((512, 967), center, font=font, fill="#e0f1fc", anchor="mm")
    pic = pic.resize((768, 768), Image.Resampling.LANCZOS)
    unit = "point" if len(points) == 1 else "points"
    emit(f"{ext.upper()} · {len(points)} {unit} · 2 = source", pic.tobytes(), 2, *pic.size)


def array_preview():
    import ast
    import math
    import struct
    import zipfile

    limit = 32 * MIB
    raw = read_bounded(source, limit)
    pages = 1
    lines = []
    if ext == "npz":
        with zipfile.ZipFile(io.BytesIO(raw)) as z:
            entries = z.infolist()
            if len(entries) > 10000 or sum(item.file_size for item in entries) > limit:
                raise ValueError("array archive too large")
            arrays = [item for item in entries if item.filename.endswith(".npy")]
            pages = len(arrays)
            if not pages:
                raise ValueError("empty array archive")
            # Validate the first array before reporting that a stale page vanished.
            item = arrays[page if 0 <= page < pages else 0]
            if item.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
                raise ValueError("unsupported array compression")
            with z.open(item) as stream:
                raw = read_bounded(stream, limit)
            lines.append(f"array: {item.filename[:-4][:160]!r}")

    if raw[:6] != b"\x93NUMPY" or raw[6:8] not in (b"\x01\0", b"\x02\0", b"\x03\0"):
        raise ValueError("invalid NumPy signature")
    start = 10 if raw[6] == 1 else 12
    size = int.from_bytes(raw[8:start], "little")
    offset = start + size
    if not 1 <= size <= 10240 or offset > len(raw) or raw[offset - 1] != 10:
        raise ValueError("invalid array header")
    # Parse only the literal metadata. Object payloads can contain executable
    # pickle instructions and are never interpreted, even inside an NPZ.
    header = ast.literal_eval(raw[start:offset].decode("utf-8" if raw[6] == 3 else "latin1"))
    if not isinstance(header, dict) or set(header) != {"shape", "descr", "fortran_order"}:
        raise ValueError("invalid array metadata")
    shape, dtype, column_major = header["shape"], header["descr"], header["fortran_order"]
    if (not isinstance(shape, tuple) or len(shape) > 64 or type(column_major) is not bool
            or any(type(n) is not int or not 0 <= n < 2 ** 63 for n in shape)):
        raise ValueError("invalid array dimensions")
    count = math.prod(shape)
    label = "NumPy · " + ext.upper()
    lines += [f"shape: {shape}", f"order: {'Fortran' if column_major else 'C'}"]
    if isinstance(dtype, list) or (isinstance(dtype, str) and re.fullmatch(r"[<>=|]?[OUSVMm].*", dtype)):
        lines += [f"dtype: {repr(dtype)[:128]}", "Metadata only · no values decoded"]
        return emit(label, "\n".join(lines), pages)

    formats = {"b1": "?", "i1": "b", "i2": "h", "i4": "i", "i8": "q",
               "u1": "B", "u2": "H", "u4": "I", "u8": "Q",
               "f2": "e", "f4": "f", "f8": "d", "c8": "ff", "c16": "dd"}
    if not isinstance(dtype, str) or not dtype or dtype[0] not in "<>=|" or dtype[1:] not in formats:
        raise ValueError("unsupported array dtype")
    unpack = struct.Struct(("=" if dtype[0] == "|" else dtype[0]) + formats[dtype[1:]])
    if len(raw) - offset != count * unpack.size:
        raise ValueError("array size mismatch")
    name = {"b": "bool", "i": "int", "u": "uint", "f": "float", "c": "complex"}[dtype[1]]
    bits = "" if name == "bool" else str(8 * unpack.size)
    lines.append(f"dtype: {name}{bits} ({dtype})")

    def value(i):
        fields = unpack.unpack_from(raw, offset + i * unpack.size)
        if len(fields) == 2:
            return f"{complex(*fields):.8g}"
        return f"{fields[0]:.8g}" if name == "float" else str(fields[0])

    if count and len(shape) == 2:
        rows, cols = shape
        lines.append(f"Top left: {min(rows, 8)} × {min(cols, 8)}")
        for r in range(min(rows, 8)):
            lines.append("  ".join(value(c * rows + r if column_major else r * cols + c)
                                   for c in range(min(cols, 8))))
    else:
        lines.append(f"First {min(count, 64)} of {count} values in storage order")
        for start in range(0, min(count, 64), 8):
            lines.append("  ".join(value(i) for i in range(start, min(count, start + 8))))
    emit(label, "\n".join(lines), pages)


def organizer():
    import quopri

    cards = ext in ("vcf", "vcard")
    kinds = {"VCARD": "Contact"} if cards else {
        "VEVENT": "Event", "VTODO": "Task", "VJOURNAL": "Journal", "VFREEBUSY": "Availability"}
    labels = {
        "FN": "Name", "N": "Name", "NICKNAME": "Nickname", "ORG": "Organization",
        "TITLE": "Title", "ROLE": "Role", "TEL": "Phone", "EMAIL": "Email",
        "ADR": "Address", "BDAY": "Birthday", "TZ": "Time zone", "NOTE": "Notes",
    } if cards else {
        "SUMMARY": "Summary", "DTSTART": "Start", "DTEND": "End", "DUE": "Due",
        "DURATION": "Duration", "LOCATION": "Location", "STATUS": "Status",
        "ORGANIZER": "Organizer", "ATTENDEE": "Attendee", "RRULE": "Repeat",
        "FREEBUSY": "Busy", "DESCRIPTION": "Description",
    }

    # Unfold before decoding. Some writers split UTF-8 code points across lines.
    raw = read_bounded(source, 4 * MIB).removeprefix(b"\xef\xbb\xbf")
    raw = re.sub(rb"\r?\n[ \t]", b"", raw)
    lines = io.BytesIO(raw)

    def properties():
        for line in lines:
            # A quoted parameter such as CN="Team: East" may contain a colon.
            head = re.match(rb'((?:[^":]|"[^"]*")*):', line[:4096])
            if not head:
                continue
            parts = re.findall(rb'(?:[^;"]|"[^"]*")+', head[1])
            if not parts:
                continue
            key = parts[0].rsplit(b".", 1)[-1].upper().decode("ascii", "replace")
            params = {}
            for param in parts[1:]:
                name, _, value = param.partition(b"=")
                params[name.upper()] = value.strip(b'"')
            value = line[head.end():].rstrip(b"\r\n")
            encoding = params.get(b"ENCODING", b"").upper()
            if encoding == b"QUOTED-PRINTABLE":
                # Legacy vCard 2.1 also permits soft breaks without a leading space.
                segments = [value]
                while segments[-1].endswith(b"="):
                    segments.append(next(lines, b"").rstrip(b"\r\n"))
                if key not in labels:
                    continue
                value = quopri.decodestring(b"\n".join(segments))
            if key in ("BEGIN", "END"):
                yield key, {}, value.upper().decode("ascii")
            elif key in labels and encoding not in (b"B", b"BASE64"):
                charset = params.get(b"CHARSET", b"").upper()
                codec = "gb18030" if charset in (b"GBK", b"GB2312", b"GB18030") else "utf-8"
                yield key, params, value.decode(codec, "replace")

    def display(key, params, value):
        if key in ("DTSTART", "DTEND", "DUE", "BDAY"):
            date = re.fullmatch(r"(\d{4})(\d\d)(\d\d)(?:T(\d\d)(\d\d)(\d\d)(Z)?)?", value)
            if date:
                value = f"{date[1]}-{date[2]}-{date[3]}"
                if date[4]:
                    value += f" {date[4]}:{date[5]}:{date[6]}"
                    zone = "UTC" if date[7] else params.get(b"TZID", b"").decode("utf-8", "replace")
                    if zone:
                        value += f" ({zone})"
                elif key == "DTEND":
                    value += " (exclusive)"
        if key in ("ORGANIZER", "ATTENDEE", "EMAIL", "TEL"):
            value = re.sub(r"^(?:mailto|tel):", "", value, flags=re.I)
            if params.get(b"CN"):
                value = params[b"CN"].decode("utf-8", "replace") + " <" + value + ">"
        if key in ("ORG", "ADR", "N"):
            value = " · ".join(filter(None, re.split(r"(?<!\\);", value)))
        return re.sub(r"\\([nN,;\\])", lambda m: "\n" if m[1] in "nN" else m[1], value)

    # Only collect allowlisted fields from the requested component. Never
    # include nested alarms, photos, attachments, external links or scripts.
    stack, fields = [], {}
    parent = [] if cards else ["VCALENDAR"]
    count = 0
    for key, params, value in properties():
        if key == "BEGIN":
            if stack == parent and value in kinds:
                if count == page:
                    title = kinds[value]
                count += 1
            if len(stack) >= 16:
                raise ValueError("nesting too deep")
            stack.append(value)
        elif key == "END":
            if not stack or stack.pop() != value:
                raise ValueError("mismatched component")
        elif count == page + 1 and stack and stack[:-1] == parent and stack[-1] in kinds:
            fields.setdefault(key, []).append(display(key, params, value))
    if stack or not count:
        raise ValueError("missing or incomplete component")
    check_page(count)
    body = [f"{label}: {text}" for key, label in labels.items()
            if key != "N" or not fields.get("FN")
            for text in fields.get(key, ()) if text]
    family = "vCard" if cards else "iCalendar"
    emit(f"{family} · {title}", "\n".join(body) or title, count)


def model():
    """Offline mesh inspection. Read geometry only, never materials or textures."""
    import math
    import struct
    from array import array
    from PIL import Image, ImageDraw, ImageOps

    data = read_bounded(source, 16 * MIB)
    vertices, faces = [], []
    edges = 0

    def require(ok):
        if not ok:
            raise ValueError("invalid or oversized mesh")

    def numbers(fields):
        values = tuple(map(float, fields))
        require(all(math.isfinite(x) and abs(x) <= 1e100 for x in values))
        return values

    def vertex(point):
        require(len(vertices) < 60000)
        vertices.append(point)

    def face(indices):
        nonlocal edges
        edges += len(indices)
        require(len(faces) < 20000 and edges <= 80000 and 3 <= len(indices) <= 128)
        require(all(0 <= i < len(vertices) for i in indices))
        faces.append(indices)

    def lines():
        stream = io.TextIOWrapper(io.BytesIO(data), encoding="utf-8-sig")
        for line in stream:
            require(len(line) <= 16384 and "\0" not in line)
            if ext == "obj":
                line = line.partition("#")[0]
            fields = line.split()
            if fields:
                yield fields

    rows = lines()
    if ext == "obj":
        # OBJ indices are one-based. Negative indices refer to vertices
        # already declared at this point, not to the end of the file.
        counts = {"vt": 0, "vn": 0}

        def index(token):
            parts = token.split("/")
            require(1 <= len(parts) <= 3 and parts[0] and parts[-1])
            for n, part in enumerate(parts):
                if part:
                    require(re.fullmatch(r"[+-]?[0-9]{1,9}", part))
                    size = (len(vertices), counts["vt"], counts["vn"])[n]
                    i = int(part)
                    require(i and -size <= i <= size)
                    if n == 0:
                        position = i - 1 if i > 0 else size + i
            return position

        for command, *args in rows:
            if command == "v":
                require(len(args) in (3, 4, 6, 7))
                vertex(numbers(args)[:3])
            elif command in counts:
                require(len(args) == 3 if command == "vn" else 1 <= len(args) <= 3)
                numbers(args)
                counts[command] += 1
                require(counts[command] <= 60000)
            elif command == "f":
                require(len(args) <= 128)
                face([index(token) for token in args])
            else:
                require(command in ("o", "g", "s", "mtllib", "usemtl"))
    elif ext == "stl":
        # Binary headers can start with "solid". Match their exact length.
        count = struct.unpack_from("<I", data, 80)[0] if len(data) >= 84 else 0
        if len(data) == 84 + 50 * count:
            require(1 <= count <= 20000)
            for item in struct.iter_unpack("<12f2x", memoryview(data)[84:]):
                numbers(item)
                for n in (3, 6, 9):
                    vertex(item[n:n + 3])
                face(range(len(vertices) - 3, len(vertices)))
        else:
            require(next(rows)[0] == "solid")
            for row in rows:
                if row[0] == "endsolid":
                    break
                require(len(row) == 5 and row[:2] == ["facet", "normal"])
                numbers(row[2:])
                require(next(rows) == ["outer", "loop"])
                for _ in range(3):
                    v = next(rows)
                    require(len(v) == 4 and v[0] == "vertex")
                    vertex(numbers(v[1:]))
                require(next(rows) == ["endloop"] and next(rows) == ["endfacet"])
                face(range(len(vertices) - 3, len(vertices)))
            else:
                raise ValueError("incomplete STL")
            require(next(rows, None) is None)
    elif ext == "ply":
        # ASCII PLY with scalar vertex attributes and polygon vertex indices.
        header = (r for r in rows if r[0] not in ("comment", "obj_info"))
        require(next(header) == ["ply"] and next(header) == ["format", "ascii", "1.0"])
        integers = "char uchar short ushort int uint int8 uint8 int16 uint16 int32 uint32".split()
        scalars = integers + ["float", "double", "float32", "float64"]
        row = next(header)
        require(len(row) == 3 and row[:2] == ["element", "vertex"])
        nv = int(row[2])
        props = []
        for row in header:
            if row[0] != "property":
                break
            require(len(props) < 32 and len(row) == 3 and row[1] in scalars and row[2] not in props)
            props.append(row[2])
        xyz = [props.index(k) for k in "xyz"]
        require(len(row) == 3 and row[:2] == ["element", "face"])
        nf = int(row[2])
        require(3 <= nv <= 60000 and 1 <= nf <= 20000)
        row = next(header)
        require(len(row) == 5 and row[:2] == ["property", "list"]
                and row[2] in integers and row[3] in integers
                and row[4] in ("vertex_index", "vertex_indices"))
        require(next(header) == ["end_header"])
        for _ in range(nv):
            v = next(rows)
            require(len(v) == len(props))
            values = numbers(v)
            vertex(tuple(values[i] for i in xyz))
        for _ in range(nf):
            row = next(rows)
            require(int(row[0]) == len(row) - 1 <= 128)
            face(list(map(int, row[1:])))
        require(next(rows, None) is None)
    else:
        raise ValueError("unsupported mesh")

    require(faces)
    # Center and normalize before projection. Unused vertices must not
    # make the entire model disappear from the viewport.
    used = set(itertools.chain.from_iterable(faces))
    bounds = [(min(vertices[i][k] for i in used), max(vertices[i][k] for i in used))
              for k in range(3)]
    extent = max(hi - lo for lo, hi in bounds)
    require(extent > 0)
    center = [(lo + hi) / 2 for lo, hi in bounds]
    views = (
        ("Iso", lambda x, y, z: ((x + y) / math.sqrt(2), (x - y - 2*z) / math.sqrt(6),
                                  (x - y + z) / math.sqrt(3))),
        ("Front", lambda x, y, z: (x, -z, -y)),
        ("Right", lambda x, y, z: (y, -z, x)),
        ("Top", lambda x, y, z: (x, -y, z)),
    )
    title, project = views[page if 0 <= page < len(views) else 0]
    pts = {i: project(*((v - c) / extent for v, c in zip(vertices[i], center))) for i in used}
    surfaces = []
    for indices in faces:
        # Newell's normal works for polygons as well as triangles. Light
        # both windings since many exported meshes are not consistently wound.
        nx = ny = nz = 0
        a, b, c = pts[indices[-1]]
        for i in indices:
            x, y, z = pts[i]
            nx += (b - y) * (c + z)
            ny += (c - z) * (a + x)
            nz += (a - x) * (b + y)
            a, b, c = x, y, z
        length = math.hypot(nx, ny, nz)
        if not length:
            continue
        length = math.copysign(length, nz)
        nx, ny, nz = nx / length, ny / length, nz / length
        light = max(0, .10 - .44 * nx - .65 * ny + .44 * nz)
        shine = max(0, -.29 * nx - .42 * ny + .86 * nz) ** 22
        rgb = (29 + 64 * light + 110 * shine, 78 + 134 * light + 45 * shine,
               136 + 102 * light + 27 * shine)
        color = bytes(min(255, round(c)) for c in rgb) + b"\xff"
        surfaces.append((indices, int.from_bytes(color, sys.byteorder), nz))
    require(surfaces)
    check_page(len(views))

    # Scan-convert polygons with per-pixel orthographic depth testing.
    # Twice the output resolution gives smooth edges after downsampling.
    w, h = 1920, 1680
    xs, ys, _ = zip(*pts.values())
    span = max((max(xs) - min(xs)) / (w * .83), (max(ys) - min(ys)) / (h * .81))
    require(span > 0)
    cx, cy = (min(xs) + max(xs)) / 2, (min(ys) + max(ys)) / 2
    screen = {i: ((x - cx) / span + w/2, (y - cy) / span + h/2, z)
              for i, (x, y, z) in pts.items()}
    bg = Image.radial_gradient("L").resize((w, h))
    canvas = ImageOps.colorize(bg, "#203952", "#0c1626").convert("RGBA")
    pixels = memoryview(bytearray(canvas.tobytes())).cast("I")
    depth = array("f", [-2]) * (w * h)
    steps = samples = 0
    for indices, color, normal_z in surfaces:
        if normal_z < 1e-10:
            continue
        points = [screen[i] for i in indices]
        first = math.ceil(min(p[1] for p in points))
        last = math.ceil(max(p[1] for p in points))
        if first == last:
            continue
        buckets = [[] for _ in range(last - first)]
        prev = points[-1]
        for point in points:
            (x, y, z), (u, v, d) = (prev, point) if prev[1] <= point[1] else (point, prev)
            prev = point
            low, high = math.ceil(y), math.ceil(v)
            if low == high:
                continue
            steps += high - low
            require(steps <= 2000000)
            for line in range(low, high):
                t = (line - y) / (v - y)
                buckets[line - first].append((x + t * (u - x), z + t * (d - z)))
        for line, hits in enumerate(buckets, first):
            hits.sort()
            for (x, z), (u, d) in zip(hits[::2], hits[1::2]):
                start, end = math.ceil(x), math.ceil(u)
                if start == end:
                    continue
                samples += end - start
                require(samples <= 20000000)
                dz = (d - z) / (u - x)
                z += (start - x) * dz
                for j in range(line*w + start, line*w + end):
                    if z > depth[j]:
                        pixels[j] = color
                        depth[j] = z
                    z += dz
    canvas = Image.frombytes("RGBA", (w, h), pixels.tobytes())
    draw = ImageDraw.Draw(canvas)
    if not samples:
        # A planar mesh viewed exactly edge-on still has a silhouette.
        for indices, _, _ in surfaces:
            poly = [screen[i][:2] for i in indices]
            draw.line(poly + poly[:1], "#79caee", width=5)
    # Axis key drawn with simple strokes, independent of installed fonts.
    ox, oy = 146, h - 146
    glyphs = [[(-8,-10),(8,10),(0,0),(-8,10),(8,-10)],
              [(-8,-10),(0,0),(8,-10),(0,0),(0,10)],
              [(-8,-10),(8,-10),(-8,10),(8,10)]]
    for i, color in enumerate(("#ff8686", "#71e6ae", "#89bbff")):
        x, y, _ = project(*(int(i == j) for j in range(3)))
        if math.hypot(x, y) > .1:
            draw.line([(ox, oy), (ox + 91*x, oy + 91*y)], color, width=5)
            draw.line([(ox + 119*x + a, oy + 119*y + b) for a, b in glyphs[i]], color, width=4)
    draw.ellipse((ox-6, oy-6, ox+6, oy+6), "#edf5ff")
    canvas = canvas.resize((w // 2, h // 2), getattr(Image, "Resampling", Image).LANCZOS)
    noun = "face" if len(faces) == 1 else "faces"
    emit(f"{ext.upper()} · {title} · {len(faces):,} {noun}", canvas.tobytes(), len(views), *canvas.size)


{"image": image, "pdf": pdf, "video": media, "audio": media, "font": font,
 "records": data_file, "database": database, "message": message, "data": data_file,
 "archive": archive, "drawing": drawing, "office": office, "map": geography, "model": model,
 "array": array_preview, "organizer": organizer}[kind]()
