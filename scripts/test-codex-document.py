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


def decode(kind, ext, data, page=0):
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
    if not int(w):
        content = content.decode()
    elif len(content) != int(w) * int(h) * 4:
        raise ValueError("partial image")
    return int(n), label, content


class Documents(unittest.TestCase):
    def test_tables_and_inert_code(self):
        rows = decode("data", "csv", '字段,Value\n甲,"a,b"\n乙,"2\n3"'.encode())[2]
        self.assertIn("a,b", rows)
        self.assertIn("2 ↵ 3", rows)
        self.assertIn("甲", rows)
        self.assertEqual(json.loads(decode("data", "json", b'{"ok":true}')[2]), {"ok": True})
        notebook = b'{"cells":[{"cell_type":"code","source":["raise Exception()"],"outputs":["not source"]}]}'
        self.assertEqual(decode("data", "ipynb", notebook)[2], "[code]\nraise Exception()")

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
