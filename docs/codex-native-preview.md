# Codex CLI 原生文件预览

在本机前台运行 Codex CLI，单击回复里的文件链接。按 `Ctrl+X` 再按 `s` 聚焦 Codex 的文件栏，按 `o` 或双击标签文件名即可在终端的原生侧栏中查看。底部的 **o open with…** 也可以单击。此操作要求 Codex 能显示完整路径。读取期间，原侧栏会短暂切换到路径视图。

**Codex 显示 “No preview available for this file” 时也可以按 `o`。** 只要底部显示 `c copy path` 和 `p show path`，终端就能获取文件路径并尝试预览。缺少路径视图的旧版 CLI 保留原有按键行为。

- 单击可识别的 `sandbox:/mnt/data/…` 链接可直接查看本机对应的文件，无需按 Ctrl。拖选文字不会启动预览。
- 聚焦原生预览后，按 `Alt+PageUp`、`Alt+PageDown` 前后翻页，按 `Alt+Home`、`Alt+End` 到首页和末页。多页文件也可以按 `Ctrl+J` 选中页码，输入数字后按回车跳转。光标回到终端后，快捷键交还终端。
- 按 `Ctrl+R` 或点刷新按钮重新读取。若文件更新后原页已不存在，预览会返回第一页。遇到读取或解析错误时不会把损坏的文件当作页数变化。按 `Esc` 或点击关闭返回。
- 点击 **Open in default app** 或在预览内按 `Ctrl+O`，让系统按文件关联打开原文件。即使缺少解码器或文件超出预览限制，也可以手动选择此操作。系统打开工具报告失败时，侧栏会显示提示。若工具已报告成功，后续应用内部的错误可能无法获知。请先核对路径，外部应用可能会执行文档中的活动内容。
- 在 Codex 原来的文件栏按 `e` 继续用 Vim9 编辑源码，按 `f` 定位文件夹。HTML、HTM 和 XHTML 在该文件栏按 `o` 仍使用独立的 WebKit 预览，可按 `Ctrl+O` 打开浏览器。通过 sandbox 链接查看 HTML 时只显示源码。

## 支持范围

| 文件 | 原生侧栏显示内容 |
| --- | --- |
| UTF-8 或带字节序标记的 UTF-16 源码、Markdown、配置文件、补丁和无扩展名文本 | 文本，超长文件显示开头。不可识别的二进制文件显示前 4 KiB 的十六进制数据 |
| PNG、JPEG、WebP、GIF、APNG、TIFF、BMP、ICO、SVG 等 | 适应面板的静态图像。Pillow 支持的多帧图像可逐帧查看，最多 128 帧。部分格式取决于系统解码器 |
| PDF | 按页渲染，可翻页和缩放。加密文件可能无法显示 |
| DOCX、DOCM、DOTX、DOTM、ODT、PPTX、PPTM、PPSX、PPSM、POTX、POTM、ODP、EPUB | 正文、幻灯片或章节文字。不会执行宏或加载外部资源。要查看原排版请使用系统应用 |
| XLSX、XLSM、XLTX、XLTM、ODS | 每页一张工作表，最多显示前 200 行、16 列，每格最多 48 个字符。使用文件内保存的值，不计算公式 |
| CSV、TSV | 首行作为表头在每页重复，之后每页 200 条记录。引号中的换行仍属同一条记录。最多显示 16 列，每格最多 48 个字符。CSV 可识别逗号、分号或制表符 |
| LOG、SRT、VTT、LRC | 日志和字幕按文本显示，每页 300 行，保留时间码 |
| JSON、GeoJSON、TopoJSON | 缩进排版，地理数据以文本查看 |
| JSONL、NDJSON | 每页 100 条非空记录。当前页含不完整记录时显示该页原文 |
| IPYNB | 每页 20 个笔记本单元，只显示源码，不执行代码或渲染输出 |
| SQLite（DB、DB3、SQLITE、SQLITE3） | 每页一张普通表，按表名排序。仅查看独立数据库快照，跳过视图、虚拟表和生成列，二进制值只显示大小。WAL 模式或不支持的文件回退到摘要 |
| EML | 邮件头、纯文本正文和附件名称。只有 HTML 时提取文字，不打开附件、不加载外部资源 |
| PLIST | XML 或二进制属性列表，以缩进文本展示，二进制值只显示大小 |
| ZIP、JAR、APK、AAB、IPA、WHL、CBZ、VSIX、XPI、NUPKG、WAR、EAR、KMZ、TAR 及常用压缩 TAR | 每页 200 个条目的名称和大小，最多列出前 10,000 项，不解压到磁盘。单独压缩的 gzip、bzip2 和 xz 文本可查看开头 |
| MP4、WebM、MKV、MOV、AVI 等视频 | 首帧缩略图 |
| WAV、MP3、FLAC、OGG、M4A 等音频 | 开头最多 60 秒的波形 |
| TTF、TTC、OTF | 字体样张，不安装字体 |

## 依赖和限制

普通文本和二进制摘要由 Rust 读取。其他格式通过系统的 `/usr/bin/python3` 在后台解码，界面接收文本或像素。Debian / Ubuntu 可按需安装以下组件。

| 用途 | 软件包 |
| --- | --- |
| 表格、压缩包、文档文字和结构化数据 | `python3` |
| SQLite | 支持 `sqlite3.Connection.deserialize` 的 Python 3.11 或更新版本，SQLite 3.37 或更新版本 |
| 栅格图像、多帧图像和字体 | `python3-pil` |
| SVG 和系统图像加载器 | `python3-gi`、`gir1.2-gdkpixbuf-2.0`、`librsvg2-common` |
| PDF | `poppler-utils` |
| 视频和音频 | `ffmpeg` 优先使用支持定位的 `fd` 输入。旧版使用 `pipe:0` 顺序读取，需要跳转读取的文件可能无法预览 |
| 打开系统默认应用 | `xdg-utils` 及桌面文件关联 |

侧栏只读取已验证的本机普通文件，拒绝路径中的符号链接和父目录跳转。外部打开前会再次检查路径，拒绝可执行文件和桌面启动器。不会将终端中的字符串拼入 shell 命令。文件发生变化时，刷新和外部打开操作针对路径当前指向的文件。

CSV、TSV、日志、字幕和 JSON 系列数据支持 UTF-8、带字节序标记的 UTF-16，UTF-8 解码失败时尝试 GB18030。CSV、TSV、JSONL、NDJSON、日志和字幕的解析上限为 16 MiB，JSON、GeoJSON、TopoJSON、IPYNB、PLIST 和邮件为 4 MiB，SQLite 为 32 MiB，音视频为 1 GiB，其他解码文件为 64 MiB。每页输出文本上限约 192 KiB，超出时只显示该页开头。分页最多 10,000 页，图像不超过 4,194,304 像素。文档还受单个 XML 条目大小、解码时间和内存限制。超限、损坏或缺少组件时可能显示源码或错误提示。旧版二进制 Office 文件（DOC、XLS、PPT）仅提供摘要。

## 验证

在仓库根目录运行 `/usr/bin/python3 scripts/test-codex-document.py -v` 检查解码器。Rust 测试可按 `codex_document::tests` 筛选。手动验证时，用超过 400 条记录的 CSV 跳到第 3 页，确认重复表头和第 401 条记录。将文件缩短到一页后刷新，应回到第一页。依次打开多页 PDF 和损坏的压缩包，检查翻页、刷新、默认应用按钮和关闭后的终端焦点。再检查 `e`、`f` 和 HTML 预览，确认编辑和文件夹操作保持原有行为。
