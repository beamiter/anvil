# Local file preview

In **Files**, right-click a single file in the local tree and choose
**Preview file**. The sidebar reads that exact filename, including any
literal colons.

Ctrl+left-click an unambiguous Unix path, relative path such as `src/App.tsx`, or
common source filename such as `README.md` in an ordinary terminal or an
embedded terminal's host-owned primary screen. The right inspector opens to
**Local source preview**. Holding Ctrl over a detected path shows a pointer
cursor and preview tooltip; plain single-clicks remain ordinary terminal
focus/selection gestures. Confirm **Read local file** after checking which local
path the terminal reference points to. Explicit OSC 8 links keep their existing
click behavior.

Relative paths require an explicitly typed absolute local directory in the sidebar.
Click **Prepare local target** to freeze the complete path, then separately
confirm **Read local file**. No terminal-reported cwd,
remote URI, home expansion, or process cwd is used; parent components are rejected.
The directory is locked after preparation. Close and reopen the preview to select
a different directory. **Ctrl+R** can retry or reload an approved file. The first
read of a terminal reference always requires **Read local file**.

Click a line to highlight it, or press **Ctrl+G**, enter a line number and press
**Enter** or **Go**. Use `42:8` or `42：8` to reveal and highlight the eighth
character on line 42, even when the line wraps. Both numbers start at 1.
Columns count Unicode scalar values in the source. Each tab, combining mark
and escaped control counts as one. On an empty line, enter just the line number.

To highlight several lines, enter `12-16` with **Ctrl+G**. Both ends are
included. The first line becomes the starting point for Find.
A reversed range or a missing end line clears the highlight. Anvil checks
both ends again on reload.

Select text on one source line and press **Ctrl+F** to search for it. If the
selection is an indexed match, **Find** starts at that occurrence, even when
the same text appears several times on the line. **F3** then moves to the next
match. Without a selection, **Ctrl+F** keeps the current query. A selection
spanning lines or exceeding 256 characters clears the query and shows a hint.

**Find** accepts one line of up to 256 characters and matches literal text.
**Match case** is on by default. Your case and whole-word settings also apply
to selected text. The preview indexes the first 4,096 matches and adds a plus
sign to the count when more exist. **Prev** and **Next** wrap through the
matches and scroll the active occurrence into view.

While Find is open, **F3** advances and **Shift+F3** goes back.
In the search field, **Enter** and **Shift+Enter** do the same. After a
line click or a **Ctrl+G** jump, stepping starts at that line or column.
**Ctrl+Home** and **Ctrl+End** in the field jump to the first and last
indexed matches. **Alt+A** toggles case sensitivity and **Alt+W** toggles
whole words. A match that still qualifies stays active. Combining marks
belong to the word, so a whole-word search for `e` skips an `e` with a
combining accent.

**Esc** closes Find first, then the preview. During text composition, the input method handles
confirmation and cancellation first. Switching fields or reloading clears
unfinished input.

Use **Copy path** for the displayed path or **Copy text** for the full source.
Two actions follow the highlighted line, including when you step through matches.

- **Copy line** or **Alt+L** copies the full line without its line break.
  With several lines selected, **Copy lines** copies all of them, including
  the first and last lines in full. Indentation, blank lines and visible
  escapes are preserved. Internal newlines use LF. No extra newline is added.
- **Copy location** or **Alt+C** copies the absolute local path and highlighted
  line, such as `/work/src/main.rs:42`. A **Ctrl+G** jump to a specific column
  or an active **Find** match includes the source column, as in
  `/work/src/main.rs:42:8`. For a match, the column points to its first
  character. A match inside a displayed escape points to the original control.
  Closing Find, losing the match after a reload, or following a column reported
  by a terminal tool gives a line-only location.

Locations use the file actually read and preserve spaces and literal colons in
its name. Copy location is disabled for non-UTF-8 paths and paths containing
controls or hidden formatting. **Ctrl+C** still copies selected text.

Select multiple lines in either direction or jump to a range, then choose
**Copy range** or press **Alt+C** to copy `/work/src/main.rs:12-16`. The last
line counts only if the selection includes some of it. Ending at the start of
line 17 still copies through line 16. A manual selection takes priority over a
previous range. A selection within one highlighted line keeps its column.
Jumping to a new position or stepping through Find clears the old selection.

Both actions use the same line range. A manual selection in source view
also works without a highlight. Submitting an invalid
position clears the highlight. **Reload** reads the resolved filename and
keeps the previous preview available during a read or after an error. If the
new file no longer contains the selected line or column, choose a new position
before copying.
For Markdown, turn off **Rendered** to return to the source and its line actions.

