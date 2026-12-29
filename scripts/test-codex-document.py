"""Exercise the embedded preview protocol with real file descriptors, off-screen."""
import gzip
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "src" / "codex_document.py"
if not SOURCE.is_file():
    SOURCE = ROOT / "src-tauri" / "src" / "codex_document.py"


def archive(**parts):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for name, content in parts.items():
            z.writestr(name, content)
    return buf.getvalue()


def decode(kind, ext, data, page=0, *, dimensions=None):
    with tempfile.TemporaryFile() as f:
        f.write(data)
        f.seek(0)
        raw = subprocess.run(
            ["/usr/bin/python3", "-I", "-B", "-c", SOURCE.read_text(), kind, ext, str(page)],
            env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}, stdin=f, cwd="/",
            check=True, capture_output=True, timeout=15,
        ).stdout
    header, content = raw.split(b"\n", 1)
    n, w, h, label = header.decode().split(" ", 3)
    if dimensions is not None and (int(w), int(h)) != dimensions:
        raise ValueError(f"expected {dimensions}, got {w} × {h}")
    if not int(w):
        content = content.decode()
    elif len(content) != int(w) * int(h) * 4:
        raise ValueError("partial image")
    return int(n), label, content


class Documents(unittest.TestCase):
    def test_offline_maps_have_a_source_page_and_wrap_the_dateline(self):
        obj = {"type": "LineString", "coordinates": [[179, 1], [-179, 0]]}
        data = json.dumps(obj).encode()
        pages, label, rgba = decode("map", "geojson", data)
        self.assertEqual(pages, 2)
        self.assertIn("2 points", label)
        self.assertEqual(len(rgba), 768 * 768 * 4)
        # Across the dateline the line spans two degrees by one degree.
        # A naive extent would make it nearly horizontal.
        def pixel(x, y):
            start = 4 * (y * 768 + x)
            return rgba[start:start + 3]
        self.assertTrue(pixel(84, 203)[0] > 190)
        self.assertTrue(pixel(684, 503)[0] > 190)
        self.assertEqual(json.loads(decode("map", "geojson", data, 1)[2]), obj)
        empty = b'{"type":"FeatureCollection","features":[]}'
        self.assertEqual(json.loads(decode("map", "geojson", empty)[2]), json.loads(empty))

    def test_tracks_and_landmarks_parse_inline_coordinates_only(self):
        gpx = b'<gpx xmlns="urn:gpx"><trk><trkseg><trkpt lon="2" lat="3"/></trkseg></trk></gpx>'
        kml = b'<kml><Point><coordinates>2,3,123</coordinates></Point></kml>'
        for ext, data in (("gpx", gpx), ("kml", kml)):
            self.assertIn("1 point", decode("map", ext, data)[1])
            self.assertEqual(decode("map", ext, data, 1)[2], data.decode())
        for bad in (b'<!DOCTYPE gpx><gpx/>', b'<gpx><wpt lon="nan" lat="0"/></gpx>', b'<gpx>'):
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                decode("map", "gpx", bad, 1)
            self.assertNotEqual(failure.exception.returncode, 42)

    @staticmethod
    def npy(dtype, shape, payload, fortran=False, version=1):
        fields = {"descr": dtype, "fortran_order": fortran, "shape": shape}
        width = 2 if version == 1 else 4
        header = repr(fields).encode()
        header += b" " * (-(8 + width + len(header) + 1) % 64) + b"\n"
        return b"\x93NUMPY" + bytes([version, 0]) + len(header).to_bytes(width, "little") + header + payload

    def test_numpy_array_pages_preserve_order_and_endianness(self):
        import struct

        first = self.npy(">i2", (2, 3), struct.pack(">6h", 1, 4, 2, 5, 3, 6), True)
        second = self.npy("<f4", (), struct.pack("<f", -1.25), version=2)
        empty = self.npy("|u1", (0, 2), b"", version=3)
        data = archive(**{"matrix.npy": first, "scalar.npy": second, "empty.npy": empty})
        pages, label, body = decode("array", "npz", data)
        self.assertEqual(pages, 3)
        self.assertIn("NPZ", label)
        for token in ("matrix", "(2, 3)", "int16", "Fortran", "1  2  3\n4  5  6"):
            self.assertIn(token, body)
        self.assertIn("-1.25", decode("array", "npz", data, 1)[2])
        self.assertIn("0 of 0", decode("array", "npz", data, 2)[2])
        self.assertIn("float32", decode("array", "npy", second)[2])
        with self.assertRaises(subprocess.CalledProcessError) as failure:
            decode("array", "npz", data, 3)
        self.assertEqual(failure.exception.returncode, 42)

    def test_numpy_bounds_and_inert_object_payloads(self):
        obj = self.npy("|O", (1,), b"untrusted object payload")
        body = decode("array", "npy", obj)[2]
        self.assertIn("Metadata only", body)
        self.assertNotIn("untrusted", body)
        data = self.npy("|u1", (100,), bytes(range(100)))
        self.assertIn("64 of 100", decode("array", "npy", data)[2])
        for bad in (data[:-1], data + b"extra", data.replace(b"(100,", b"(-20,"),
                    data.replace(b"False", b"1 + 2"), data[:8] + b"\xff\xff" + data[10:]):
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                decode("array", "npz", archive(**{"bad.npy": bad}), 1)
            self.assertNotEqual(failure.exception.returncode, 42)
        with self.assertRaises(subprocess.CalledProcessError):
            decode("array", "npz", archive(**{"large.npy": b"\0" * (32 * 1024 * 1024 + 1)}))

    def test_calendar_pages_preserve_time_zones_folding_and_escaped_text(self):
        raw = ("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:研讨会\\,上\r\n 海\r\n"
               'DTSTART;TZID="Asia/Shanghai":20270915T090000\r\nDTEND:20270915T020000Z\r\n'
               'ORGANIZER;CN="小组: 华东":mailto:team@example.org\r\n'
               "DESCRIPTION:第一行\\n第二行\\;确认\r\nATTACH:https://example.org/private\r\n"
               "BEGIN:VALARM\r\nDESCRIPTION:secret\r\nEND:VALARM\r\nEND:VEVENT\r\n"
               "BEGIN:VEVENT\r\nSUMMARY:假期\r\nDTSTART;VALUE=DATE:20271001\r\n"
               "DTEND;VALUE=DATE:20271003\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n").encode()
        raw = raw.replace("研".encode(), b"\xe7\r\n\t\xa0\x94")
        pages, _, text = decode("organizer", "ics", raw)
        self.assertEqual(pages, 2)
        for part in ("研讨会,上海", "2027-09-15 09:00:00 (Asia/Shanghai)", "02:00:00 (UTC)",
                     "第一行\n第二行;确认", "小组: 华东 <team@example.org>"):
            self.assertIn(part, text)
        for part in ("private", "secret", "假期"):
            self.assertNotIn(part, text)
        last = decode("organizer", "ics", raw, 1)[2]
        self.assertIn("假期", last)
        self.assertIn("2027-10-03 (exclusive)", last)
        self.assertNotIn("研讨会", last)

    def test_contact_pages_decode_text_but_ignore_photos_and_links(self):
        raw = ("BEGIN:VCARD\nVERSION:3.0\nFN:杨青\nORG:设计部;二组\nitem1.TEL;TYPE=CELL:tel:123\n"
               "EMAIL:yang@example.org\nPHOTO;ENCODING=b:secret\n hidden\nURL:https://example.org/private\n"
               "END:VCARD\nBEGIN:VCARD\nVERSION:2.1\n"
               "FN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=E6=9E=97=\n=E6=B5=B7\nEND:VCARD\n").encode()
        for ext in ("vcf", "vcard"):
            pages, _, text = decode("organizer", ext, raw)
            self.assertEqual(pages, 2)
            for part in ("杨青", "设计部 · 二组", "Phone: 123", "yang@example.org"):
                self.assertIn(part, text)
            for part in ("secret", "hidden", "private", "林海"):
                self.assertNotIn(part, text)
            self.assertEqual(decode("organizer", ext, raw, 1)[2], "Name: 林海")

    def test_organizer_distinguishes_incomplete_and_out_of_range(self):
        raw = b"BEGIN:VCALENDAR\nBEGIN:VFREEBUSY\nFREEBUSY:20270501T090000Z/PT1H\nEND:VFREEBUSY\nEND:VCALENDAR\n"
        self.assertIn("20270501T090000Z/PT1H", decode("organizer", "ifb", raw)[2])
        with self.assertRaises(subprocess.CalledProcessError) as failure:
            decode("organizer", "ifb", raw, 1)
        self.assertEqual(failure.exception.returncode, 42)
        for bad in (raw[:-14], raw.replace(b"END:VFREEBUSY", b"END:VEVENT"),
                    b"BEGIN:VCARD\nFN:Unfinished", raw + b"x" * (4 * 1024 * 1024)):
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                decode("organizer", "ifb", bad, 1)
            self.assertNotEqual(failure.exception.returncode, 42)

    def test_mesh_views_and_depth_are_independent_of_face_order(self):
        # Two crossing planes. Neither face is entirely behind the other.
        verts = (b"mtllib ignored.mtl\nusemtl ignored\n"
                 b"v 0 0 0\nv 2 0 0\nv 2 1 0\nv 0 1 0\n"
                 b"v 0 0 -1\nv 2 0 1\nv 2 1 1\nv 0 1 -1\n"
                 b"vt 0 0\nvn 0 0 1\n")
        a = b"f 1/1/1 2/1/1 3/1/1 4/1/1\n"
        b = b"f -4//1 -3//1 -2//1 -1//1\n"
        pages, label, iso = decode("model", "obj", verts + a + b)
        self.assertEqual(pages, 4)
        self.assertIn("Iso", label)
        self.assertIn("2 faces", label)
        self.assertEqual(len(iso), 960 * 840 * 4)
        self.assertEqual(set(iso[3::4]), {255})
        _, label, top = decode("model", "obj", verts + a + b, 3)
        self.assertIn("Top", label)
        self.assertNotEqual(top, iso)
        other = decode("model", "obj", verts + b + a, 3)[2]
        for x in (240, 720):
            start = 4 * (420 * 960 + x)
            self.assertEqual(top[start:start + 4], other[start:start + 4])
        self.assertNotEqual(top[4 * (420 * 960 + 240) + 1], top[4 * (420 * 960 + 720) + 1])

    def test_ascii_and_binary_stl_and_ascii_ply_agree(self):
        import struct
        raw = (b"solid triangle\nfacet normal 0 0 1\nouter loop\n"
               b"vertex 0 0 0\nvertex 2 0 0\nvertex 0 1 0\n"
               b"endloop\nendfacet\nendsolid triangle\n")
        binary = b"solid".ljust(80, b" ") + struct.pack(
            "<I12fH", 1, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0)
        ply = (b"ply\nformat ascii 1.0\ncomment sample\nelement vertex 3\n"
               b"property float z\nproperty float x\nproperty float y\n"
               b"element face 1\nproperty list uchar int vertex_indices\n"
               b"end_header\n0 0 0\n0 2 0\n0 0 1\n3 0 1 2\n")
        pages, label, pixels = decode("model", "stl", raw)
        self.assertEqual(pages, 4)
        self.assertIn("STL", label)
        self.assertEqual(decode("model", "stl", binary)[2], pixels)
        self.assertEqual(decode("model", "ply", ply)[2], pixels)

    def test_mesh_rejects_invalid_data_before_reporting_missing_pages(self):
        import struct
        vertices = b"v 0 0 0\nv 1 0 0\nv 0 1 0\n"
        valid = vertices + b"f 1 2 3\n"
        bad = [("obj", valid.replace(b"1 0 0", b"nan 0 0")),
               ("obj", valid + b"call other.obj\n"),
               ("obj", vertices + b"f 1 2 -4\n"),
               ("obj", vertices + b"f 0 1 2\n"),
               ("obj", vertices + b"f " + b"1 2 3 " * 43),
               ("obj", vertices + b"f 1 2 3\n" * 20001),
               ("stl", b"\0" * 80 + struct.pack("<I12fH", 1, float("inf"), *([0] * 12))),
               ("stl", b"solid incomplete\nfacet normal 0 0 0\n"),
               ("ply", b"ply\nformat ascii 1.0\nelement vertex 60001\n")]
        for ext, data in bad:
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                decode("model", ext, data, 4)
            self.assertNotEqual(failure.exception.returncode, 42)
        with self.assertRaises(subprocess.CalledProcessError) as failure:
            decode("model", "obj", valid, 4)
        self.assertEqual(failure.exception.returncode, 42)

    def test_tables_and_inert_code(self):
        rows = decode("records", "csv", '字段,Value\n甲,"a,b"\n乙,"2\n3"'.encode())[2]
        self.assertIn("a,b", rows)
        self.assertIn("2 ↵ 3", rows)
        self.assertIn("甲", rows)
        self.assertEqual(json.loads(decode("data", "json", b'{"ok":true}')[2]), {"ok": True})
        notebook = b'{"cells":[{"cell_type":"code","source":["raise Exception()"],"outputs":["not source"]}]}'
        self.assertEqual(decode("data", "ipynb", notebook)[2], "[code]\nraise Exception()")

    def test_csv_record_pages_keep_headers_and_quoted_newlines(self):
        raw = '序号;备注\r\n' + ''.join(f'{i};"end {i}\nnext"\r\n' for i in range(1, 402))
        for encoding in ("utf-16", "gb18030"):
            data = raw.encode(encoding)
            pages, label, middle = decode("records", "csv", data, 1)
            self.assertEqual(pages, 3)
            self.assertIn("201–400 / 401", label)
            self.assertTrue(middle.startswith("序号"))
            self.assertIn("end 201 ↵ next", middle)
            self.assertIn("end 400 ↵ next", middle)
            self.assertNotIn("end 200 ↵ next", middle)
            self.assertNotIn("end 401 ↵ next", middle)
            self.assertEqual(len(middle.splitlines()), 202)
        last = decode("records", "csv", raw.encode(), 2)[2]
        self.assertIn("end 401 ↵ next", last)
        self.assertEqual(len(last.splitlines()), 3)
        tsv = b"key\tvalue\n" + b"abc\tdef\n" * 200
        self.assertEqual(decode("records", "tsv", tsv)[0], 1)
        self.assertEqual(decode("records", "csv", b"")[0], 1)

    def test_ambiguous_decimal_commas_do_not_create_a_phantom_page(self):
        raw = "SKU;Price,EUR;Description,EN\n"
        raw += "".join(f"{i};4,99;red, small\n" for i in range(1, 400))
        raw += '400;4,99;"red,\nsmall"\n'
        pages, label, body = decode("records", "csv", raw.encode(), 1)
        self.assertEqual(pages, 2)
        self.assertIn("201–400 / 400", label)
        self.assertIn("red, ↵ small", body)

    def test_incomplete_quoted_records_are_not_missing_pages(self):
        for ext, sep in (("csv", ","), ("csv", ";"), ("tsv", "\t")):
            raw = f"id{sep}label\n" + "".join(f"{i}{sep}Label-{i}\n" for i in range(401))
            incomplete = raw.replace(f"7{sep}Label-7\n", f'7{sep}"Label-7\n')
            for page in (0, 2):
                with self.assertRaises(subprocess.CalledProcessError) as failure:
                    decode("records", ext, incomplete.encode(), page)
                self.assertNotEqual(failure.exception.returncode, 42)

    def test_json_lines_and_notebooks_page_without_running_cells(self):
        raw = b"".join(b'{"id":%d}\n\n' % i for i in range(1, 102))
        pages, label, last = decode("records", "ndjson", raw, 1)
        self.assertEqual((pages, json.loads(last)), (2, [{"id": 101}]))
        self.assertIn("101–101", label)
        bad = decode("records", "jsonl", raw + b'{unfinished', 1)
        self.assertEqual(bad[0], 2)
        self.assertIn("unformatted", bad[1])
        self.assertNotIn('"id":100', bad[2])
        self.assertIn("{unfinished", bad[2])
        cells = [{"cell_type": "code", "source": [f"print({i})"], "outputs": ["secret"]}
                 for i in range(21)]
        pages, _, body = decode("data", "ipynb", json.dumps({"cells": cells}).encode(), 1)
        self.assertEqual((pages, body), (2, "[code]\nprint(20)"))

    def test_malformed_notebooks_never_fall_back_to_outputs(self):
        cell = {"cell_type": "code", "outputs": ["private"]}
        data = json.dumps({"cells": [cell]}).encode()
        for page in (0, 1):
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                decode("data", "ipynb", data, page)
            self.assertNotEqual(failure.exception.returncode, 42)
        cell["source"] = "print(42)"
        self.assertEqual(decode("data", "ipynb", json.dumps({"cells": [cell]}).encode())[2],
                         "[code]\nprint(42)")

    def test_logs_and_subtitles_preserve_lines_and_encodings(self):
        raw = "日志\r\n" * 300 + "第301行"
        pages, label, end = decode("records", "log", raw.encode("utf-16"), 1)
        self.assertEqual((pages, end), (2, "第301行"))
        self.assertIn("301–301 / 301", label)
        for ext in ("lrc", "srt", "vtt"):
            self.assertEqual(decode("records", ext, "字幕".encode("gb18030"))[2], "字幕")
        self.assertEqual(json.loads(decode("map", "geojson", b'{"type":"Point"}')[2])["type"], "Point")

    def test_archive_pages_reach_late_entries_without_extracting_them(self):
        import tarfile
        paths = [f"data/entry-{i:04d}" for i in range(1, 503)]
        zipped = archive(**dict.fromkeys(paths, "contents"))
        buf = io.BytesIO()
        with tarfile.open(mode="w:gz", fileobj=buf) as tar:
            for path in paths:
                tar.addfile(tarfile.TarInfo(path))
        for ext, data in (("zip", zipped), ("tgz", buf.getvalue())):
            pages, label, text = decode("archive", ext, data, 2)
            self.assertEqual(pages, 3)
            self.assertIn("401–502 / 502", label)
            self.assertIn(paths[-1], text)
            self.assertNotIn(paths[399], text)
            self.assertNotIn("contents", text)

    def test_only_out_of_range_pages_signal_a_stale_preview(self):
        book = archive(**{"xl/worksheets/sheet1.xml": "<sheet/>"})
        for kind, ext, data in (("office", "xlsx", book), ("records", "csv", b"a\n1\n"),
                                ("archive", "zip", archive(a="x"))):
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                decode(kind, ext, data, 1)
            self.assertEqual(failure.exception.returncode, 42)
        for kind, ext in (("office", "xlsx"), ("archive", "zip"), ("pdf", "pdf")):
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                decode(kind, ext, b"broken", 1)
            self.assertNotEqual(failure.exception.returncode, 42)

    def test_regional_tables(self):
        for enc in ("utf-16", "gb18030", "utf-8-sig"):
            for sep in (";", "\t", ","):
                data = f'城市{sep}销售额\r\n杭州{sep}"1,900"\r\n北京{sep}100'.encode(enc)
                rows = decode("records", "csv", data)[2]
                self.assertIn("城市", rows)
                self.assertIn("杭州", rows)
                self.assertIn("1,900", rows)
                self.assertIn("│", rows)

    def test_plist_and_office_templates(self):
        import plistlib
        for fmt in (plistlib.FMT_BINARY, plistlib.FMT_XML):
            data = plistlib.dumps({"name": "工具", "payload": b"abcdef"}, fmt=fmt)
            self.assertEqual(json.loads(decode("data", "plist", data)[2]),
                             {"name": "工具", "payload": "<6 bytes>"})
        package = archive(**{"word/document.xml": "<body><p><t>Invoice</t></p></body>",
                              "word/vbaProject.bin": "ignored"})
        self.assertEqual(decode("office", "dotm", package)[1:], ("DOTM · text", "Invoice"))
        self.assertIn("vbaProject.bin", decode("archive", "vsix", package)[2])

    def test_mail_is_text_only(self):
        from email.message import EmailMessage
        mail = EmailMessage()
        mail["Subject"] = "报告"
        mail.set_content('<head><style>ignored</style></head><p>正文</p>'
                         '<img src="https://example.invalid/"><script>ignored</script>', subtype="html")
        mail.add_attachment(b"secret", maintype="application", subtype="pdf", filename="summary.pdf")
        body = decode("message", "eml", mail.as_bytes())[2]
        for wanted in ("报告", "正文", "summary.pdf"):
            self.assertIn(wanted, body)
        for unwanted in ("ignored", "secret", "example.invalid"):
            self.assertNotIn(unwanted, body)
        self.assertIn("Hello", decode("message", "eml", b"Subject: Test\r\n\r\nHello")[2])

    def test_sqlite_snapshot_without_views_or_generated_expressions(self):
        import sqlite3
        if not hasattr(sqlite3.Connection, "deserialize") or sqlite3.sqlite_version_info < (3, 37):
            self.skipTest("SQLite snapshot support unavailable")
        with sqlite3.connect(":memory:") as db:
            db.executescript("""
                CREATE TABLE "a""; end" ("my""column", derived AS (upper("my""column")));
                INSERT INTO "a""; end" VALUES ('visible');
                CREATE VIEW hidden AS SELECT 1;
                CREATE TABLE b (x, y);
                INSERT INTO b VALUES (NULL, X'010203');
            """)
            snapshot = db.serialize()
        db.close()
        pages, label, first = decode("database", "db", snapshot)
        self.assertEqual(pages, 2)
        self.assertIn("SQLite", label)
        self.assertIn('my"column', first)
        self.assertIn("visible", first)
        self.assertNotIn("derived", first)
        second = decode("database", "sqlite3", snapshot, page=1)[2]
        self.assertIn("NULL", second)
        self.assertIn("<BLOB 3 B>", second)
        with self.assertRaises(subprocess.CalledProcessError):
            decode("database", "db", snapshot[:18] + b"\x02\x02" + snapshot[20:])

    def packed_sample(self, color=(31, 111, 203, 171), size=(17, 23), codec="PNG", **kwargs):
        try:
            from PIL import Image
        except ImportError:
            self.skipTest("Pillow unavailable")
        data = io.BytesIO()
        image = Image.new("RGBA", size, color)
        if codec == "JPEG":
            image = image.convert("RGB")
        image.save(data, codec, **kwargs)
        return data.getvalue()

    def test_drawing_previews_prefer_saved_composites_and_keep_alpha(self):
        main = self.packed_sample()
        thumb = self.packed_sample((20, 10, 30, 255), (2, 4))
        for ext, name in [("kra", "preview.png"), ("krz", "preview.png"),
                          ("ora", "Thumbnails/thumbnail.png")]:
            with self.subTest(ext=ext):
                data = archive(**{name: thumb, "mergedimage.png": main, "stack.xml": "unread"})
                total, label, body = decode("drawing", ext, data)
                self.assertEqual((total, label), (1, f"{ext.upper()} · composite · 17 × 23"))
                self.assertEqual(body, bytes([31, 111, 203, 171]) * (17 * 23))
                data = archive(**{name: thumb, "mergedimage.png": b"invalid"})
                self.assertEqual(decode("drawing", ext, data)[2], bytes([20, 10, 30, 255]) * 8)

    def test_design_and_cad_previews_use_only_known_png_members(self):
        img = self.packed_sample()
        for ext, part in [("fcstd", "thumbnails/Thumbnail.png"), ("3mf", "Metadata/thumbnail.png"),
                          ("3mf", "Metadata/plate_1.png"), ("sketch", "previews/preview.png"),
                          ("odg", "Thumbnails/thumbnail.png"), ("otg", "Thumbnails/thumbnail.png")]:
            with self.subTest(ext=ext, part=part):
                total, label, body = decode("drawing", ext, archive(**{part: img}))
                self.assertEqual((total, label), (1, f"{ext.upper()} · thumbnail · 17 × 23"))
                self.assertEqual(body, bytes([31, 111, 203, 171]) * (17 * 23))
        for name, part in [("../mergedimage.png", img), ("data/mergedimage.png", img),
                           ("mergedimage.png", self.packed_sample(codec="JPEG")),
                           ("preview.png", b'<svg><image href="not-loaded.png"/></svg>')]:
            self.assertIn("no saved preview", decode("drawing", "kra", archive(**{name: part}))[1])

    def test_cbz_natural_order_and_archive_index(self):
        book = archive(**{
            "Chapter10/2.png": self.packed_sample((10, 0, 0, 255)),
            "__MACOSX/1.png": "ignore", ".hidden/1.png": "ignore", "../out.png": "ignore",
            "Chapter2/10.PNG": self.packed_sample((2, 10, 0, 255)),
            "Chapter2/1.png": self.packed_sample((2, 1, 0, 255)),
            "Chapter2/2.png": self.packed_sample((2, 2, 0, 255)),
            "ComicInfo.xml": "never execute", "other.svg": "not raster",
        })
        for pg, first in enumerate([(2, 1), (2, 2), (2, 10), (10, 0)]):
            pages, label, data = decode("archive", "cbz", book, pg)
            self.assertEqual(pages, 5)
            self.assertIn(f"CBZ · {pg + 1}/4 · 17 × 23", label)
            self.assertEqual(tuple(data[:2]), first)
        pages, label, names = decode("archive", "cbz", book, 4)
        self.assertEqual(pages, 5)
        self.assertIn("ComicInfo.xml", names)
        self.assertNotIn("never execute", names)
        self.assertEqual(decode("archive", "zip", book)[0], 1)
        with self.assertRaises(subprocess.CalledProcessError) as caught:
            decode("archive", "cbz", book, 5)
        self.assertEqual(caught.exception.returncode, 42)

    def test_cbz_current_directory_components_do_not_hide_pages(self):
        package = archive(**{"./卷/./page10.png": self.packed_sample((10, 1, 2, 255)),
                             "卷/page2.png": self.packed_sample((2, 1, 2, 255)),
                             ".\\卷\\page1.png": self.packed_sample((1, 1, 2, 255)),
                             "./卷/.hidden/bad.jpg": b"", "./卷/../bad.jpg": b"",
                             "./__MACOSX/bad.jpg": b""})
        for i, expected in enumerate([1, 2, 10]):
            pages, label, body = decode("archive", "cbz", package, i)
            self.assertEqual((pages, body[0]), (4, expected))
        self.assertIn("./卷/./page10.png", decode("archive", "cbz", package, 3)[2])

    def test_cbz_large_index_and_missing_pages_are_distinct_from_damage(self):
        files = {f"note{i}": "" for i in range(200)}
        files["broken.jpg"] = "damaged"
        book = archive(**files)
        self.assertIn("unavailable", decode("archive", "cbz", book, 0)[1])
        self.assertIn("1–200 / 201", decode("archive", "cbz", book, 1)[1])
        self.assertIn("broken.jpg", decode("archive", "cbz", book, 2)[2])
        self.assertIn("bytes / name", decode("archive", "cbz", archive(readme="text"))[1])
        with self.assertRaises(subprocess.CalledProcessError) as caught:
            decode("archive", "cbz", b"not zip", 2)
        self.assertNotEqual(caught.exception.returncode, 42)

    def test_cbz_isolates_broken_pages_and_bounds_label_and_pixels(self):
        name = "2\n" + "页" * 180 + ".png"
        book = archive(**{"1.jpg": b"broken", name: self.packed_sample(size=(4096, 32))})
        self.assertIn("unavailable", decode("archive", "cbz", book)[1])
        n, label, data = decode("archive", "cbz", book, 1)
        self.assertEqual(n, 3)
        self.assertIn("4096 × 32", label)
        self.assertNotIn("\n", label)
        self.assertLess(len(label.encode()), 200)
        self.assertEqual(len(data), 2048 * 16 * 4)

    def test_cbz_tiff_and_exif_orientation_with_optional_codecs(self):
        tiff = self.packed_sample(codec="TIFF")
        self.assertEqual(decode("image", "tiff", tiff)[2], bytes([31, 111, 203, 171]) * (17 * 23))
        from PIL import Image
        tags = Image.Exif()
        tags[274] = 6
        book = archive(**{"1.tiff": tiff, "2.jpg": self.packed_sample(codec="JPEG", exif=tags)})
        self.assertEqual(decode("archive", "cbz", book)[2], bytes([31, 111, 203, 171]) * (17 * 23))
        self.assertEqual(decode("archive", "cbz", book, 1, dimensions=(23, 17))[2],
                         decode("image", "jpeg", self.packed_sample(codec="JPEG", exif=tags))[2])

    def test_packed_images_reject_links_and_ambiguous_composites(self):
        import warnings
        img = self.packed_sample()
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as z:
            link = zipfile.ZipInfo("preview.png")
            link.create_system = 3
            link.external_attr = 0o120777 << 16
            z.writestr(link, img)
            with warnings.catch_warnings():
                warnings.simplefilter("ignore", UserWarning)
                z.writestr("mergedimage.png", img)
                z.writestr("mergedimage.png", img)
        self.assertIn("no saved preview", decode("drawing", "kra", buf.getvalue())[1])
        self.assertIn("unavailable", decode("archive", "cbz", buf.getvalue(), 2)[1])

    def test_archive_is_only_listed(self):
        package = archive(**{"../not-extracted": "hidden contents"})
        names = decode("archive", "zip", package)[2]
        self.assertIn("../not-extracted", names)
        self.assertNotIn("hidden contents", names)
        self.assertEqual(decode("archive", "gz", gzip.compress(b"test logs"))[2], "test logs")

    def test_slides_and_word(self):
        doc = archive(**{"word/document.xml": "<document><p><t>Hello</t><t> World</t></p></document>"})
        self.assertEqual(decode("office", "docx", doc)[2], "Hello World")
        deck = archive(**{"ppt/slides/slide10.xml": "<p><t>last</t></p>",
                          "ppt/slides/slide2.xml": "<p><t>first</t></p>"})
        n, _, text = decode("office", "pptx", deck, 1)
        self.assertEqual((n, text), (2, "last"))
        with self.assertRaises(subprocess.CalledProcessError):
            decode("office", "pptx", deck, 2)

    def test_workbook_windows_keep_header_and_relationship_order(self):
        rows = "".join(f"<row><c><v>item-{i}</v></c></row>" for i in range(1, 408))
        book = archive(**{
            "xl/workbook.xml": '<book xmlns:r="rel"><sheet name="订单" r:id="a"/><sheet r:id="b"/></book>',
            "xl/_rels/workbook.xml.rels": '<rels><r Id="a" Target="worksheets/sheet2.xml"/>'
                                          '<r Id="b" Target="worksheets/sheet1.xml"/></rels>',
            "xl/worksheets/sheet1.xml": "<sheet/>",
            "xl/worksheets/sheet2.xml": f"<sheet><row><c><v>Item</v></c></row>{rows}</sheet>",
        })
        for page, ext in enumerate(("xlsx", "xlsm", "xltx")):
            n, label, body = decode("office", ext, book, page)
            start, end = page * 200 + 1, min(407, page * 200 + 200)
            self.assertEqual(n, 4)
            self.assertIn(f"sheet 1/2 · {start}–{end} / 407", label)
            self.assertIn("'订单'\n\nItem\n", body)
            self.assertEqual(body.splitlines()[4:], [f"item-{i}" for i in range(start, end + 1)])
        self.assertIn("sheet 2/2", decode("office", "xltm", book, 3)[1])
        with self.assertRaises(subprocess.CalledProcessError) as stale:
            decode("office", "xlsx", book, 4)
        self.assertEqual(stale.exception.returncode, 42)

    def test_ods_repeated_rows_cross_pages_and_skip_empty_tail(self):
        ods = archive(**{"content.xml": """
        <doc xmlns:t="table" xmlns:o="office"><table t:name="Sales">
          <table-row><cell>Order</cell></table-row>
          <table-row t:number-rows-repeated="199"><cell>A</cell></table-row>
          <table-row t:number-rows-repeated="2"><cell/></table-row>
          <table-row t:number-rows-repeated="201"><cell o:value="68"/></table-row>
          <table-row><cell o:date-value="2026-04-03"/></table-row>
          <table-row t:number-rows-repeated="999000"><cell/></table-row>
        </table><table/></doc>"""})
        pages, label, body = decode("office", "ods", ods, 1)
        self.assertEqual(pages, 4)
        self.assertIn("201–400 / 403", label)
        self.assertEqual(body.splitlines()[4:], [""] + ["68"] * 199)
        last = decode("office", "ods", ods, 2)[2]
        self.assertIn("'Sales'\n\nOrder", last)
        self.assertEqual(last.splitlines()[-3:], ["68", "68", "2026-04-03"])
        self.assertIn("sheet 2/2", decode("office", "ods", ods, 3)[1])

    def test_invalid_sheet_data_does_not_trigger_stale_page_retry(self):
        for ext, parts in (
            ("ods", {"content.xml": '<table><table-row number-rows-repeated="-1"/></table>'}),
            ("xlsx", {"xl/worksheets/sheet1.xml": "<sheet/>", "xl/worksheets/sheet2.xml": "<broken>"}),
        ):
            with self.assertRaises(subprocess.CalledProcessError) as invalid:
                decode("office", ext, archive(**parts), 9)
            self.assertNotEqual(invalid.exception.returncode, 42)

    def test_sqlite_windows_keep_every_row_and_skip_views(self):
        import sqlite3
        if not hasattr(sqlite3.Connection, "deserialize") or sqlite3.sqlite_version_info < (3, 37):
            self.skipTest("SQLite snapshot support unavailable")
        with sqlite3.connect(":memory:") as db:
            db.executescript("""
                CREATE TABLE a (id INTEGER PRIMARY KEY, price) WITHOUT ROWID;
                CREATE INDEX prices ON a(price);
                CREATE VIEW b AS SELECT * FROM a;
                CREATE TABLE c (empty);
            """)
            db.executemany("INSERT INTO a VALUES (?, ?)", ((i, 500 - i) for i in range(1, 404)))
            snapshot = db.serialize()
        db.close()
        for page in range(3):
            n, label, body = decode("database", "sqlite", snapshot, page)
            self.assertEqual(n, 4)
            start, end = page * 200 + 1, min(403, page * 200 + 200)
            self.assertIn(f"table 1/2 · {start}–{end} / 403", label)
            self.assertIn("price", body)
            ids = [int(row.split("│")[0]) for row in body.splitlines()[4:]]
            self.assertEqual(ids, list(range(start, end + 1)))
        self.assertIn("'c'\n\nempty", decode("database", "sqlite", snapshot, 3)[2])

    def test_wide_table_pages_never_discard_the_last_records(self):
        header = ["id"] + ["Field"] * 14 + ["end"]
        records = [[f"R{i:03}", *(["数据📚" * 12] * 14), f"END-{i:03}"] for i in range(1, 202)]
        csv = "\n".join(",".join(row) for row in [header, *records]).encode()
        rows = "".join("<row>" + "".join(f"<c><v>{v}</v></c>" for v in row) + "</row>"
                       for row in [header, *records])
        book = archive(**{"xl/worksheets/sheet1.xml": f"<sheet>{rows}</sheet>"})
        for kind, ext, data in (("records", "csv", csv), ("office", "xlsx", book)):
            pages, _, body = decode(kind, ext, data)
            self.assertEqual(pages, 2)
            self.assertLessEqual(len(body.encode()), 180 * 1024)
            self.assertIn("…", body)
            lines = body.splitlines()[2:]
            self.assertEqual(len(lines), 200)
            for line, record in zip(lines, records):
                self.assertTrue(line.startswith(record[0]) and line.endswith(record[-1]))
            last = decode(kind, ext, data, 1)[2]
            self.assertIn(records[-1][1], last)
            self.assertTrue(last.endswith("END-201"))

    def test_column_groups_keep_all_fields_before_advancing_rows(self):
        header = ["ID"] + [f"C{i}" for i in range(2, 36)]
        rows = [[f"R{i}"] + [f"V{i}-{j}" for j in range(2, 36)] for i in range(1, 202)]
        for ext, sep in (("csv", ","), ("tsv", "\t"), ("tab", "\t"), ("psv", "|")):
            data = "\n".join(sep.join(row) for row in [header, *rows]).encode()
            for page in range(6):
                pages, label, body = decode("records", ext, data, page)
                self.assertEqual(pages, 6)
                block, group = divmod(page, 3)
                start = 16 * group
                end = min(35, start + 16)
                self.assertIn(f"cols {start + 1}–{end} / 35", label)
                projected = [row[:1] + row[start:end] if group else row[:end]
                             for row in [header, *rows[block * 200:block * 200 + 200]]]
                lines = body.splitlines()
                self.assertEqual([[v.strip() for v in line.split("│")] for line in lines[:1] + lines[2:]],
                                 projected)

    def test_late_ragged_fields_and_quoted_pipe_exports(self):
        raw = "ID|Note\n" + 'a|"A|B\n中文"\n' * 200 + "b|" + "|" * 15 + "tail\n"
        data = raw.encode("utf-16")
        pages, label, body = decode("records", "psv", data)
        self.assertEqual(pages, 4)
        self.assertIn("cols 1–16 / 17", label)
        self.assertIn("A|B ↵ 中文", body)
        last = decode("records", "psv", data, 3)[2]
        self.assertEqual(last.splitlines()[-1].split(" │ "), ["b ", "tail"])
        with self.assertRaises(subprocess.CalledProcessError) as stale:
            decode("records", "psv", data, 4)
        self.assertEqual(stale.exception.returncode, 42)
        with self.assertRaises(subprocess.CalledProcessError) as broken:
            decode("records", "psv", (raw + '"unfinished').encode(), 4)
        self.assertNotEqual(broken.exception.returncode, 42)

    def test_sparse_excel_columns_do_not_shift_or_expand_styled_tails(self):
        sheet = """<sheet>
          <row><c r="A1"><v>Key</v></c><c r="Q1"><v>Cost</v></c>
          <c><v>Note</v></c><c r="XFD1" s="1"/></row>
          <row><c><v>k1</v></c><c r="R2" t="inlineStr"><is><t>末列</t></is></c></row>
          <row><c r="Q3" t="s"><v>0</v></c></row></sheet>"""
        book = archive(**{"xl/sharedStrings.xml": "<sst><si><t>shared</t></si></sst>",
                          "xl/worksheets/sheet1.xml": sheet, "xl/worksheets/sheet2.xml": "<sheet/>"})
        pages, label, body = decode("office", "xlsx", book, 1)
        self.assertEqual(pages, 3)
        self.assertIn("cols 17–18 / 18 + col 1", label)
        lines = body.splitlines()
        self.assertEqual([[v.strip() for v in line.split("│")] for line in lines[:1] + lines[2:]],
                         [["Key", "Cost", "Note"], ["k1", "", "末列"], ["", "shared", ""]])
        self.assertIn("sheet 2/2", decode("office", "xlsm", book, 2)[1])

    def test_ods_project_repeated_columns_only_after_finding_used_extent(self):
        data = archive(**{"content.xml": """<table>
          <table-row><cell>Key</cell><cell number-columns-repeated="32">Header</cell></table-row>
          <table-row number-rows-repeated="201"><cell number-columns-repeated="32"/>
            <cell string-value="right"/><cell number-columns-repeated="1000000"/></table-row>
          <table-row number-rows-repeated="999000"><cell number-columns-repeated="1000000"/></table-row>
        </table>"""})
        pages, label, text = decode("office", "ods", data, 5)
        self.assertEqual(pages, 6)
        self.assertIn("201–201 / 201 · cols 33–33 / 33", label)
        self.assertEqual(text.splitlines()[-1].strip(), "│ right")
        with self.assertRaises(subprocess.CalledProcessError) as oversized:
            decode("office", "ods", archive(**{
                "content.xml": '<table><table-row><cell number-columns-repeated="160001">x</cell></table-row></table>'
            }), 7)
        self.assertNotEqual(oversized.exception.returncode, 42)

    def test_sqlite_projects_only_physical_columns_and_orders_by_off_page_key(self):
        import sqlite3
        if not hasattr(sqlite3.Connection, "deserialize") or sqlite3.sqlite_version_info < (3, 37):
            self.skipTest("SQLite snapshot support unavailable")
        db = sqlite3.connect(":memory:")
        try:
            db.execute('CREATE TABLE a (name, hidden AS (upper(name)), ' +
                       ', '.join(f'v{i}' for i in range(2, 17)) +
                       ', "id""x" INTEGER PRIMARY KEY) WITHOUT ROWID')
            db.execute('CREATE INDEX backwards ON a(name DESC)')
            db.execute('CREATE TABLE b (empty)')
            db.executemany('INSERT INTO a(name,"id""x") VALUES (?, ?)',
                           ((f"k{i:03}", i) for i in range(201, 0, -1)))
            data = db.serialize()
        finally:
            db.close()
        pages, label, body = decode("database", "sqlite", data)
        self.assertEqual(pages, 5)
        self.assertIn("cols 1–16 / 17", label)
        self.assertNotIn("hidden", body)
        self.assertEqual([line.split()[0] for line in body.splitlines()[4:]],
                         [f"k{i:03}" for i in range(1, 201)])
        last = decode("database", "db", data, 3)[2]
        self.assertIn('name │ id"x', last)
        self.assertTrue(last.endswith("k201 │ 201"))
        self.assertIn("table 2/2", decode("database", "db", data, 4)[1])

    def test_empty_excel_values_do_not_extend_a_sheet_to_xfd(self):
        rows = "".join(f"<row><c><v>{i}</v></c></row>" for i in range(1, 1802))
        book = archive(**{
            "xl/worksheets/sheet1.xml": '<sheet><row><c><v>ID</v></c><c r="XFC1"><v/></c>'
                                        '<c r="XFD1" t="inlineStr"><is><t/></is></c></row>'
                                        + rows + '</sheet>',
            "xl/worksheets/sheet2.xml": '<sheet><row><c><v>Key</v></c><c r="Q1"><v/></c>'
                                        '<c><v>0</v></c></row></sheet>',
        })
        pages, label, text = decode("office", "xlsx", book, 9)
        self.assertEqual(pages, 12)
        self.assertIn("1801–1801 / 1801", label)
        self.assertTrue(text.endswith("1801"))
        pages, label, text = decode("office", "xlsx", book, 11)
        self.assertIn("cols 17–18 / 18", label)
        self.assertEqual([s.strip() for s in text.split("│")], ["Key", "", "0"])

    def test_excel_shared_string_zero_is_an_index_not_a_value(self):
        for value, expected in [("", 1), ("0", 1024)]:
            book = archive(**{
                "xl/sharedStrings.xml": f"<sst><si><t>{value}</t></si></sst>",
                "xl/worksheets/sheet1.xml": '<sheet><row><c><v>ID</v></c>'
                                            '<c r="XFD1" t="s"><v>0</v></c></row></sheet>',
            })
            pages, label, body = decode("office", "xlsx", book, expected - 1)
            self.assertEqual(pages, expected)
            if value:
                self.assertIn("cols 16369–16384 / 16384", label)
                self.assertTrue(body.endswith("│ 0"))
            else:
                self.assertEqual(body, "ID")

    def test_ods_values_without_visible_paragraphs_are_not_empty_rows(self):
        ods = archive(**{"content.xml": """
        <table xmlns:o="office" xmlns:t="table">
          <table-row><cell>Flag</cell><cell>Time</cell><cell>State</cell></table-row>
          <table-row t:number-rows-repeated="201">
            <cell o:boolean-value="false"/><cell o:time-value="PT12H34M"/>
            <cell o:string-value="pending"> </cell>
          </table-row>
        </table>"""})
        pages, _, body = decode("office", "ods", ods, 1)
        self.assertEqual(pages, 2)
        self.assertEqual(body.splitlines()[-1], "false │ PT12H34M │ pending")

    def test_sheets_keep_empty_cells(self):
        book = archive(**{"xl/sharedStrings.xml": "<sst><si><t>甲</t></si></sst>",
                          "xl/worksheets/sheet1.xml": "<sheet/>",
                          "xl/worksheets/sheet2.xml": '<row><c r="A2" t="s"><v>0</v></c><c r="C2"><v>33</v></c></row>'})
        n, _, text = decode("office", "xlsx", book, 1)
        self.assertEqual(n, 2)
        self.assertEqual(text, "甲 │  │ 33")
        ods = archive(**{"content.xml": "<doc><table/><table><table-row><cell>ODS</cell></table-row></table></doc>"})
        self.assertEqual(decode("office", "ods", ods, 1)[2], "ODS")

    def test_epub_and_open_document(self):
        book = archive(**{"chapter.xhtml": "<html><h1>Intro</h1><p>Chapter one</p></html>"})
        self.assertIn("Chapter one", decode("office", "epub", book)[2])
        odt = archive(**{"content.xml": "<doc><p>Hello <span>world</span></p></doc>"})
        self.assertEqual(decode("office", "odt", odt)[2], "Hello world")
        odp = archive(**{"content.xml": "<doc><page><p>a</p></page><page><p>b</p></page></doc>"})
        self.assertEqual(decode("office", "odp", odp, 1)[2], "b")

    def test_package_order_uses_links_not_file_numbers(self):
        book = archive(**{
            "META-INF/container.xml": '<container><rootfile full-path="OPS/book.opf"/></container>',
            "OPS/book.opf": '<package><item id="a" href="intro.xhtml"/><itemref idref="a"/></package>',
            "OPS/cover.xhtml": "<p>cover</p>", "OPS/intro.xhtml": "<p>first chapter</p>"})
        self.assertEqual(decode("office", "epub", book)[2], "first chapter")
        slides = archive(**{
            "ppt/presentation.xml": '<doc xmlns:r="rels"><sldId r:id="b"/><sldId r:id="a"/></doc>',
            "ppt/_rels/presentation.xml.rels":
                '<rels><rel Id="a" Target="slides/slide1.xml"/><rel Id="b" Target="slides/slide2.xml"/></rels>',
            "ppt/slides/slide1.xml": "<p><t>last</t></p>", "ppt/slides/slide2.xml": "<p><t>first</t></p>"})
        self.assertEqual(decode("office", "pptx", slides)[2], "first")

    def test_invalid_or_oversized_documents_fail_closed(self):
        for data in [b"bad zip", archive(**{"word/document.xml": "x" * (8 * 1024 * 1024 + 1)}),
                     archive(**{"word/document.xml": '<!DOCTYPE a [<!ENTITY x "expanded">]><p><t>&x;</t></p>'})]:
            with self.assertRaises(subprocess.CalledProcessError):
                decode("office", "docx", data)

    def test_raster_and_pdf(self):
        try:
            from PIL import Image
        except ImportError:
            self.skipTest("Pillow unavailable")
        red = Image.new("RGB", (20, 20), "red")
        blue = Image.new("RGB", (20, 20), "blue")
        for fmt in ["GIF", "TIFF", "PDF"]:
            if fmt == "PDF" and not all(Path("/usr/bin", tool).exists() for tool in ("pdfinfo", "pdftoppm")):
                continue
            buf = io.BytesIO()
            red.save(buf, format=fmt, save_all=True, append_images=[blue])
            n, _, pixels = decode("pdf" if fmt == "PDF" else "image", fmt.lower(), buf.getvalue(), 1)
            self.assertEqual(n, 2)
            self.assertGreater(pixels[2], 240)
            self.assertLess(pixels[0], 10)

    @unittest.skipUnless(os.path.exists("/usr/bin/ffmpeg"), "FFmpeg unavailable")
    def test_silent_audio_has_a_visible_baseline(self):
        import wave
        sample = io.BytesIO()
        with wave.open(sample, "wb") as wav:
            wav.setnchannels(1)
            wav.setsampwidth(2)
            wav.setframerate(8000)
            wav.writeframes(bytes(16000))
        _, label, pixels = decode("audio", "wav", sample.getvalue())
        self.assertIn("waveform", label)
        alpha = pixels[3::4]
        self.assertTrue(any(alpha[119 * 960:121 * 960]))
        self.assertFalse(any(alpha[:100 * 960]))

    @unittest.skipUnless(os.path.exists("/usr/bin/ffmpeg"), "FFmpeg unavailable")
    def test_audio_and_video(self):
        for name, ext, args in [("audio", "wav", ["-i", "sine=frequency=300", "-f", "wav"]),
                                ("video", "mkv", ["-i", "color=c=blue:s=32x32", "-c:v", "ffv1", "-f", "matroska"])]:
            sample = subprocess.check_output(["/usr/bin/ffmpeg", "-v", "error", "-f", "lavfi",
                                              *args, "-threads", "1", "-t", "0.1", "pipe:1"])
            self.assertTrue(any(decode(name, ext, sample)[2]))


if __name__ == "__main__":
    unittest.main()
