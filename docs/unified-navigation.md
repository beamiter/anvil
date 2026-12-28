# Unified navigation

Unified keeps one persistent VTE for the prompt, running output, and retained
scrollback. Its toolbar occupies its own space above the terminal. At narrow
pane widths, Find, Browse, and Live use icons with tooltips and accessible
names. The controls wrap to additional rows in narrow split panes. They
support keyboard focus. A pointer press leaves focus with its current owner
until the action runs.

## Read history and return to input

**Live** means the native VTE viewport is at the live end, allowing its original
one-row rounding tolerance. **Reading history** reports a viewport above that
end. The tooltip gives the distance in rows, and the row counts foreground
commands that finish while you read. Commandless background output does not
inflate the completed-command count. Returning to the live end clears it.

Both native adjustment value changes and range changes update this state.
The outer layout scroller has no authority over Unified history. Immediate
scroll bookkeeping is constant work; display refreshes are merged into one
pending GTK idle callback. No history search or regex compilation runs during
scroll status updates, and the old floating Block return button is replaced
by the permanent navigation row in this mode.

**Return to live** scrolls the actual VTE adjustment to its bottom, restores
terminal keyboard focus, clears the command navigation cursor, and resumes
any output held during native text selection. It does not submit or replace
the current input. Wheel scrolling, native selection, readline, and the PTY
remain under their existing owners.

## Move between commands

At Live, **Previous command** selects the newest completed foreground command.
With an explicitly selected retained record, Previous and Next move through
completed commands in terminal order. They do not wrap. Previous at the oldest
record gives a boundary notice; Next after the newest returns to live input.

Native scrolling retires that explicit command cursor. While reading history,
the next navigation request instead chooses the nearest proven command head
in the requested direction relative to the current viewport. A range-only
change does not discard the cursor. Find clears it explicitly, including when
another match lies on the same screen and VTE need not scroll.

Every jump revalidates the existing authenticated zone proof. Unavailable or
expired row authority never becomes a guessed line number. An explicit
retained record can use the existing read-only output snapshot fallback;
navigation without a provable nearby head asks you to use Browse. Multiple
commands near the bottom can share a clamped scroll position: explicit record
identity still advances between them. A retained record removed by the history
limit cannot silently retarget another command.

**Browse** opens this pane's completed-command browser. An empty query lists
commands immediately; metadata filters and text search remain available.
**Find** opens the existing text search for the clicked pane. When a command
finishes or the surface resets, an open Find is invalidated so Next/Previous
rebuild the visible query instead of retaining a dead match cursor.
This includes an earlier zero-hit query when new output adds its first match.
Unified's complete native search domain follows its viewport/history wrap
plan; it does not require the separate running-card anchor used by Block/Chat.

## Copy and keyboard controls

**Copy current command** uses only the explicitly selected retained record,
chosen by command navigation or Browse. It does not copy an inferred viewport
command, change the normal VTE text selection, paste, or execute anything.
The complete recorded command is copied with its original newlines and tabs.
Truncated command text, hidden terminal/visual controls, blank commands, and
commands over 256 KiB are refused rather than copied partially. A screen-derived
record remains screen-derived; copying does not upgrade its provenance to
shell-reported text. Output snapshots keep their existing bounded/truncated
labels and are not presented as complete output by this control.

These actions are in the command palette and may be assigned in `[keybindings]`:

| Palette action | Configuration key | Default shortcut |
| --- | --- | --- |
| Previous command | `previous_command` | None |
| Next command | `next_command` | None |
| Return to live | `return_to_live` | None |
| Copy current command | `copy_current_command` | None |
| Compare command output | `compare_command_output` | None |

Existing Find, Browse, and line-scroll bindings are unchanged. In particular,
Ctrl+Up/Down continue to scroll lines. Return and Space activate a focused
navigation button through GTK instead of being redirected into the shell.

The row hides while an alternate-screen/full-screen program owns the terminal;
its layout space returns to the VTE and the PTY grid follows the allocation.
The row returns when ordinary terminal ownership resumes. Its command
navigation, current-command copy, and Return to live actions refuse while the
full-screen program owns the pane. The existing Browse dialog can still offer
a retained read-only snapshot; unavailable row authority prevents it from
moving the full-screen terminal viewport.

## Compare repeated commands

Choose a completed command with Previous, Next, or Browse. The compare icon
and **Compare command output** palette action find the nearest earlier
retained record with the same raw recorded command text and the same known
folder. Unknown folders cannot match one another, shortened commands cannot
choose a previous run, and an evicted previous snapshot is not silently
replaced by a different run. If either output snapshot is unavailable, the
action explains why comparison is unavailable.