Images show pixel dimensions and offer **Fit image** and preset zoom levels from
25% to 400%. At 100%, a source pixel maps to a display pixel. Drag to pan,
then use `+`, `-` or `Ctrl`+scroll to zoom around the center of the visible
region. Near an edge, the view stops at the image boundary. Press `0` to fit
the image or double-click to switch between fit and actual size.

The viewer shows bounded UTF-8 source text, including Markdown, TSX, HTML, and
SVG, without executing code. There is no shell, editor,
network fetch, or external opener. PNG/JPEG files (.png/.jpg/.jpeg,
case-insensitive) are decoded on the single background worker and displayed as
an inert RGBA texture. SVG and HTML remain plain source text, never rendered.
Other image codecs are not supported.

Reads are Linux-only and require an absolute path with no parent (`..`) or
symlink components. A fixed descriptor is checked as a regular file before a
read open. Text input is limited to 256 KiB; NUL and invalid UTF-8 are rejected, and
control/directional characters are shown as escapes. One reader may run at a
time; a stalled filesystem prevents another reader rather than creating an
unbounded queue. Closing or replacing the preview retires its result. This is
not a sandbox/root restriction or a guarantee that concurrently edited content
is an immutable snapshot.

The terminal application handles mouse input on the alternate screen and
while mouse reporting is active. Conventional VTE keeps mouse input when its
live ownership is unknown. Dragging selects text and leaves the preview closed.

Numeric `:line[:column]` and `:first-last` suffixes are tried as part of the
exact literal filename first. Use an explicit path for a range, for example
`./main.rs:12-16`. For spaces, quote the whole reference as in
`"/work/my project/main.rs:12-16"`. A filename containing a colon, question
mark or hash, or a mixed range and column, cannot supply a range fallback.
The confirmation panel discloses both candidates before reading; only a definite
path-lookup NotFound permits the displayed suffix-free fallback. Permission,
symlink, decoding, and post-open errors never fall back. The result names the
file actually read. Text fallback navigates to the requested one-based line if
present. Columns reported by terminal tools are informational because tools may
use different units. To jump to a source column, enter it with **Ctrl+G**.
Out-of-range lines are not clamped. Non-numeric
ambiguous bare colon forms and ordinary prose remain excluded.

## Image resource bounds

PNG/JPEG encoded input is limited to 4 MiB. Dimensions must be nonzero, at most
4096 pixels per edge, and at most 4,194,304 pixels before full decode. The codec
must agree on dimensions and produce exactly width × height × 4 RGBA bytes.
A 32 MiB best-effort decoder allocation limit is configured, not a strict total
memory guarantee; image/codec implementations (notably JPEG) may not enforce
all allocation limits. Conversion and GTK textures allocate additional memory.
One worker runs at a time; there is no hard CPU deadline, process RSS ceiling,
or isolated decoder sandbox. The GTK display test in
`local_preview::tests::mapped_preview_jumps_reloads_and_retires_the_page`
checks PNG loading, fit, zoom and the visible region after reload.

## Wrapped references and copying

Physical-row width and a trailing hyphen do not establish a soft wrap. Anvil
therefore reserves, but does not activate, parenthesized local references across
multiple extracted VTE rows. Whitespace is not trimmed into a different filename,
and the reserved region cannot fall back to a partial local/URL match. Exact
single-row paths containing spaces remain supported, after the same local-machine
confirmation. Explicit OSC 8 retains priority. Ordinary single-row web URLs retain the native matcher and URL safety policy.

Copy returns VTE's native selection verbatim; Anvil no longer trims or joins
hard-line fragments. VTE remains responsible for actual soft-wrap selection. The
current adapter exposes no reliable soft-wrap provenance, so hard-wrapped TUI
paths require an unambiguous single-row reference instead. Pure double-file tests
are not desktop acceptance; the GTK fixture separately checks blocked hard-line
hits, exact single-line hits, release/drag handling and native selection equality.

Cross-row parenthesized web destinations are now also reserved but blocked:
trimming `https://safe. ` plus ` example/path` would synthesize a different
authority. Full-looking rows are not soft-wrap evidence. No URL is opened or
rewritten from such ambiguous fragments; the reserved region suppresses native
regex fallback. Single-row URLs and explicit OSC 8 keep priority. Copy remains
verbatim VTE selection. A dedicated mapped VTE fixture checks the production URL
activation lookup, both blocked rows, exact copy, a single-row positive control,
and OSC 8 priority; it never launches a browser or claims physical-device coverage.

CRLF source line endings are displayed as ordinary line breaks. This only
normalizes the read-only presentation; source bytes and line numbers are unchanged.
A lone carriage return, ESC, bidi controls, the Unicode line separator (U+2028)
and the Unicode paragraph separator (U+2029) appear as visible escapes in the
preview and its copy commands. Escaping both separators keeps the text aligned
with the line numbers and makes each character available for column navigation.
