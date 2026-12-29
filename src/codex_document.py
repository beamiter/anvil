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


def image():
    # Never let Pillow auto-select document / external-command plugins.
    if ext not in ("svg", "svgz"):
        try:
            from PIL import Image, ImageOps
            codecs = "PNG JPEG GIF WEBP BMP ICO ICNS TIFF AVIF JPEG2000 PPM TGA PSD XBM XPM PCX DDS"
            with Image.open(source, formats=codecs.split()) as pic:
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
        s = s.replace("\n", " ↵ ").replace("\r", " ").replace("\t", " ")
        return s if len(s) <= 48 else s[:47] + "…"

    data = [[cell(v) for v in row[:16]] for row in itertools.islice(rows, limit + 1)]
    clipped = len(data) > limit
    data = data[:limit]
    widths = [max(map(width, col)) for col in itertools.zip_longest(*data, fillvalue="")]
    lines = [" │ ".join(s + " " * (w - width(s)) for s, w in zip(row, widths)).rstrip() for row in data]
    if len(lines) > 1:
        lines.insert(1, "─┼─".join("─" * w for w in widths))
    if clipped:
        lines.append(f"… [first {limit} rows]")
    return "\n".join(lines)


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
    if ext in ("csv", "tsv"):
        delimiter = "\t"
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
        reader = csv.reader(io.StringIO(raw, newline=""), delimiter=delimiter, strict=True)
        # Work in CSV records, including quoted newlines, not physical lines.
        header = next(reader, [])
        rows, pages, span = window(reader, 200)
        return emit(ext.upper() + span + " · up to 16 columns",
                    table([header, *rows], limit=201), pages)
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
        tables = sorted(name for schema, name, kind, *_ in db.execute("PRAGMA main.table_list")
                        if schema == "main" and kind == "table" and not name.lower().startswith("sqlite_"))
        if not tables:
            return emit("SQLite", "(no ordinary tables)")
        check_page(len(tables))
        name = quote(tables[page])
        # Exclude generated and hidden columns. Do not run views or functions.
        columns = [row[1] for row in db.execute(f"PRAGMA main.table_xinfo({name})") if row[6] == 0][:16]
        if not columns:
            raise ValueError("no ordinary columns")
        db.set_authorizer(lambda op, *_: sqlite3.SQLITE_OK if op in (sqlite3.SQLITE_SELECT, sqlite3.SQLITE_READ)
                          else sqlite3.SQLITE_DENY)
        fields = ", ".join(map(quote, columns))
        rows = db.execute(f"SELECT {fields} FROM main.{name} LIMIT 200")
        body = table(itertools.chain([columns], ([display(v) for v in row] for row in rows)))
        emit("SQLite · table", f"{tables[page]!r}\n\n{body}", len(tables))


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


def archive():
    import tarfile
    import zipfile
    if ext in ("zip", "jar", "whl", "apk", "cbz", "ipa", "aab", "vsix", "xpi", "nupkg", "war", "ear", "kmz"):
        with zipfile.ZipFile(source) as z:
            entries = [(item.file_size, item.filename) for item in z.infolist()[:10001]]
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
    items, pages, span = window(entries[:10000], 200)
    lines = [f"{size:>12,}  {name[:512]!r}" for size, name in items]
    if len(entries) > 10000:
        lines.append("… [first 10,000 entries]")
    emit(ext.upper() + span + " · bytes / name", "\n".join(lines) or "(empty)", pages)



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

    def sheet_rows(root):
        shared = []
        if "xl/sharedStrings.xml" in z.namelist():
            shared = [text(si) for si in xml("xl/sharedStrings.xml") if tag(si) == "si"]
        for row in root.iter():
            if tag(row) != "row":
                continue
            cells = []
            for cell in row:
                if tag(cell) != "c":
                    continue
                col = 0
                for letter in cell.get("r", "")[:4]:
                    if not "A" <= letter <= "Z":
                        break
                    col = col * 26 + ord(letter) - 64
                if col > 16 or len(cells) >= 16:
                    break
                cells.extend([""] * max(0, col - len(cells) - 1))
                val = next((v.text or "" for v in cell if tag(v) == "v"), "")
                if cell.get("t") == "s":
                    val = shared[int(val)]
                elif cell.get("t") == "inlineStr":
                    val = text(cell)
                cells.append(val)
            yield cells

    # Package filenames can be unrelated to the displayed order after a
    # slide or sheet move. Resolve only internal members of this same ZIP.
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
            refs = [val for el in xml(book).iter() if tag(el) == item
                    for key, val in el.items() if key.endswith("}id")]
        members = set(parts)
        return [links[key] for key in refs if links.get(key) in members] or parts

    def ods_rows(root):
        def count(el, name, cap):
            return min(cap, int(next((v for k, v in el.items() if k.endswith("}" + name)), 1)))
        for row in root.iter():
            if tag(row) != "table-row":
                continue
            cells = []
            for c in row:
                cells.extend([" ".join(c.itertext())] * count(c, "number-columns-repeated", 16))
                if len(cells) >= 16:
                    break
            yield from itertools.repeat(cells, count(row, "number-rows-repeated", 201))

    with zipfile.ZipFile(source) as z:
        if ext in ("pptx", "xlsx"):
            stem = "ppt/slides/slide" if ext == "pptx" else "xl/worksheets/sheet"
            parts = sorted((s for s in z.namelist() if re.fullmatch(stem + r"\d+\.xml", s)),
                           key=lambda s: int(s[len(stem):-4]))
            parts = ordered_parts(parts)
            check_page(len(parts))
            root = xml(parts[page])
            if ext == "xlsx":
                return emit(file_type.upper() + " · sheet · up to 16 columns", table(sheet_rows(root)), len(parts))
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
                check_page(len(parts))
                root = parts[page]
            if ext == "ods":
                return emit("ODS · sheet · up to 16 columns", table(ods_rows(root)), len(parts))
        tags = {"p", "h", "h1", "h2", "h3", "h4", "h5", "h6", "pre", "blockquote"}
        lines = ["".join(p.itertext()) for p in root.iter() if tag(p) in tags]
        emit(ext.upper() + " · text", "\n".join(lines), len(parts))


{"image": image, "pdf": pdf, "video": media, "audio": media, "font": font,
 "records": data_file, "database": database, "message": message, "data": data_file, "archive": archive, "office": office}[kind]()