The read-only dialog shows both stable record IDs, local start times when
authoritative, command text, folder, exit status, and command provenance.
It lists each reliable duration and shows the difference when both are
available. For example, `2.000s → 750ms (1.250s shorter)` means the selected
command finished 1.250 seconds faster than the previous run. This line stays
in the full copied report even if the output text is identical.
Comparison runs on a bounded background worker. Removed lines use `-`, added
lines use `+`, and retained unchanged lines use a space. Capture truncation,
input bounds, coarse alignment, and report limits remain explicit. The
comparison covers retained text; it does not compare graphics or terminal
layout.

Use `F3` or `Shift+F3` to highlight the next or previous group of edits.
Press `Alt+Home` or `Alt+End` to jump to the first or last displayed group,
even when unchanged lines are folded. In the current group, red marks
deletions and green marks additions. Missing-newline notes stay uncolored.
**Copy change** (`Alt+C`) copies the highlighted group with its `-` and `+`
markers and any attached missing-newline notes. A partial, coarse or clipped
report adds a summary of the full comparison above the excerpt. This action
omits command and folder headings and unchanged lines. The output itself
can still include sensitive text.

**Copy all changes** (`Alt+A`, also labeled **Copy edits** or **Copy all**)
copies all displayed groups in report order with the same exclusions. A blank
line separates groups. A changed empty line keeps its `+` or `-` marker. Limit
notes appear once above the edits. Folding and navigation leave this copy
unchanged. Both edit buttons are disabled when the report shows no edits.

The arrow beside **Copy all changes** offers two scopes. **Current change**
follows the highlighted group as you navigate with `F3` or `Shift+F3`.
**All changes** always covers the whole displayed report. Folding and
manual text selections leave both scopes unchanged.

| Scope | Option | Shortcut | Copied lines |
| --- | --- | --- | --- |
| Current change | **Copy additions** | `Alt+Right` | Added lines in the active group |
| Current change | **Copy removals** | `Alt+Left` | Removed lines in the active group |
| All changes | **Copy added lines** | `Alt+=` or `Alt++` | All lines prefixed with `+` |
| All changes | **Copy removed lines** | `Alt+-` | All lines prefixed with `-` |

The numeric keypad plus and minus keys also work with Alt. Each option
strips exactly one prefix. A displayed `+++flag` becomes `++flag`.
Lines stay in report order with no separators between groups. Blank lines
and displayed escapes are preserved. A missing final newline stays missing,
and its annotation is omitted. A limit notice precedes partial content.
An unavailable option leaves the clipboard intact.

Use **Wrap long lines** or `Alt+W` to fit wide lines to the comparison window.
This works in both the full and folded views. Your selection stays in place,
and copying uses the original line breaks. Press `Alt+W` again to turn wrapping off.

For long output, use **Fold unchanged lines** or `Alt+F` to keep the first
and last three lines of each long unchanged section. A marker shows the
number of lines hidden. The full view is the default. Press `Alt+F` again
to include all displayed context before copying.

The active change stays the same in both views. For example, select an
error on an added line, fold the context and press `Ctrl+C` to copy that
same error. Selections keep their direction. If any selected text would
be hidden or a selected fold marker would disappear, the selection clears.

**Copy displayed comparison** (**Copy report** in compact windows) includes
the visible report with metadata, limit notes and any fold markers. Copying
leaves the text selection intact and does not insert text or run a command.

The same palette action compares exactly two explicitly selected finished
cards in Block/Chat. Their Review dialog also provides **Compare selected
output**; the pair stays in terminal order even when its numeric IDs are not
sorted. Missing selected IDs refuse the complete operation.

## Focused validation

`block_view::unified_navigation::tests` covers range-only geometry changes,
invalid geometry, viewport-direction selection, clamped-position ties,
identity retirement, boundary behavior, and complete command copy admission.
The display regression
`block_view::tests::unified_navigation_preserves_native_ownership_and_follows_live`
uses the real Unified constructor, GTK widgets, VTE scrollback, and a
nonexecuting PTY recorder. It covers native selection, external focus, Find
completion invalidation, foreground unread counting, wide/narrow allocations,
the kernel PTY size, alternate-screen transitions, and closed-pane ownership.
It is included in `scripts/test-gtk-display.sh`. Set
`ANVIL_UNIFIED_SCREENSHOT_DIR` when running that test to export its wide and
narrow native window snapshots.
