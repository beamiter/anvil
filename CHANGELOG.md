# Changelog

All notable changes to anvil are documented here. The project follows semantic
versioning for tagged releases while it remains experimental.

## Unreleased

- In an output comparison, press `Alt+Right` to copy the additions in the
  current change or `Alt+Left` to copy its removals. The arrow beside
  **Copy all changes** offers both the current change and all changes.
- Reduce allocations when folding long comparisons with many unchanged
  sections, including reports near the display limit.

- Keep edits made while cross-block search switches between a dialog and
  a bottom sheet. Pressing `Ctrl+A` and typing during a resize now replaces
  the full query without moving the caret back.
- Keep selected text and its direction when folding or expanding an output
  comparison. Selections that cross hidden lines or a fold marker clear.
- Give commands more room in narrow Block panes by stacking the status
  and elapsed time. Hover over a shortened workspace subtitle to read it.
- Prepare added and removed lines in a single pass over the indexed changes.

- Copy just the added or removed lines across an output comparison with
  `Alt+=` or `Alt+-`, or use the arrow beside **Copy all changes**. The
  copied lines keep their original order and omit the diff markers.

- Jump to the first or last displayed change with `Alt+Home` or `Alt+End`
  in output comparisons. The active change highlights removals in red and
  additions in green. Copying all changes skips unchanged text directly.
- Preserve selections made with `Ctrl+A` or `Shift+Left` while cross-block
  search opens. Resizing the search window on X11 now keeps the primary
  selection available, including when another application owns it.

- Choose **Compare** (`Alt+R`) in cross-block search to compare a result
  with the previous run of the same command in the same folder. Use **Set
  baseline** (`Alt+B`) to compare two different blocks across searches
  and filters. The baseline clears when you reset or close search.
- Keep the query and its selection when search opens in a narrow window,
  switches between a dialog and a bottom sheet, or returns from a comparison.
- Read only the requested output snapshots when comparing Unified runs.
  Folding long stretches of unchanged output now keeps a fixed number of
  line offsets.
- Use **One per block** (`Alt+I`) in cross-block search to keep one
  verbose run from filling the 500-row list. Combine it with **Newest
  first** (`Alt+N`) to start with the latest runs. Copied lines and
  reviewed blocks follow the displayed order.
- Long directory badges now leave space for matching text in narrow
  search windows. Hover over a shortened badge to read it in full.
- Editing the command palette cancels queued Enter presses and row
  clicks from the previous query. You can still type and immediately
  press Enter to accept the current result.
- Choose **Export results** (`Alt+E`) in cross-block search to review
  the distinct blocks behind up to 500 displayed rows. Choose JSON or
  Markdown and review the full context or just command summaries.
- Resuming a search now skips earlier records without looking up their
  output snapshots or copying the bookmark set on each scan.
- Filter each retained run by working directory with **Folder** (`Alt+P`)
  in cross-block search. In session export, choose **Working directory**
  and optionally add exit codes and a duration range. The folder query
  stays out of the report metadata.
- Skip repeated history scans for bookmark diagnostics while search is
  running or already has matches. Matching lines from the same command
  share their directory text within each scan slice.
- Copy full matching lines from cross-block search with `Alt+M`. The copy
  includes up to 500 displayed results and 64 KiB in total.
- Press `Alt+L` in Quick Select to collect unique source positions across
  compiler formats, or in source preview to copy complete lines.
- Filter cross-block search by elapsed time with `Alt+D`. Use `2s` for a
  minimum or `500ms..2s` for a range. **Command duration** in session export
  uses the same bounds and skips records without reliable foreground timing.
- Find commands by their latest saved working directory with `@cwd:project`
  or `@目录：“my project” =cargo test`. Combine the directory with an exit
  code in either order, as in `@cwd:project exit:101 cargo`.
- Choose **Exit codes and duration** to export all attempts matching both
  filters. Command summaries omit the filter values.
- Select multiple lines in a local preview or jump to `12-16` with `Ctrl+G`.
  Copy the location with `Alt+C` and reopen it from terminal output after
  confirming the local path. Literal filenames still take precedence.
- Find `src/lib.rs:12-16` in Quick Select with `line:14`. Keep the range with
  `Enter` or strip it with **Copy paths**.
- In command output comparisons, press `Alt+A` to copy all displayed changes
  without report headings or unchanged lines. Keep limit notices and missing
  newline markers in the copied text.
- Search saved history with `@exit:1,101,126-127` or `@退出码：1、101、126-127`.
  Cross-block search and session export accept the same lists and inclusive ranges.
- In Quick Select, use `path:src/* -path:src/generated/*` to restrict matches
  to local files. Combine it with name, extension and position filters.
- Fold long sections of unchanged command output with `Alt+F`. The comparison
  keeps your current change and copies the displayed context.
- In source preview Find, use `Alt+A` for case, `Alt+W` for whole words and
  `Ctrl+Home` / `Ctrl+End` for the first and last indexed matches. Stepping
  follows line and column jumps, and whole-word matches respect combining marks.
- Select a single Block or Chat card and choose **Compare previous run** in
  Review. Anvil matches the previous command by text and working directory.
  Comparisons show the difference in runtime when both timings are reliable.
- Fixed keyboard selection in Block and Chat. With a card selected, you can
  extend the range with `Shift+Up` and open Review with `Enter` without
  sending those keystrokes to the shell.
- Filter history by the latest saved exit code with `@exit:101 cargo` or
  `@退出码：101 =cargo test`. Use **Exit** in cross-block search or **Exit
  codes** in session export to include every retained attempt.
- Copy a complete redacted JSON or Markdown session report with `Alt+C`
  without saving a file. Redaction now covers URLs with embedded logins.
- In cross-block search, **Copy match** copies the full line behind a result,
  including text omitted from its preview. Search now waits for a complete
  scan before enabling copy and keeps the selected match across history rotation.
- In a source preview, `Alt+C` copies the location with the source column
  when you jump to a column or select a Find match.
- Use `Alt+Enter` in Quick Select to copy unique parent directories.
  File and directory copies skip ambiguous URL login information. Compact
  controls now fit the 250 px minimum with DejaVu Sans.
- Choose **Command summary only** in JSON or Markdown session exports to
  review commands and exit statuses without terminal output, directory fields,
  prompts or timing. Redaction stays on by default.
- Select text in a source preview and press `Ctrl+F` to find it. `F3`
  continues from the selected occurrence when it matches the search options.
- Filter Quick Select URLs by scheme with `scheme:https,ssh` or `协议：https、ssh`.
- In cross-block search, use `Ctrl+Home` and `Ctrl+End` for the first and last
  results. Plain `Home` and `End` now edit a nonempty query.
- Cross-block search accepts typing as the dialog opens. The next shortcut
  press can close or reopen it, including after a shortcut change. Closing a
  search or output snapshot releases its resources even if the host exits.
- Keyboard and accessibility activation now apply search filters, reset
  searches and cancel export previews immediately.
- Quick Select and the command palette block actions on overlong filters
  so a clipped paste cannot silently change which results are selected.
- Keyboard activation copies the current output change, preview line or
  Quick Select result even if you immediately move to the next one.
- Image previews keep the visible region centered when you zoom after panning.
- In **Compare command output**, press `Alt+C` to copy just the current
  change, including missing-newline and comparison limit notices.
- Use `Ctrl+Alt+Enter` in Quick Select to copy unique hostnames and IPs
  without URL credentials, paths or ports.
- Enter `42:7` or `42：7` after `Ctrl+G` in a source preview to jump to
  a specific character. Plain line numbers still work.
- Search failed history for case-sensitive command text with `@!=cargo test`.
  Closing the palette now cancels queued Return and row activation events.
- Local source previews now require **Read local file** before `Ctrl+R`
  can reload a terminal reference. Search and line navigation leave
  uncommitted input to the input method, and reload clears stale candidates.
- Choose **Bookmarked blocks** to export the current pane’s starred records
  in session order. Overlong block ID lists and timestamps now stop preview
  preparation so a truncated paste cannot change the exported range.
- Copy a selected palette history command with `Ctrl+Shift+C` without
  inserting it into the terminal. The clipboard receives the full command,
  even if the displayed row is shortened. If the default shortcut is
  disabled or reassigned, choose **Copy command**.
- Quick dismissal of the command palette now returns focus to the
  workspace on libadwaita 1.5, including when the dialog is reused.
- Filter Quick Select addresses and URLs by host with `host:example.org`,
  `主机：*.example.org` or `-host:test.example.org`. Combine with `port:443`
  for endpoints with an explicit port.
- Type `@!` or `@!cargo` in the palette to find commands whose latest saved
  run failed. Choose **Failed commands** in session export to review repeated
  failures in the current pane.
- Disabling command history or switching files clears stale palette results.
  Pending chat questions cannot gain access to a new history file or another
  chat's recent commands when authorization arrives.
- Filter Quick Select addresses and URLs by explicit port with `port:443`,
  `端口：3000-3100` or `-port:3001`.
- Quick Select closes after an immediate copy on libadwaita 1.5, even when
  the opening animation has just started.
- Use **Copy location** in a local source preview to copy the highlighted
  line's absolute path and line number.
- Press `Enter` in Filter Tabs to focus the sole match for a nonempty query.
  In compact windows, `Esc` dismisses the drawer from the filter.
- Filter loaded Files rows by relative path with `path:src/main.rs` or
  `路径：资料/说明`. Plain queries still search filenames.
- Use `F3` and `Shift+F3` to navigate highlighted changes in **Compare
  command output** without losing your text selection.
- `--doctor` warns about unsafe history files, lock files and invalid
  history paths. Support diagnostics omit shell paths and loader warnings.
- Copy a distinct list of file paths from Quick Select with
  `Ctrl+Shift+Enter`. The list drops recognized line and column numbers.
- Select cross-block results with `F3` and `Shift+F3` while typing in the
  search field. Press `Enter` to jump to the selection.
- Prepare command history in the background and share command strings
  across palette rows. Literal matches show context even on long lines.
- Keep Live preview watching previously loaded local files during a
  same-page reload so it can recover when a build replaces them.
- Type `@=git status` in the command palette to find an exact, case-sensitive
  phrase in history commands. Select a result to insert it for editing.
- Filter Quick Select by explicit column numbers with `col:3` or `列号：2-8`.
  Combine line and column ranges to narrow down compiler diagnostics.
- Zoom local HTML previews from 30% to 300% using the title bar or keyboard.
  Click the percentage to reset to 100%. Live reload keeps the zoom level.
- Find text in local Codex HTML previews with `Ctrl+F`. Use `F3` or
  `Shift+F3` to move between matches. Saving updates the count without
  jumping back to the first result.
- In Quick Select, combine `dir:src` or `目录：src` with other filters.
  Use `dir:src ext:rs -dir:generated` to skip generated Rust files.
- Reuse match positions when navigating completed commands and output
  in Find. Clicking a navigation button during composition returns focus
  to the input method.
- Keep the command palette open while choosing an input method candidate.
  Ignore clicks on results removed by a pending filter. Only copy full
  history commands into rows that make the result list.

- Keep the selected Quick Select row visible after filtering or resizing.
  While text is being composed, pause copy and refresh actions.
- Retry timed-out Find scans of completed commands when navigating past
  the known results.
  Closing Find clears unfinished input-method text.
- Use `source:grid` or `source:history` to separate displayed values from older output.
- Press `F5` in Quick Select to refresh the current pane and keep the filter.
- Copy locations such as `src/lib.rs:8:2` from search results that include matching code.
- Filter Quick Select by source line or range with `line:8` or `行号：12-20`.
  Scanning skips ordinary log words and avoids rechecking duplicate values.
- Quick Select recognizes Windows compiler diagnostics and keeps line
  and column numbers when copying a filtered filename.
- Speed up repeated short ASCII whole-word matches across command blocks.
- Copy filtered Quick Select values as a JSON array with `Shift+Enter`
  or **Copy JSON**. Plain-text copying keeps its existing shortcuts.
- Find whole words next to superscripts and fractions without skipping an
  overlapping match or a longer regex alternative in cross-block search.
- Match complete filenames in Quick Select with `name:main.rs` or
  `文件名：*.pdf`. Copying still preserves the original location.
- Keep looking for whole words in cross-block search when an earlier
  partial match would hide a valid match or a longer regex alternative.
- Find commands with Chinese phrases such as `跨块搜索` and `左右分屏` in
  the command palette.
- Paint scattered Find highlights in batches so you can keep navigating
  while large result sets finish drawing. Changing the query cancels pending work.
- Filter Quick Select by file extension with `ext:rs,md` or `后缀：rs、md`.
  Paths and URLs keep their original spelling when copied.
- Cross-block search paints adjacent hits together. Each hit still has its
  own jump target, even beyond the highlight limit.

- Quick Select preserves spaces in paths enclosed by Chinese quotes. Use
  `type:path "monthly report"` to match the words together in a filename.

- In Find and cross-block search, confirming an input method candidate
  no longer navigates old results. Escape cancels composition without
  closing search.

- Quick Select keeps paths intact after Markdown links on long lines. Use
  `类型：路径，网址` to include paths and URLs or `-type:hash,uuid` to exclude
  IDs. Navigation keys stay with the input method during composition.

- Skip repeated Codex activity summaries and link scans while the Chat
  transcript and visible rows stay unchanged. Draft edits, approval prompts,
  viewport changes and raw-terminal toggles still refresh the overlay.

- In the native Vim editor, coast after a Wayland touchpad flick, keep drag
  selection on the displayed rows and follow the preedit caret for Chinese
  input. Cursor strokes respect fractional scaling and the Normal mode block
  follows wide glyphs during keyboard navigation.

- Validate packaging compiler metadata before staging; record unavailable tools
  explicitly and clarify that BUILDINFO is not prebuilt binary provenance.

- Preserve newer local drafts when duplicate conversation-open replies arrive;
  reconcile peer edits and protect active submissions instead of replacing them.

- Reset older-message pagination when its displayed cache is evicted, allowing
  those pages to be loaded again without accepting stale pending replies.

- Preserve selected context materials and evidence in a bounded FIFO while loading;
  report overflow, retain queued items when full, and cancel them on navigation.

- Late new-chat replies preserve newer navigation, and deferred block-context
  messages target the exact created chat even when multiple creations finish
  together. Creation failures no longer clear unrelated pending submissions.

- Delayed chat open and reload replies now refresh cached data without
  overriding a newer conversation selection or reopening a retired view.

- Imported API conversations can retry binding after a full command queue
  instead of remaining indefinitely marked as syncing.

- Catalog refresh now indexes incoming identities across pages instead of
  rescanning prior rows, avoiding quadratic UI-thread work in large workspaces
  while preserving row order and duplicate-update behavior.

- Dependency queue rendering now indexes known task identities once per update
  instead of repeatedly scanning the catalog, reducing UI-thread work for large
  workspaces without changing which tasks can be selected as dependencies.

### Added

- The Block canvas now matches Forge's developer Block: cards show the same
  hover, focus and selection layers, compact 16/12px headers with a 20px
  status badge, a flat More control, and a 16px margin around the prompt in
  both the dock and the running card. The card menu is a 264px navy layer in
  regular chrome text, and range review is a compact pill (Esc clears it).
- The Inspector overview uses Forge's full-width action buttons and wording
  ("Open AI assistant", "Saved agent sessions", "next action", "Other tasks"),
  the canvas header reads "Workspace / <tab>" over "<mode> session · Local",
  the Files tree uses the 11px chrome size, and the Live counter says
  "1 command".

- The Block workspace's bottom input now always reserves three full lines of
  text while idle instead of collapsing to the prompt's one or two rows. It
  still grows for multiline commands, completion menus and anything else the
  shell draws, and shrinks only when the pane itself is shorter than three
  rows. Chat's one-row composer is unchanged.

- Soft-wrapped lines are painted natively in the Vim9 editor instead of
  switching the buffer to the compatibility view: continuation rows,
  `showbreak`, `breakindent` and `smoothscroll` partial lines keep Vim's exact
  layout, and touchpad or wheel scrolling moves one wrapped row at a time
  (shared core render protocol 9).
- Closed Vim folds are painted natively in the Vim9 editor instead of
  switching the buffer to the compatibility view: fold text and its filler use
  Vim's `Folded` colors, rows below keep Vim's positions, and touchpad or wheel
  scrolling moves across a fold as one smooth row. Clicks in a folded split
  use Vim's own mouse handling (shared core render protocol 8).

- Failed and waiting task rows show a bounded reason preview without requiring
  selection; validation failure details take priority when available.

- Task cards can return to an existing Agent terminal or validation output,
  including a pane in another tab, without creating another session.

- Task filter summaries distinguish visible tasks from search matches. Clear
  filters or reveal the hidden selected task without changing its identity.
  Enter in task search opens the first matching task through ordinary selection.
  Each status filter shows its count for the current search.

- Finished Block cards separate wrapping folder/branch/time metadata from their
  status and primary copy/insert controls. A named **More output actions** menu
  keeps filtering, output-edge navigation and expansion available in narrow panes.
- Keyboard focus and an open output menu keep Block actions visible after the
  pointer leaves. Fold controls preserve terminal focus, expose expanded state
  to assistive technology, and summarize image-only and mixed output accurately.
  Empty text output disables copy/filter controls instead of offering no-op actions.


- **Grouped Block delete is a real document operation.** Selecting cards and
  pressing `Delete`, or using `Delete Block` / `Delete N Blocks` on the card
  menu, now persists immediately, clears find, updates the viewport, and
  raises a pane-bound Undo toast. Recovery reopens the original gaps rather
  than stacking the cards at the top. A running program still owns Delete;
  the previous in-menu removal could neither undo nor survive a crash without
  resurrecting the cards.

- **Notebooks no longer pretend Python (and other non-shell) fences can run.**
  Those cells keep Copy and drop the dead Run/Stop buttons. The viewer states
  it is read-only and offers **Open in Editor** so changing a cell happens in
  a real editor rather than a dialog that cannot save.

- **Double-click URL/email selection drops trailing sentence punctuation.**
  `https://example.com.` used to select the period too, so a paste included
  punctuation the opener would refuse. Ports in the authority stay (`:8443`).

- **Inexact VTE find counts explain themselves.** The bar already marked a
  bounded or cross-engine total as `3 of 200+` (and `?` when the ordinal
  walked off that range), but the tooltip repeated the same short text, so
  hover looked like a precise index with a plus sign. The tooltip and
  accessible description now say the total is a snapshot/engine estimate.

- **Notebook files in the sidebar can still be dropped onto the prompt.**
  Left-click opens the viewer, which made the quoted path unreachable.
  Right-click now offers Insert Path in Terminal and Open Notebook, and
  `.jtnb.md` is recognised without regard to ASCII case.

- **Delete selected blocks is in the command palette.** Delete stays
  selection-owned and unbound by default so a running program keeps the
  key. Searching the palette or setting `delete_selected_blocks` in
  `[keybindings]` reaches the same undoable removal; an empty selection
  says so instead of doing nothing.

- **Move tab left/right says when the tab is already at that edge.**
  Nudging the first tab further left (or the last tab further right) used
  to do nothing. It now says the tab is already at that end.

- **Move tab left/right says when there is only one tab.** Reordering a
  lone tab used to do nothing. It now toasts that two tabs are needed.

- **Previous/next tab says when no tabs exist.** Ctrl+PageUp/PageDown on
  an empty window used to do nothing. They now toast that there are no
  tabs to switch to, matching Ctrl+1…9.

- **Scroll shortcuts say when no terminal is open.** Scroll up/down with
  an empty window used to do nothing. They now toast that there is no
  active terminal pane.

- **Tab number shortcuts say when no tabs exist.** Ctrl+1…9 with an empty
  window used to do nothing. They now toast that there are no tabs to
  switch to.

- **Shell Agent says when no pane is open.** Starting the Agent with no
  tab used to only reset the toolbar toggle. It now toasts that there is
  no active terminal pane, same as other pane-bound actions.

- **Reinput selected commands on a live VTE pane explains itself.**
  Ctrl+Shift+I still reached classic VTE and inserted nothing. It now
  says the feature needs Block mode.

- **Selecting or deleting blocks on a live VTE pane explains itself.**
  Select-all and delete-selected still reached classic VTE and changed
  nothing. They now say the feature needs Block mode.

- **Clearing finished blocks on a live VTE pane explains itself.** Clear
  and undo-clear still reached classic VTE and changed nothing. They now
  say the feature needs Block mode.

- **Block filters on a live VTE pane explain themselves.** Failed, slow,
  and bookmarked filters plus clear-filter still reached classic VTE and
  changed nothing. They now say the feature needs Block mode.

- **Pinned and failed-block jumps on a live VTE pane explain themselves.**
  Previous/next bookmark and failure shortcuts still reached classic VTE
  and moved nowhere. They now say the feature needs Block mode.

- **Block folding on a live VTE pane explains itself.** Collapse, expand,
  and toggle still reached classic VTE and changed nothing. They now say
  the feature needs Block mode.

- **Session export on a live VTE pane explains itself.** Markdown/JSON
  export still reached classic VTE and wrote nothing. It now says the
  feature needs Block mode.

- **Cross-block search on a live VTE pane explains itself.** The shortcut
  still reached the classic terminal because it shares the term-view
  path, then did nothing. It now says the feature needs Block mode.

- **Ask AI about selected block says when nothing is selected.**
  Ctrl+Shift+Q from the live prompt or an empty pane used to do nothing.
  It now toasts to select a finished block first.

- **Double-click selects byte sizes.** `512Mi`, `1GiB`, and `1.5GB`
  keep the binary or SI suffix instead of stopping at the number.

- **Double-click selects durations with units.** `12ms`, `1.5s`, and
  `100ns` keep the unit. Bare `m`/`h` are left alone so “1 more” is
  unchanged.

- **Double-click selects percentages.** `80%` and `12.5%` keep the
  percent sign instead of stopping at the number.

- **Double-click selects semantic versions.** `v1.2.3`, `1.2.3-rc.1`, and
  `1.2.3+meta.4` stay one token. IPv4 with four octets still matches first.

- **Double-click selects ISO-8601 timestamps.** `2026-10-04`,
  `2026-10-04T10:59:48Z`, a space-separated datetime, and `+08:00`
  offsets stay one token instead of splitting on `-` and `:`.

- **Double-click selects MAC addresses.** IEEE colon and hyphen forms
  (`aa:bb:cc:dd:ee:ff`, `00-1A-2B-3C-4D-5E`) are one token. IPv6 with
  `::` still matches first.

- **Double-click selects IPv6 addresses.** `::1`, compressed forms like
  `2001:db8::1`, the 8-hextet spelling, and `[::1]:8080` stay one token.
  `file:line` locations with two colons are unchanged.

- **Double-click selects container image tags.** `nginx:1.27-alpine`
  used to stop at `nginx:1` because that looked like `file:line`. Line
  numbers now refuse a following `.digit`; `name:tag` stays whole.

- **Double-click selects a UUID as one token.** The first 8 hex digits
  used to match as a git SHA because `-` is a word boundary. Canonical
  `8-4-4-4-12` UUIDs now stay whole.

- **Double-click selects shell variables.** `$HOME` used to select `HOME`
  without the dollar. `$NAME`, `${NAME}`, and `$1` are one token, even
  before a following `/bin`.

- **Double-click selects CSS hex colors.** `#ff00aa` used to select
  `ff00aa` without the hash. A `#` plus 3–8 hex digits is now one token.

- **Close marked tabs says when none are marked.** Marking is how anvil
  multi-selects tabs. The command did nothing on an empty set; it now
  asks the user to mark tabs first.

- **Collapse and expand explain an empty document.** Fold-all already
  toasted a count; zero changes and Toggle fold did nothing. They now
  say there is nothing to collapse, expand, or fold.

- **Double-click `key=value` drops trailing sentence punctuation.**
  `FOO=bar,` used to copy the comma because the assignment regex only
  stops at whitespace. It now trims `. , ; ! ?` like paths.

- **Double-click paths drop trailing sentence punctuation.** `src/main.rs.`
  used to copy the period because `.` is legal in a filename. Paths and
  `file:line` now trim `. , ; ! ?` the way URLs already did; `:12:3`
  stays.

- **Reinput selected commands explains a refusal.** Card Enter already
  flashed why a recall was unsafe; Ctrl+Shift+I and the palette stayed
  silent. Empty selection, fullscreen, a busy prompt, or multiline
  recall without bracketed paste now toast.

- **Jumping to a failed, slow, or pinned block says when none exist.**
  Failed and slow navigation already knew there was no match; pinned
  jumps did nothing. All three now toast `No matching block.`

- **Font zoom shows the current size.** Opacity already had an in-place
  percent toast; Ctrl+= / Ctrl+- / Ctrl+0 and Ctrl+wheel changed the
  scale silently. Repeat steps update one `Font: N%` toast. The settings
  slider does not toast.

- **Move pane to new tab explains why it cannot run.** A single-pane tab,
  a zoomed split, or a split still launching used to ignore Ctrl+Shift+!.
  The toast matches swap/equalize/zoom.

- **Copy with nothing selected says so.** The context menu already greys out
  Copy, but Ctrl+Shift+C still ran. VTE and Block now toast instead of
  looking like a broken clipboard. An oversized selection still uses the
  existing Copy failed dialog.

- **Swap, equalize, and zoom explain a single-pane tab.** The palette listed
  them, but a tab with one pane (or a split still launching) did nothing.
  Each action now says why it cannot run.

- **Parenthesized and quoted URLs stay clickable.** Ctrl+click and hover
  took the whole whitespace token, so `(https://example.com)` failed the
  opener and was not underlined. Wrapping `([{<"'` and dangling sentence
  punctuation (including `:`) are clipped first; a port like `:8443` is
  kept. Double-click uses the same trailing trim, so copying
  `https://example.com:` no longer includes the colon.

- **The find bar can match case.** Find was always case-insensitive, even
  though the cross-block palette already had `Aa`. The same toggle now
  drives live VTE search, the block highlighter, and the match counter.
  Off by default, so existing `/pattern/` workflows are unchanged.

- **The find bar shows when a query is a regular expression.** `/pattern/`
  already switched engines, but the only hint was the placeholder. A
  `regex` badge now appears for a non-empty slash-wrapped pattern.

- **Task terminals that fail to launch update the task model by role.** A
  validation PTY that never crossed exec is recorded as a cancelled validation
  attempt rather than an inconclusive child exit, so the Tasks panel can schedule
  the next attempt without treating the spawn as a mysterious disconnect. Agent
  task terminals still record a failed launch with no exit status so the
  existing terminal-retry path remains available.

- **A workflow is findable by its tags.** The palette matched a workflow's name
  and its description/command sublabel, and rendered its tags into the
  right-hand hint, which never took part in matching — so the one field an
  author writes specifically to make a workflow findable was the one field
  `:deploy` could not search. forge, ember and frost all match tags. Entries now
  carry a `search_extra` slot that is searched but not labelled, scoring at the
  same half weight as the sublabel so a workflow *named* for the query still
  outranks one merely tagged with it. Deliberately not the `right` field
  itself: for an action that field is the keybinding, and searching it would
  make `ctrl` return every bound action in the palette.
- **A failed block whose exit code is `128 + n` names the signal.** `exit:137`
  alone sends a user hunting through output that was never written; `exit:137
  SIGKILL` points at the OOM killer. Both block backends and the cross-block
  search result row share one helper, so a record cannot read two different ways
  depending on which surface is showing it, and the Block card carries a tooltip
  explaining the `128 + signal number` convention. ember, forge and frost
  already did this; anvil showed the bare number.
- A finished block's recorded start time is the shell's own `started_at_ms` when
  jsh sent one, instead of the moment this process parsed the start mark — one
  GTK dispatch later. The local `SystemTime` remains the fallback and remains
  the basis of the duration fallback, so a remote shell's clock is never
  subtracted from this machine's.

- Session restore now rejects duplicate JSON object members recursively before
  interpreting envelope, saved-session, or pane-layout data, including escaped
  spellings of the same key and duplicate members inside future extension
  objects. Restore inputs remain byte-budgeted and malformed snapshots fail
  closed, and serde_json's private RawValue sentinel is reserved so feature
  unification cannot reopen unchecked JSON. The shared boundary is pinned to
  `jterm_core` `21437ba` (and its transitive `jagent` `a462ec8`).
- A fresh, empty Block pane now shows one accessible orientation card explaining
  reusable completed cards, header selection, right-click actions, and
  `Ctrl+Shift+G` search. The first accepted human input, completion, or restored
  history retires it permanently, so it cannot linger over a long first command.
  The card is a non-targetable, non-measuring overlay: it consumes no live PTY
  rows, does not compete for shell-integration/AI notice ownership, and never
  appears in Unified or conventional VTE panes. It suspends during alternate-
  screen ownership and returns afterward, so it cannot cover the first TUI.
- Finished Block cards now keep their selection keyboard contract even after a
  snapshot VTE or header control takes focus. The active edge shows a dynamic
  hint in the header's existing spacer slack: multi-card selections advertise
  recall only, background/empty cards advertise only cancel, and a lone safe
  command advertises `Ctrl+Enter` re-run. Direct re-run inserts the command
  without Enter, waits for an exact stable VTE render, and only then sends CR;
  it fails closed unless the prompt is settled,
  visibly empty, untouched, foreground-owned, and free of pending Agent or
  reviewed submissions; every refusal consumes the chord, rings, and briefly
  displays its visible reason so it cannot fall through to an accidental VTE
  Enter. Plain Enter is likewise selection-owned: busy/dirty/unsafe recalls show
  their reason and ring instead of submitting unrelated prompt text,
  and selected multiline text is refused when missing bracketed paste would
  silently keep only its first line. Hints no longer claim static prompt
  readiness: they show the selected-card count and distinguish recall from
  recall all.
  The hint's natural-width cap follows its real longest row, so `Esc cancel`
  remains visible when the header still has spacer room.
  Focused header controls retain GTK Return/Space activation; Ctrl+Enter remains
  the deliberate Block chord. Alternate-screen ownership suppresses selection
  navigation as well as clearing the existing selection, so no hidden selection
  can surface after a TUI exits. Every history-recall surface, including header
  and context actions, shares the verified empty-prompt guard and cannot replace
  a dirty edit. Faded card action strips are also insensitive and non-targetable,
  preventing Tab or stale focus from activating an invisible control. Delete is
  intentionally not advertised until a grouped
  removal plus undo transaction exists.
- Visible text selection now outranks whole-card selection when copying: a
  highlighted range in one command/output/live VTE or across several VTEs is
  aggregated in document order before Block-card fallback. Oversized text is
  rejected atomically with visible feedback instead of silently copying a card
  or partial range. Repeated selection refusals also refresh one generation-owned
  status lifetime, so older timers cannot hide or resurrect stale messages.
  Every header, menu, and selection recall also refuses multiline history when
  missing bracketed paste would reduce it to a misleading first-line prefix.
- The cross-block search palette (`Ctrl+Shift+G`) gained **Failed** and **Slow**
  toggles and an outcome column. The two predicates already existed with no
  surface that could reach them, so "which failing build took over a second" was
  unanswerable with the data sitting right there; and every row looked alike, so
  telling the failing `cargo build` from the passing ones meant visiting each.
  Rows now carry `exit:1 · 2.4s · …/anvil`, coloured by outcome. Holding Down
  also keeps the selection on screen: GTK scrolls to follow focus, and focus
  belongs to the search entry here, so the list is scrolled directly instead —
  the selection used to walk off the bottom and Enter jumped somewhere the user
  could not see. The three surfaces that mean "slow" now share one threshold
  constant rather than three literals, two of which disagreed.
- A card's output folds and unfolds from the keyboard (`Alt+Shift+O`, selected
  or most recent block) and from its right-click menu, not only from the
  chevron. A 400-line `cargo build` was mouse-only to collapse.
- The block right-click menu can copy a block's working directory, or insert a
  correctly quoted `cd` for it at the prompt (inserted, never run, under the
  same clean-prompt gate as the other recalls). The cwd chip's tooltip carries
  the full path the chip shortens, and both Markdown exports carry a
  `**Directory:**` line — a pasted block that does not say where it ran is not
  reproducible.
- Block mode tells you when the shell is not reporting command boundaries.
  Without OSC 133 there are no blocks at all — no cards, no exit codes, no
  durations — while the terminal otherwise works perfectly, which is the worst
  way for a feature to be missing: nothing looks broken, so nobody goes looking
  for the cause. A pane that reaches the raw fallback with a bash, zsh, fish or
  pwsh shell now docks a dismissible card naming that shell's rc file and the
  one line that fixes it, with a Copy button. It retires itself the moment marks
  appear, including from a `source` typed minutes later. Nothing is said for a
  shell there is no honest advice for: `jsh` carries the marks itself, an `ssh`
  or `docker` pane is someone else's shell, a `-c` pane runs one command and
  exits, and behind a wrapper the rc file cannot be named.
- The card right-click menu offers **Copy Selection** when text is selected, and
  opening it no longer leaves two selection models painted at once. The menu
  reads the text selection before it activates the card selection that repaints
  over it, then clears the text selection — so the Ctrl+Shift+C that follows
  copies what the screen now shows is selected instead of silently disagreeing
  with it.
- Right-click on the block-mode canvas opens a menu with Copy, Paste and Select
  All Blocks. Block mode was the one backend where that button did nothing: the
  live cell is a display-only VTE with no child PTY, so VTE's own menu never
  applied to it, and the per-card menu covers only the cards. The card menu
  still wins inside a card, and a full-screen program keeps the button — the
  menu does not open over `htop`. Clear Blocks is deliberately absent: the
  toast that carries its Undo is emitted around the message, not by the view,
  so a menu entry would be a silent destructive action.
- A running-command pill at the live edge: after two seconds, a chip appears at
  the top right of the pane with a ticking elapsed time, the command in its
  tooltip, and a stop button. The sticky running header only exists once the
  user has scrolled away from the prompt, so at the live edge — where most
  commands are actually watched — a command that printed nothing looked exactly
  like a hung shell. Ctrl+C always worked; what was missing was the readout and
  something to aim at. The two are never on screen together and share one
  elapsed formatter, so the same command cannot be shown two different ages
  depending on where the viewport is. Short commands never flash one.
- The clear-blocks toast carries an **Undo** button. Recovery existed but was
  only reachable by name, through the palette, which is not where anyone looks
  in the second after an accidental `Ctrl+Shift+K`. The button is bound to the
  pane that raised it, not to whichever pane has focus when it is clicked: the
  toast outlives a tab switch, and undoing into the wrong pane would be a second
  accident on top of the first. If that pane has closed, the toast says so.
- Unified mode now renders Kitty `a=T` images on a probe-addressed GTK layer
  below the organism surface. Chunked uploads retain first-chunk geometry and
  final-chunk cursor identity; images stay aligned across scrolling and rewrap, while
  ED3, RIS, alternate-screen transitions, row retention and memory limits all
  fail closed. Block image accounting now also includes PNG backing and GTK
  object overhead, with a 64-image cap.
- Block and Unified command records now keep completion provenance separately
  from exit status. A missing OSC 133 `D` can recover only when the shell owns
  the PTY foreground; inferred records are visibly degraded and never receive
  fabricated end times or durations. Legacy/restored weak records do not gain
  trust, and RIS clears active Agent/command correlation before the next prompt.
  Every accepted `C` now also closes its observer lifecycle exactly once: a
  trusted prompt recovery emits an unknown/degraded finish before Block or
  Unified finalization, while a later `A`, background output, and RIS cannot
  replay or manufacture that finish. This keeps the organism and shared
  activity counters from remaining permanently busy after a lost `D`.
- A persistent Relm4-native **AI Chats** side panel with a searchable retained
  chat library, per-chat drafts and selected-Block context, automatic titles,
  rename/archive/delete, concurrent owner-bound streaming requests, Stop/Retry,
  dragged-width persistence, and bounded versioned session recovery.
- The same local, no-LLM ASCII organism available in Forge, rebuilt behind a
  Relm4 adapter: shared reducer/memory semantics, automatic/full/calm/static
  motion, focused-pane ownership, live/sticky/inline Block surfaces, Agent and
  command lifecycle reactions, and durable bounded shutdown flushing.
- Built-in Bash, Zsh, Fish, and PowerShell CLI completion generation through
  `--generate-completion` (with `--completion` as an alias), plus the matching
  shipped completion assets.
- Configurable `connect_remote_1` through `connect_remote_9` actions, including
  command-palette entries and safe-mode/out-of-range feedback.
- The Remote Hosts settings group edits saved hosts, not just adds and removes
  them. The pencil loads a host into the form below, which retitles itself and
  offers Save Changes / Cancel Edit; the entry is replaced in place so it keeps
  its position in the picker. Fields the form has no widget for — `ssh_args`,
  `session`, `remote_shell`, `login_shell`, `multiplex`, `deploy_artifact` — are
  carried through untouched, and any `ssh_args` are shown in the host row, since
  losing a `-p 2222` while correcting a typo in a name is exactly the kind of
  edit nobody would think to check afterwards. Renaming a host no longer trips
  the duplicate-name check against itself.
- A config file with no `remote_hosts` key now starts with two worked entries —
  one ssh destination, one container — rather than an empty list. The two
  mistakes the grammar cannot forgive are invisible in an empty list: the port
  belongs in `ssh_args`, never as `host = "box:22"`, and the login belongs in
  `user`, never as `host = "root@box"`. An explicit list still wins,
  `remote_hosts = []` included, so deleting them in the dialog (which writes the
  key back) makes them stay gone.
- `[[remote_hosts]]` gained `deploy_artifact`: a jsh built on this machine for
  `deploy` to push, instead of the published release it would otherwise fetch.
  It is the only way to deploy where there is no release — a build from a
  branch, or a machine with no network — and without it such a host spends a
  few seconds failing to reach the release host and then falls back to shell
  integration, which keeps blocks but none of jsh. An artifact that is not an
  absolute path rejects the host rather than being ignored: a relative path
  would resolve against whatever directory the tab started in, and a leading
  `-` would be read as an option by the launcher.
- `[[remote_hosts]]` gained `docker = true`: `host` becomes the name of a
  running container, the tab connects with `docker exec` instead of ssh, and
  `user` becomes the user inside it (`-u`, or `--docker-user` when deploying).
  `deploy` behaves as it does over ssh. `jterm_core::jsh_remote` and
  `jsh-remote.sh` have supported `--docker` all along; anvil hardcoded it to
  `false`, so a container target could not be expressed in the config at all.
  `ssh_args`, `multiplex`, and `login_shell` are ignored for a container.
- Project licensing under `MIT OR Apache-2.0`: canonical `LICENSE-MIT` and
  `LICENSE-APACHE` texts, a `license` field in `Cargo.toml`, and the matching
  AppStream `project_license`, which until now claimed `LicenseRef-proprietary`
  because the repository granted no license at all.
- The session AI panel now streams replies: assistant text appears in the
  transcript as it generates instead of after the full response. On success
  the streamed text is replaced by the provider's complete reply, so the
  recorded conversation stays byte-identical to the non-streaming path (and
  picks up any trailing token-limit advisory); a mid-stream failure keeps the
  partial text visible and reports the error like any other request error,
  and cancellation still kills the transfer immediately. Controlled by
  `ai_stream` (`ANVIL_AI_STREAM`, settings toggle, default on); command
  generation, explain helpers, and agent mode always wait for the complete
  reply.
- Block mode now honors OSC 9 and OSC 777 desktop notifications: programs
  inside the PTY (including remote ones over SSH) can raise a `notify-send`
  notification through `jterm_core::notify::app_notification`. The parser
  control-strips and caps the text; anvil paces launches app-wide — at most
  one notification per output batch and one every two seconds, extras dropped
  silently — matching frost.
- One-command install and update for the companion shell jsh. The palette
  action "Install or update jsh" runs the installer in its own VTE tab, so the
  tab is the progress UI: it can be interrupted with Ctrl+C and waits for Enter
  before closing. When jsh is missing or outdated, a toast offers the same
  action. The installer itself comes from the jsh repository and is embedded in
  `jterm_core::jsh_install`, which keeps checksum verification, atomic
  replacement, the rollback copy, and the "`PATH` resolves `jsh` to something
  else" warning in one place for the whole family. The check runs on a
  worker thread and never installs anything on its own; `jsh_update_check`
  (`startup` / `daily` (default) / `never`) governs how often it looks, and its
  cache is shared with every other jterm on the machine.
- Clear Blocks is now undoable: the cleared blocks are stashed and an explicit
  "Undo clear blocks" action rebuilds them above any blocks created since,
  with toast feedback on both clear and restore.
- Failed-block navigation: "Jump to previous/next failed block" actions step
  through non-zero-exit blocks with wrap-around, mirroring pinned-block
  navigation (`jump_to_prev_failed` / `jump_to_next_failed`).
- The total-history scrollbar now paints theme-aware failure markers at the
  approximate positions of failed completed commands, using the same outcome
  classification as block-card status chrome.
- Block search now includes output already produced by the command that is
  still running. Its live VTE joins the same highlighted result sequence after
  the finished blocks, so next/previous search navigation reaches long-running
  builds and streaming commands before they finish; closing search clears the
  live highlight as well.
- Find-in-terminal now reports `No results`, the current/total match position,
  counts that cannot be proven exact with a `+`, and invalid-regex errors in the
  search bar. Both Block and VTE backends feed the same status model, rebind the
  current query when the active pane changes, and expose accessible
  previous/next/close buttons while Enter, Shift+Enter, and Escape retain their
  keyboard behavior.
- Whole-session export: "Export session as Markdown/JSON file" writes every
  completed block to a timestamped, owner-only file under the anvil data
  directory and reports the path in a toast.
- The block right-click menu gained multi-selection-aware "Copy Blocks as
  Markdown", including prompt, command, output, exit code, and duration.

- Cross-block command/output search and a shared review-only input boundary for
  workflow, history, file-tree, notebook, remote, and AI insertions.
- TOML/YAML workflows with ordered directory precedence, metadata retention,
  Unicode-safe `{name}`/`{{name}}` substitution, and six installed examples.
- Multi-shell executable notebooks with Run All/Stop All, separate bounded
  stdout/stderr, and process-group cancellation that reaps descendants.
- Configurable Anthropic, OpenAI-compatible, and Ollama clients plus a strict
  proposal-ID Agent state machine with explicit per-command approval.
- Stable Flatpak host execution for terminal, notebook, Git, notification, and
  dependency probes; reverse-DNS desktop/AppStream identity and raster icons.
- Cargo-or-Nix source installation with prefix/data/bin overrides, `DESTDIR`,
  dry-run, safe legacy-launcher cleanup, and XDG-aware uninstall.
- `--check-config [--json]`, `--config-path`, and explicit rotating-backup
  recovery with preservation of the replaced live file.
- Process-safe configuration locking, exact revision conflict detection, two
  known-good backups, and durable atomic replacement.
- Isolated `--safe-mode` recovery sessions with VTE + `sh`, no restore or
  persistence, and network/state-producing integrations disabled.
- Machine-readable `--doctor --json` diagnostics and a privacy-preserving
  `anvil-support-bundle` archive generator.
- A scheduled dependency vulnerability audit, ShellCheck gate, shared
  `make security` command, and repository Rust toolchain contract.
- Build provenance metadata and the exact Cargo lockfile in relocatable bundles.
- Commands completed in inactive Block panes now surface activity on success
  and attention on failure.

- First-class Nix package, `nix run` app, flake check, and enriched development
  shell for the two supported Linux architectures.
- Deterministic relocatable Linux release archives with SHA-256 checksums and a
  user-local installer that preserves existing configuration.
- Tag-driven GitHub release automation and CI artifacts for every successful
  pull request build.
- Grouped weekly Dependabot updates for Cargo crates and GitHub Actions.
- Contribution, architecture, and private vulnerability reporting guidance.

### Changed

- **The ASCII organism moved into `jterm_core`; `jterm_core` is repinned to
  `fa256d6` (transitively `jagent` `bdc8023`, unchanged).** `src/organism.rs`,
  `src/organism_memory.rs` and `src/organism_attention.rs` — about 9,000 lines
  that anvil and forge each carried a copy of — are deleted and consumed from
  `jterm_core::organism`, `::organism_memory` and `::organism_attention`, along
  with their 119 tests, which now run in core. forge's copy was taken as
  canonical, so anvil's `s/Forge/Anvil/` rename damage goes away rather than
  travelling: the doc comment that read "Anvilt exact ordering" is "Forget
  exact ordering" again, and a test local named `anvild` is `rebuilt`. The
  toolkit-free reducer, the durable memory transaction and the attention
  arbiter are otherwise unchanged; `src/organism_ui.rs` stays here, because it
  is GTK. Call sites name `jterm_core::organism*` directly instead of going
  through a re-export shim, so the app/core boundary is visible where the
  organism is actually used.
- **anvil registers its persistence worker as organism memory's write lane at
  startup.** `main` now calls
  `jterm_core::organism_memory::init_scheduler(Box::new(OrganismLane))` beside
  `identity::init`, and `OrganismLane` hands each `MemoryWrite` to
  `persistence::enqueue` under `PersistenceKey::for_path(write.kind(),
  write.path())`. This is the one part of the move that no compiler error
  catches: core writes correctly without it, through a bounded writer thread of
  its own, so omitting it would silently take every organism-memory write out
  of anvil's coalescing, its admission budget and its shutdown accounting while
  everything still appeared to work. A structural test,
  `startup_wiring_tests::organism_memory_writes_are_registered_onto_anvils_persistence_lane`,
  fails if the registration is deleted or stops routing through `persistence`.
- Organism memory is opened with
  `OrganismMemory::load(config::default_ascii_organism_memory_path())`.
  `load_default()` is gone from core, which deliberately has no opinion about
  where an app stores state: a wrong path there fails silently — it loads
  clean, remembers nothing, and reports no error — so the app names its own
  file. The path is unchanged (`$XDG_STATE_HOME/anvil/ascii-organism-native.json`).
- `CircadianProfile::from_mask` is replaced by `from_window_start(start_bucket)`,
  which makes the invalid state unrepresentable rather than rejected: most `u8`
  masks have no window start, and both `from_mask(0)` and the obvious-looking
  `from_mask(0b1111_1111)` built values whose `session_day` panicked. The three
  organism-UI tests that pinned a fixed circadian window now name the window
  start that produces the mask each one already asserted; every assertion is
  unchanged.
- `organism_memory::flush_pending` stays where it was in the shutdown drain,
  ahead of `persistence::shutdown`. It is now a bounded join on core's fallback
  writer rather than an unbounded inline attempt; because anvil registers a
  lane, no fallback writer is ever started and the call returns as soon as the
  lane has accepted, exactly as before.
- **`jterm_core` is repinned to `9f94f77` (transitively `jagent` `bdc8023`).**
  Journaled command output is now bound to an `ExecutionLifecycle` token minted
  from a single OSC 133 `C` packet carrying all four of `id`, `session_id`,
  `seq` and `started_at_ms`; see the fail-closed note under Security. The repin
  also brings 54 warning classes to the Agent's approval cards (up from 32:
  signals, mount/swap/losetup/cryptsetup, set-id `chmod`, `shred`/`truncate`,
  mode-aware `parted`/`sfdisk`/`fdisk`, `systemctl`/`service`/`shutdown`,
  whole-pipeline network provenance, bounded `xargs`/`env -S` lexing) with no
  anvil-side change: anvil has always classified through
  `jterm_core::agent::is_dangerous` and keeps no list of its own.
- A trusted completion no longer copies a whole finished block's captured
  output to hand it to the correction engine. `CompletionFacts::output` borrows
  now, and the engine reduces it to a bounded head/tail sample itself, so up to
  `MAX_CAPTURED_OUTPUT_BYTES` no longer moves on the GTK main thread per
  command.
- anvil's hand-copy of the journal capability predicate is gone; core exports
  `execution_journal::output_capture_enabled` and anvil calls it. The local
  mirror was documented as tracking a private upstream function, which is
  exactly the thing that silently drifts. The assertion that guarded the copy
  stayed behind and now points at the exported function, because core ships no
  test of its own for it: the whole journal's on/off switch, and in particular
  the rule that a *missing* `JSH_EXECUTION_JOURNAL` means enabled, would
  otherwise be asserted nowhere in either repository.
- The zone-history document is read through
  `jterm_core::snapshot_file::read_bounded` instead of a local
  stat-then-read. An oversized document is now reported as `FileTooLarge`
  rather than `InvalidData` — same refusal, more accurate kind.

- Configuration paths in `--doctor` no longer reach the terminal or JSON
  detail raw. A path selected through `--config` or `ANVIL_CONFIG` can contain
  newlines, terminal controls, or bidirectional formatting; Doctor now renders
  those scalars inert and caps the path at 2 KiB, while support-bundle mode
  continues to replace it with `<config-file>`.
- `anvil --doctor` now names the first rejected workflow file and its bounded
  reason instead of reporting only a count, so a headless diagnosis identifies
  the file that needs repair. Both fields cross the same control/bidi-safe
  display boundary as the graphical toast. Privacy-preserving support bundles
  retain workflow and readable-location counts but explicitly redact the local
  path and parser detail, which may quote a source line.

- **A workflow argument the file gives no default for is no longer filled with
  the empty string.** Leaving such a field blank and pressing Insert now reports
  `missing values: <names>` in the dialog instead of inserting the template with
  the placeholder rubbed out — `kill -9 {pid}` with an untouched Pid field used
  to reach the prompt as `kill -9 `. anvil wrote that guard, unit-tested it
  (`render_reports_missing_placeholder`, which passed an empty map), and then
  defeated it in the dialog by seeding every declared argument with
  `arg.default.unwrap_or_default()`; two of the three sibling terminals had the
  same green-and-dead pair. The rule now lives under the UI — it inspects the
  values themselves — so a dialog cannot seed past it. An argument that
  *declares* a default, including `default = ""`, may still render empty:
  the declaration is what says an empty value is meaningful there, and emptying
  such a field stays a deliberate empty value rather than falling back to the
  default.
- The bundled `scripts/workflows/docker-tail-logs.yaml` no longer declares
  `default: ""` for its `container` argument, so `container` is a required
  argument and the example ships with the rule above applying to it. Under the
  new contract an explicit empty default is an explicit empty *value*, so the
  shipped example would have been the one workflow where Insert still produced
  `docker logs -f --tail 100 `.
- The workflow subsystem — discovery, the bounded reader, the TOML and YAML
  parsers, validation and the template engine — is `jterm_core::workflows`,
  shared with the sibling terminals, instead of a private copy.
  `src/workflows.rs` keeps what anvil decides for itself and cannot omit and
  still compile: glib rather than the `dirs` crate as the XDG backend, the
  `anvil` path segment that `ANVIL_WORKFLOW_DIR` is derived from, the
  source-tree tier (which has to be passed in, because `CARGO_MANIFEST_DIR`
  resolves against the crate being compiled), and directory-precedence load
  order rather than alphabetical. The palette and the off-thread single-flight
  refresh keep their behaviour — the refresh keeps its named thread, its panic
  containment and its keep-the-old-cache-on-error policy, and only its
  hand-rolled single-flight latch is now shared — and the parameter dialog keeps
  every widget it had. `serde_yaml_ng` is no longer
  a direct dependency of anvil — the only YAML it reads is workflow files, and
  those go through the shared loader now.
- `anvil --doctor`'s workflow counts go through the loader instead of a second
  `toml|yaml|yml` predicate and an uncapped `read_dir` of every workflow
  directory — the one place in anvil that ignored the per-directory limits the
  loader exists to enforce, so a directory holding 100k files no longer makes
  the report do unbounded work. One edge case follows the loader rather than the
  old walk: a *directory* named `x.yaml` inside a workflow directory now counts
  as an invalid file ("source is not a regular file") instead of being skipped
  by an `is_file()` pre-check, which is what the loader already logged for it.
  The report still gives only counts; it does not name the rejected files.
- **AI command correction now requires `ai_share_command_context`, which is off
  by default.** Correction itself defaults to on whenever `ai_enabled` is on,
  and its AI fallback used to send the failed command, the working directory
  and up to 8 KiB of terminal output to the provider for every classified
  failure — the same context the switch exists to withhold, and the switch
  anvil already enforced for Codex tasks, the AI palette and the chat panel.
  With consent off, the fallback is now silent: locally verified corrections
  from target output, the APT index and `PATH` are unaffected and still appear,
  but a failure only the model could have answered now produces nothing. If you
  relied on AI corrections, set `ai_share_command_context = true`.
- The correction engine is `jterm_core::command_correction`, shared with the
  sibling terminals, instead of a private 1,817-line copy of it.
  `src/command_correction.rs` keeps anvil's inline review card, its per-pane
  session lifetime, and the policy anvil states for itself: where local evidence
  may come from, whether command context may be shared, and whether the monitor
  runs at all (`--safe-mode` and `ANVIL_COMMAND_CORRECTION_ENABLED` still live
  here). None of the three can be omitted and still compile.
- A correction card is raised only for a completion whose exit status the shell
  itself reported. anvil gated on an exit code merely being present, which
  implied a shell-reported status only because `pending_exit_code` happens to be
  cleared at the two reset boundaries and never at finalize — so a block forced
  shut by a later prompt could be classified against the previous command's
  scrollback and status. `CompletionProvenance` now travels the whole
  output-capable block-finished bridge. A completion the shell did not report
  also dismisses a card left over from an older command in that pane, instead of
  leaving it on screen after the prompt has moved on.
- A command line over 16 KiB is no longer classified at all — no ranking, no
  probe, no prompt. The gate used the 256 KiB review-input limit, so a 200 KiB
  pasted one-liner went through all four on a surface that declares 16 KiB.
- The AI chat panel is a thin binding over `jterm_core::ai::chat_store` instead
  of a private copy of the same state machine, so the aggregate live-history
  budget, compaction-before-persistence, typed archive/delete outcomes and the
  reported draft merge are shared with the siblings rather than re-derived.
- `[[remote_hosts]]` validation adopts the caps forge enforces — 64 `ssh_args`,
  4 KiB per field, 256 KiB of total argv. The schema is documented as shared,
  but anvil accepted profiles (a long jump-host chain, a large `remote_shell`)
  that forge rejected with an error pointing at the file rather than at the
  sibling's stricter limit.
- `scripts/clippy.sh` runs bare `-D warnings`. Its seven-lint `-A` allowlist
  included the two lints the handoff called blocking, so the enforced gate and
  the documented gate disagreed; both lints are fixed rather than silenced.
- The AppStream metadata no longer declares a 0.2.0 release. No tag exists for
  it in any sibling, and frost/ember already omit the node for that reason.
- The default AI-panel binding is spelled `Ctrl+Shift+Alt+A`, the modifier
  order `jterm_core::keybindings::Chord::display` renders and the README and
  `config.toml.example` already used. The chord itself is unchanged.
- Changing Block density now updates every existing finished, virtualized,
  correction/review, suggestion, Agent, and notice card in place. The
  virtualization height model changes with the chrome, so long histories do
  not accumulate stale offsets while switching between roomy and compact.
- Git branch chips now share a 64-entry HEAD-locator cache without caching the
  branch value: every card observes branch switches immediately, while missing
  repositories use only a short 200 ms negative cache.
- The complete local verification gate now includes the explicitly named
  GTK/VTE regressions in isolated D-Bus/Xvfb sessions. Portable release
  packaging uses a separate system-linked target and refuses a Nix shell,
  preventing a bare archive from embedding `/nix/store` interpreter paths.

- Typing at a prompt that has been scrolled away brings the viewport back to
  it, clears the unread badge, and retires the jump-to-latest button. Every
  other terminal applies scroll-on-keystroke; block mode did not, so the
  keystrokes went to a prompt the user could not see. Unified is excluded —
  there the scroll lock belongs to its VTE's own adjustment — and a full-screen
  program still owns the viewport it took.
- **Compact Block Layout** applies to the pane you are looking at. The switch
  reached only panes created after it, so it toasted success and left a
  half-dense workspace behind; card margins are GTK properties rather than CSS,
  so reinstalling the stylesheet could never have moved them. Existing cards and
  the live input cell now switch in place, through one layout pass and one
  winsize sync for the whole pane rather than one per card. Its subtitle no
  longer says "in new Block panes".
- The card's git-branch chip is memoized for a few seconds per working
  directory. It is built once per card, and restoring a 200-block session builds
  every card in one pass, so a single repository paid for the same walk-to-`.git`
  200 times — synchronously, on the GTK thread, before the first frame. Misses
  are cached too: "not inside a repository" is the answer that walks all the way
  to `/`.
- Block mode stops claiming keys the shell needs more than it does. Bare
  `Home` / `End` at a prompt jumped the viewport to the ends of history, which
  meant the command line being typed could never reach its own start — the
  single most-used editing key in a terminal, spent on a jump the FAB,
  `PageUp`, and `Ctrl+Shift+N` already offer. They now reach the shell; with
  blocks selected they move the selection to the oldest / newest card, and the
  viewport edges moved to `Ctrl+Home` / `Ctrl+End`. `Ctrl+,` / `Ctrl+.` are no
  longer swallowed in a pane that has never bookmarked a block, or while a
  command or full-screen program owns the PTY: until there is somewhere to
  jump, the near-universal preferences chord reaches the program in the
  terminal.
- `Ctrl+Shift+X` now steps to the *next* failed block and wraps, instead of
  re-landing on the oldest one however many times it is pressed — a dead key
  in exactly the session that has more than one failure worth reading. It is
  bound to `jump_to_next_failed`; `filter_failed_blocks` keeps its
  jump-to-oldest meaning in the palette and in `[keybindings]`.
- `Ctrl+Shift+B` with no selection bookmarks the newest block instead of doing
  nothing, matching how `Alt+Shift+F` already picks its target. Bookmarking
  the command you just watched finish no longer needs a selection first.
- Card quick actions have three distinct icons: copy-command and copy-output
  shared one glyph and were separable only by hovering for a tooltip, which is
  the thing a quick-action row exists to avoid. The duration badge shares
  Unified's formatter — a 90-second command reads `1m30s`, not `2m`, and an
  hour reads `1h`, not `60m` — and its tooltip carries the unrounded
  milliseconds.
- The finished-block right-click menu is part of the render backend, so cards
  rebuilt by session restore and by "Undo clear blocks" get it too. A restored
  card whose right-click did nothing was a card missing half its actions.
- Command Palette disk discovery no longer blocks GTK. Workflow directories
  are prewarmed through a single-flight background refresh and each opening
  reads its bounded command-history tail asynchronously with generation checks;
  actions and the last workflow cache remain usable while fresh rows load.
- Source install and uninstall now agree on `${PREFIX}/bin` (normally
  `~/.local/bin`). A legacy `~/.cargo/bin/anvil` is reported for manual
  migration but never removed without an explicit `--bin-dir`.
- Top-bar, file-tree navigation, remote-host, AI-panel, and Agent icon buttons
  expose explicit AT-SPI names. Dynamic maximize/restore and Shell Agent
  controls update their accessible action name together with their icon and
  tooltip.
- Session snapshots now leave the GTK thread after capturing owned Rust state.
  JSON validation/encoding, atomic replacement, file and directory sync,
  predecessor cleanup, and pruning run through the bounded coalescing
  session lane; repeated changes keep only the newest pending snapshot and
  normal shutdown flushes it before the ordinary history/organism lane, so an
  unrelated slow target cannot hold the final workspace behind it.
- The out-of-box terminal font is the portable Pango `Monospace 14` alias.
  Block status and action affordances use GTK symbolic icons or explicit text,
  so a clean Linux install no longer needs a separately installed Nerd Font.
  An explicitly configured custom font remains selectable even when Pango does
  not include it in its enumerated family list.

- The Kitty graphics protocol now parses through
  `jterm_core::kitty_graphics`: control data, chunk assembly, base64, raw
  `f=24`/`f=32` validation with RGB→RGBA expansion, the PNG IHDR sniff, and
  the caps (`Caps::BLOCK`, this repository's historical 16 MiB / 16384 px
  budgets) are shared with the rest of the family, while the GDK texture
  build, the `a=q` probe answer, the `i=`/`I=`/`p=` PTY responder, and the
  per-block image budget stay here. Where the four terminals disagreed the
  protocol wins, so five behaviors change: a command without `f=` now means
  raw RGBA instead of PNG (PNG payloads need an explicit `f=100`); a raw
  payload must match `s=`×`v=`×channels exactly instead of merely reaching it;
  `t=f`/`t=t`/`t=s` are reported unsupported instead of being decoded as image
  data; `f=` accepts only `100`/`32`/`24`; and a continuation chunk may carry
  only `m=` and an optional `q=`, so a repeated first chunk aborts the upload
  rather than splicing into it. `i=` together with `I=`, `o=z` compression,
  and Unicode-placeholder controls are now rejected while parsing; because
  their identifier cannot be trusted, such commands get no reply at all
  instead of a guessed one.
- Shell quoting, restorable-command classification, and the `/proc` foreground
  probes now come from `jterm_core::process` (which was seeded from this
  repository's copy), and executable lookup uses `jterm_core::host`; the local
  duplicates were removed. Login-shell wrapping and file-tree path insertion
  converge on the shared quoting style: embedded single quotes use the
  `'"'"'` form instead of `'\''` (both POSIX-valid), and obviously safe file
  paths are inserted unquoted for readability.
- Pane moves and remote reconnect callbacks now retain stable pane/session
  identity; reconnect cancellation affects only the dead leaf it belongs to.
- Safe mode ignores user config and behavior overrides, disables restore and
  persistence, and starts an isolated built-in VTE recovery pane.
- Support bundles now use redacted diagnostics and exclude host names, local
  paths, environment values, configuration/history/session contents, and keys.
- Default shortcuts now share the jterm ergonomic layout: directional Pane
  focus/resize layers, browser-style tab digits, symmetric zoom/opacity keys,
  and shell-owned `Ctrl+R` / `Ctrl+P` passthrough.
- Shortcut references and the welcome notebook now match the reload and
  cross-block-search bindings plus multi-shell, process-group notebook controls.
- In-app settings now refuse stale multi-window writes and invalid schemas;
  diagnostics and support bundles expose validation/lock state without values.
- Local and CI linting now share one canonical Clippy policy.
- Development commands use the committed Cargo lockfile and expose complete
  `make verify` and `make package` workflows.
- CI now validates the headless CLI, desktop entry, release bundle, checksum,
  and Nix package in addition to Rust formatting, tests, lints, docs, and the
  optimized build.
- New tabs and restored local leaves use the configured terminal backend; a new
  split inherits the focused pane's backend, matching Forge for both Block and
  VTE layouts. Integrated remote restores stay on Block, and Block-only actions
  explain when invoked from an incompatible VTE pane.
- Long-running Block output and asynchronous prompt output now use bounded ring
  buffers, avoiding repeated multi-megabyte front shifts.
- Command-history writes and compaction now run through a bounded worker and
  flush on normal shutdown; palette searches use one bounded in-memory snapshot
  per opening instead of rescanning JSONL on every keystroke.
- Missing restored working directories fall back safely, while PTY launch
  failures render an actionable, focus-aware pane error instead of crashing the
  application. Flatpak host-directory probes are cached and time-bounded.
- Managed remote panes restore by resolving their saved profile name against
  the current validated configuration. Profile names are now unique; removing
  or renaming one suppresses stale connection replay and surfaces a safe local
  fallback instead.
- Remote/container working directories remain externally namespaced and can no
  longer seed local tabs, splits, file trees, duplicate-pane launches, or local
  Git-status probes.
- Initial Block commands retain structured argument boundaries through the
  shell wrapper and use a bounded fallback when shell integration markers are
  unavailable, including direct SSH and Mosh sessions.
- Keyboard chords now use the shared `jterm_core::keybindings` core (parsing,
  display, and map keys); only the GTK keysym/modifier translation remains
  app-side. The config grammar widens deliberately: `control`/`option`/
  `cmd`-style modifier aliases, case-insensitive named keys, `esc`/`del`/
  `ins`/arrow aliases, and F13–F24 now parse, and `"unbind"` joins the
  existing unbind tokens (empty, `none`, `disabled`, `false`). The validator
  now accepts unbind tokens and `false` instead of flagging them. Displayed
  shortcuts keep the `Ctrl+Shift+Alt` order and "Enter" spelling; the
  sidebar chord now displays as `Ctrl+\` instead of `Ctrl+backslash`, and
  docs follow the displayed modifier order. A new contract test pins
  anvil's defaults to the family-wide `DEFAULT_CHORDS` table.
- Block-mode child-process termination now uses the shared
  `jterm_core::process` lifecycle (also seeded from this repository's copy):
  `ChildLifecycle`, `ReapOwner`, and the `EscalationPolicy` ladder replace the
  local `ChildLifecycle`/`terminate_terminal_process` pair, so `src/process.rs`
  is re-exports only. The SIGHUP → SIGTERM → SIGKILL timings and the
  quiet-scan PTY session drain are unchanged. Three things get stricter:
  constructing a lifecycle is now fallible and opens a pidfd, so every signal
  during shutdown is bound to the process the PTY forked instead of a bare pid
  number; the PTY child itself is signaled through that pidfd rather than
  `kill(pid, …)`; and a lifecycle that is dropped without ever being
  terminated now reaps its child instead of leaking a zombie. A pane whose
  PTY cannot be referenced at all (an exhausted descriptor table) fails to
  open with that error rather than starting unmanaged.

### Fixed

- Disabling the ASCII companion stops Agent phases from changing its life state;
  re-enabling it does not replay phases observed while disabled.

- Block/Chat live search re-anchors on forward and backward wrapping instead of
  entering earlier commands in preserved scrollback. A failed native anchor
  invalidates navigation rather than selecting an unrelated match.
  Output changes and terminal resizing invalidate old live matches before
  navigation, including the single-match shortcut, so the query can be rebuilt.

- Dropped file paths keep their review-first behavior when Enter is already held,
  including a press inherited after focus returns. Paste framing and path quoting
  are preserved; release Enter before deliberately submitting the inserted path.

- Retrying a failed Block history load no longer panics during revalidation.
  Still-damaged files stay refused; repaired files can resume persistence.

- Reading Unified history with many small records retains only the newest 64
  while validating the whole document, avoiding a large discarded-record
  allocation. Partly restored files remain protected from overwrite.

- Long Files breadcrumb paths scroll within the sidebar instead of forcing the
  window wider and squeezing the terminal. Keyboard focus reveals offscreen
  breadcrumbs, and their full path navigation and tooltips remain available.

- Unified panes preserve unread or partly restored history files across save,
  retry, and close. A persistent recovery notice explains why new history is
  not being saved; repairing the file grants save authority only after an
  actual reload. Missing and completely restored sessions remain writable.

- Review insertion also owns an Enter held before the window regained focus,
  even when GTK supplies no initial press. Main and keypad stay independent.
  A short recovery hint explains a deliberately consumed press after uncertain
  focus; observed releases preserve normal consecutive review actions.

- A missing default Nerd Font now resolves to system Monospace instead of a
  proportional substitute, preserving terminal grid spacing without rewriting
  custom font choices or saved settings.
- Generated Pango fallback lists no longer put a leading space in the appended
  family name, which could silently prevent the configured icon fallback from
  being used. Font size, weight and style remain unchanged.

- Insert-only history and review actions retain ownership of a held confirming
  Enter through repeats and focus changes. Delayed review insertion claims held
  keys again at the write boundary; a fresh, released Enter remains available.

- Cross-block text drags now keep one ordered selection instead of allowing
  VTE's PRIMARY ownership to erase earlier surfaces. Stable terminal identities,
  non-measuring outlines, atomic bounded copying and explicit live-feed release
  keep selection correct across remapping, input and disappearing history.
  Native single-surface selection remains unchanged; GTK tests include real
  mouse drags in both directions and clipboard/PRIMARY sentinels.

- Unified restart history now counts working-directory text and the exact JSON
  representation against its budgets. Quote/control-heavy sessions cannot write
  a file their own reader rejects; older output is shed before recent command
  metadata. Snapshot saves select the newest bounded records before cloning.

- **A finished codex session keeps its whole transcript.** codex inserts its
  history above a viewport at the bottom of the pane, with absolute cursor
  moves, a scroll region and reverse index. The finished card fed those raw
  bytes into a grid of at most 32 rows, so history batches landed on the same
  rows and stale "Working" rows were spliced in, and Copy output, Find, the
  saved history and restored tabs got its repainted frames glued into
  1,500-character lines. A stream that moves the cursor vertically is now
  replayed by jterm_core's screen replay at the winsize codex last saw,
  including the scrollback its scroll region produced, and both the card and
  the block's text are built from that. Plain line output is handled as
  before. When the output ring dropped its oldest bytes, or the replay had to
  evict its oldest history, the card now shows a dim "Earlier output not
  retained" line above the output instead of presenting the tail as the whole
  transcript. After such a drop, a torn escape sequence or character at the
  cut is skipped rather than printed.
- **A bell from an agent in a window you left is no longer lost.** BEL is how
  codex (by default) and claude (with its terminal-bell channel) say "your
  turn", and it only badged a background tab: with the agent's tab current and
  the window unfocused, nothing happened. An inactive window now badges even
  the current tab, clears the badge when the window is activated again, and
  posts a desktop toast titled with the tab ("Bell from codex"), at most once
  every 30 seconds per pane. `config.toml.example` explains how to make claude
  and codex use the bell or OSC 9/777.
- **Ending a long agent session in front of you no longer toasts.** Every exit
  of a claude or codex session, or a vim run, longer than the threshold posted
  "Exit 0 after 3h 2m". The long-command toast is for a user who is elsewhere,
  so it now also needs the window to be inactive or the pane to be on a
  background tab.
- **An agent's title reset restores the tab label.** claude sets "✳ Claude
  Code" and clears it with an empty title on exit; the empty title was dropped,
  so the tab kept claiming claude was running. It now falls back to the
  directory label.
- **Ctrl+Z and Ctrl+C are not failures.** Suspending codex or claude ended its
  card red with a bare `exit:148`, counted in the Failed filter, failure
  navigation and the scrollbar's failure ticks. Exit statuses 130 (SIGINT), 141
  (SIGPIPE), 143 (SIGTERM) and 148 (SIGTSTP) now finish a card as neutral
  "interrupted", or "suspended" with a "resume with fg" tooltip for 148, keep
  their code on the badge, and stay out of the failure views, as in forge.
  Other job-control stops (147, 149, 150) read "suspended by", not
  "terminated by".
- **Find counts the running command's matches the way it steps through them.**
  The live card's count came from a replay of the raw output that knows
  nothing of cursor addressing, so codex's repainted status line counted once
  per repaint and Next stopped short of the number shown. The count now comes
  from the live terminal's own buffer, the one its search walks; the raw
  capture is only the fallback.
- **Scrolling up while an agent streams stays where you put it.** Only the
  mouse wheel recorded that the user had left the bottom. A scrollbar drag,
  Page Up, a find match or a bookmark jump into the last few finished blocks
  was undone within a frame: the scroll lock waited for the live card to leave
  the viewport, which an agent's full-page card never did, and its next repaint
  pinned the view back to the bottom. Every scroll of the user's own now sets
  the lock at once, and a later layout pass keeps it until the view is back at
  the bottom.
- **The running pill no longer covers an agent's first rows.** Once an inline
  agent's card filled the pane, the elapsed-time pill sat over the right-hand
  cells of its top two rows for the whole session. It now hides while it would
  overlap the live card's top edge; the full bar with Stop still appears when
  the history is scrolled up.
- **A block selection no longer holds a running program's keys.** Clicking a
  finished card while claude or codex ran left the card selected, and until a
  printable key cleared it the arrows walked the cards instead of the agent's
  menu and every Enter was refused with a bell. While a command runs the plain
  arrows now clear the selection and reach the program, and a refused Enter
  clears it so only one keystroke is lost; Escape still leaves selection mode.
  A card's header buttons (Copy command, Copy output, …) no longer select the
  card or take keyboard focus when clicked.
- **Links in a running command can be opened.** The live card had no Ctrl+click
  handler at all, and every Ctrl+click site matched only the URL regex, so
  claude's OSC 8 links, whose label reads "Security guide" rather than a URL,
  underlined on hover and opened nothing. Ctrl+click now opens the regex match
  or else the OSC 8 target, in the live card, finished cards and the plain
  terminal, through the same HTTP(S)-only policy as before, and hovering an
  OSC 8 link shows its target.
- **Any file or folder can be dropped on a pane.** Drag-and-drop accepted only
  images ("Image drop rejected: unsupported image type" for a source file, log
  or directory) and typed the path as keystrokes. Any existing path is now
  accepted with the same quoting and hidden-text checks, and in Block mode it
  is pasted, framed as a bracketed paste when the program asked for one, so an
  agent receives it as the paste it is. A refusal reads "Drop rejected: …".
- The selection hold's tooltip no longer promises that output resumes after a
  few seconds. The hold lasts until the selection is copied, the user types or
  clicks elsewhere; a timer would let the next repaint wipe the selection.
- **Entering or leaving the alternate screen no longer resizes the program.**
  A Block card went full-bleed for an alternate-screen app, which changed the
  winsize by a row at once and by two columns a frame later. codex answers any
  resize by clearing the screen and replaying its whole transcript, so every
  Ctrl+T transcript overlay or Ctrl+G editor round trip flashed the pane, and
  the late column change left the PTY two columns wider than the grid after
  1049l, wrapping codex's full-width lines until the pane was resized. The card
  now only drops its border colour, ring and shadow (`.block-alt-screen`) and
  keeps its box, so 1049h/l publish the winsize the command already had. Alt
  apps such as `top` and `vim` give back the row and two columns full-bleed
  gave them. Unified mode is unchanged.
- **A winsize published before the grid settled is corrected.** The state
  transitions' synchronous winsize push and the resize settle tick kept
  separate memories of what the PTY had been told, so the tick never corrected
  a size only the push had sent, and nothing re-armed the tick after a density
  toggle. Both now share one memory, a push arms the tick, and an unchanged
  size is not sent again.
- **Closing codex's transcript overlay no longer pins its card to full
  height.** An alternate-screen visit inside a running command recorded the
  full-pane card as the command's height, and the card never shrinks within a
  command, so the composer sat at the top of an otherwise empty pane for the
  rest of the session. The alternate screen restores the primary screen
  exactly, so the card now resumes from the height it had before.
- **With `preserve_live_scrollback = true` the running card shows the running
  command.** The grown grid is bottom-aligned on the kept scrollback, so the
  card, clipped to the grid's top rows, showed the previous command's lines
  while the new output, and codex's bottom-anchored viewport, drew below its
  edge. That mode runs commands in a full-page card again, as documented.
- **Wheel reports follow the encoding the program asked for, one per notch.**
  Mouse tracking and encoding were a single last-write-wins mode, so htop's and
  ncurses' `?1006;1000h` got legacy `ESC [ M` wheel bytes that read as keys,
  while a lone `?1006h` counted as reporting switched on. They are now tracked
  separately (legacy, SGR, urxvt and UTF-8 encodings). Touchpad and hi-res
  wheel deltas accumulate into whole notches instead of each event scrolling
  claude's fullscreen UI or opencode by a full one, at most ten reports per
  event, and Wayland pixel deltas scroll the live card, the history and
  finished cards by notches rather than by pixels.
- **A program killed with mouse reporting on no longer leaves the pane in that
  mode.** After claude's fullscreen UI or opencode was SIGKILLed or lost its
  ssh session, click-to-move stayed disabled and the next pager got SGR wheel
  reports instead of arrow keys. Mouse reporting is reset at the accepted
  prompt and when a command ends inside the alternate screen, and a live
  terminal that is not reset at the prompt (`preserve_live_scrollback`, Unified
  mode) has its mouse and focus reporting switched off there too.
- **Find while an alternate-screen app owns the pane searches its screen.**
  Ctrl+Shift+F reported matches from the finished blocks the app had hidden and
  never found the text on screen. It now searches the live terminal while the
  alternate screen is up, and a Find left open moves between the screen and
  the blocks on its next step.
- **A background tab running a full-screen program gets the activity marker.**
  Output in the alternate screen (opencode, claude's fullscreen UI) never
  reached the activity subscribers, so such a tab looked idle however much it
  drew.
- **Alt shortcuts in claude, codex and kimi no longer also type their letter.**
  libvte 0.76 sends Alt+letter and Alt+Backspace as two commits, ESC and then
  the key. Under the kitty keyboard flags the three agents push, the lone ESC
  was encoded as the whole chord (`CSI 98;3u`) and the `b` then went into the
  composer as typed text; without flags the two halves left as two PTY writes,
  which a TUI can read as a bare Esc that interrupts its turn. The live
  surface now joins the ESC to the key's commit and sends the pair as one
  write, encoded when the program asked for it. Alt+Enter, Alt+Tab,
  Alt+Backspace and Alt+Space are kitty-encoded too.
- **libvte's own reports are no longer handled as typing.** Once a program
  enables DECSET 1004 (claude, codex and kimi all do), libvte sends a focus
  report through the same `commit` signal as keystrokes on every Alt+Tab, and
  its answers to DA, DSR, CPR, DECRQM and XTVERSION queries arrive the same
  way. Each one snapped a history view back to the live card, ended a block
  selection and counted as human input. Reports now go straight to the
  program and nothing else, even while an Agent submission is armed. A cursor
  position report shares its shape with Shift+F3, so it is recognised only
  while a CPR query the live surface was left to answer is outstanding.
- **A text selection over streaming output survives focus changes, pointer
  motion and query replies.** The selection hold released the parked output on
  any commit, so the focus report from switching windows, or the motion report
  from moving the pointer over claude's fullscreen UI, repainted the selection
  away before it could be copied. Keys, clicks and wheel notches aimed at the
  program still release it — including the wheel reports anvil synthesizes for
  alternate-screen programs, which bypassed the hold and left their repaint
  parked.
- **Kitty keyboard flags apply in a pane without shell integration.** In
  RawFallback, a program that pushed its flags was told `CSI ?1u` and then sent
  legacy keys, so Shift+Enter submitted codex's composer instead of inserting
  a newline. The keys are encoded whenever the PTY reports a foreground
  program other than the shell; an unknown owner stays on legacy keys.
- **The first key after a click into history reaches the running agent.** The
  key that brought focus back from a finished card was spent on the refocus,
  so the Esc meant to interrupt claude or codex, or the first pinyin letter of
  a message, had to be pressed twice. While a command runs, the key now goes
  on to the live VTE through its own key controllers, input method included.
  Unbound Ctrl/Alt chords pressed there (Ctrl+O, Ctrl+R, Ctrl+T, Alt+…) went
  nowhere at all; they now return focus and reach the program too. Block
  chords and selection keys keep priority.
- **Ctrl+C and Ctrl+D in a block's filter entry or the history palette no
  longer interrupt the running command.** The running-command rescue handled
  them before the focused field, so copying from the filter entry sent ^C to
  codex and Ctrl+D could quit claude. A focused editable field, or anything in
  a popover, now keeps its own chords.
- **A truncated command line is no longer presented as the exact one.** A
  packet carrying both `cmdline_url=<prefix>` and `cmd_truncated=1` contradicts
  itself, and anvil resolved it to `CommandTextSource::ShellReported` — the
  provenance that marks a block `command_exact`, which block re-run, copy and
  the Agent's block context all replay as the command that ran. `rm -rf
  /home/u/proj` cut to `rm -rf /home/u` was offered, and re-runnable, as exact.
  A declared truncation now disqualifies the reported text from exactness
  whatever else the packet claims. The pinned parser drops such a prefix before
  anvil sees it; the local rule is what holds for any other producer.
- `cmd_truncated=yes` / `=on` / any unrecognised value is read as truncated
  rather than as "not truncated". A producer that chose to send the disclosure
  but did not encode its state has said the command is inexact, not that it is
  complete.
- An OSC 133 `D` packet that names its exit status as `exit=`, `exit_code=` or
  `exit_status=` instead of positionally is now read. anvil parsed only the
  positional form, so those completions recorded no status at all — which also
  kept the command out of `command_history`.
- **Window close no longer discards queued execution-journal output.**
  `force_quit` drained the command-history, organism-memory and persistence
  writers and not the journal's, so the last command's captured output was lost
  whenever quit won the race to disk — precisely when a user is most likely to
  be reaching for what just scrolled past. A bounded two-second flush, the same
  budget ember, forge and frost use, now sits with the other drains.
- **An upload out of a directory anvil may read but not write now works.** The
  snapshot (or tar) staging file could only be reserved beside its source, so a
  read-only mount or a mode-0555 tree failed the transfer before the remote was
  ever contacted. Beside the source is still tried first, because it is the only
  placement `FICLONE` can reflink; a directory that refuses the reservation
  falls back to the private process-owned `TMPDIR` directory the remote-to-remote
  relay leg already uses. Only a permission answer (`EACCES`, `EPERM`, `EROFS`)
  reroutes: `ENOSPC` beside the source is a real failure about the bytes, and
  retrying it in `TMPDIR` would move a large upload into RAM behind the user's
  back. That shared directory is named `anvil-fs-stage-<pid>-<n>` now rather
  than `anvil-fs-relay-<pid>-<n>`: a plain upload off a read-only mount creates
  one, and the old name told anyone auditing the path that a relay was in
  progress.
- The comment above the journal submission claimed a trust check that no line
  of that block performed. The check is deliberately absent — `execution_id_trusted`
  asks whether the id embeds *this pane's* shell-integration token, which is how
  anvil's own bash/zsh/fish/pwsh scripts authenticate their marks and is not
  something jsh uses, so requiring it would switch the journal off for the only
  shell that has one. The comment now says what actually holds.

- **The Tab completion menu is no longer clipped from a pane's second prompt
  on.** The fix below only held at a pane's first prompt: from the second on —
  after any command, with output or without — the menu was squeezed back into
  the six-row card: the prompt, the match count, a group header and two
  entries, the rest below the card's edge. The measurement scanned the live
  VTE's ring from the vertical adjustment's lower bound, taking that for the
  prompt's first row; VTE 0.82 publishes the adjustment ring-relative (`lower`
  is always 0) while `text_range_format` takes absolute rows, and every reset's
  own clear advances the ring a full screen, so the scan read rows the ring had
  already dropped and found nothing. The card is now measured from what the
  terminal displays — one `get_text_format` read, counted up from the bottom
  against the rows the terminal has now — which needs no coordinate conversion,
  is not thrown by output still queued at the reset or by a shell's Ctrl+L,
  counts soft-wrapped path lines correctly, and does not stretch the card for
  the frame a window grow takes. One VTE call replaces up to a screen of
  per-row queries.
- A shell that draws below its input line — jsh's Tab completion menu above
  all, but equally its AI explanation, its signature hint, or any two-line
  prompt — is no longer clipped into the compact input card. The live grid was
  pinned to the card's own `MIN_INPUT_ROWS` height at the prompt while the child
  had been told the pane's full winsize through `pty_grid_size`, so a menu sized
  to half the viewport overflowed a six-row terminal: most of it scrolled
  straight into the live VTE's scrollback, four entries showed behind the
  overlay scrollbar, and the rest of the pane stayed empty. The prompt now gets
  the full viewport grid the running command already had, and the *card* is
  measured from the rows the shell actually drew — so it grows to cover the menu
  and collapses back to the compact input when the menu closes. Panes that keep
  the previous command's live scrollback (`preserve_live_scrollback`) draw their
  prompt at the bottom of the ring rather than the top of a cleared screen, and
  keep the grid pinned to the card as before.
- Directory-download extraction staging now retains a no-follow directory
  descriptor and compares its device/inode with the live path before recursive
  cleanup. Moving the private staging root away and replacing its old name can
  no longer redirect Drop into the replacement tree; mode-0700 isolation and
  occupied-candidate retry remain unchanged.
- Remote-to-remote relay staging directories are now created mode 0700, retry
  occupied `/tmp` candidates, and retain a no-follow directory descriptor for
  cleanup identity. Relay payloads are no longer exposed through a customary
  0755 wrapper, a stale candidate does not abort the transfer immediately, and
  replacing the path cannot make Drop recursively delete the replacement tree.
- Regular-file download staging now uses short internal basenames independent
  of the destination name. Filesystem-limit names remain transferable without
  truncating user bytes into a temporary `OsStr`; stale or planted candidates
  are retried with owner-only exclusive create before the producer starts, and
  cleanup verifies the reserved inode so a path replaced afterward survives.
- Directory downloads now extract into a private mode-0700 directory beside
  their destination, validate that the archive produced exactly one matching
  directory root, and publish it with `RENAME_NOREPLACE` only after both sides
  finish successfully. A destination created while the tar stream is in flight
  is no longer merged with archive content or recursively removed by failure
  cleanup; only the process-owned staging tree is cleaned.
- Local transfer staging is now reserved mode 0600 with exclusive create before
  the remote producer starts. `File::create` followed a preplanted hidden
  symlink and could truncate its target, while starting the child first left an
  unobserved process path when the later open failed. A downloaded regular file
  retains the staging inode's owner-only mode; a spawn failure after successful
  reservation removes the empty staging file immediately.
- Local Files Rename and downloaded-file publication now commit with
  `renameat2(RENAME_NOREPLACE)`. Their former final `require_missing` followed
  by ordinary `rename` left a check-to-commit window in which another process's
  destination could be silently overwritten. The early path-aware diagnostic
  remains, but the namespace operation is now the authoritative existence
  check and unsupported kernels/filesystems fail closed.
- Remote Files destination `stat` now reports symbolic links before following
  their target type and treats existing FIFOs, sockets, and devices as occupied
  zero-size leaves. A special node was formerly reported as missing, so a
  remote-to-remote paste could download its entire source before `put`/`untar`
  finally refused the destination; a link to a directory also disagreed with
  the listing protocol by reporting itself as a directory.
- An unterminated `{{` in a workflow command is preserved again when a later
  placeholder in the same template closes a pair. The scanner took the first
  `}}` it could find anywhere to the right, so
  `awk '{{print $1}' {{log}} | sort -u` rendered as
  `awk '{print $1}' access.log | sort -u` — a different, executable awk
  program — while the same template with no later placeholder round-tripped
  correctly. Matching braces are now counted by depth, so an unmatched `{{` is
  unmatched regardless of what follows it, and genuinely nested escapes
  (`-d '{{"a":{{"b":1}}}}'` → `-d '{"a":{"b":1}}'`) still collapse.
- A declared argument name that is not equal to its own trim — `name = "pid "`
  — now rejects the whole file with a named error instead of loading. Template
  placeholder names are trimmed before lookup, so `"pid "` could never bind
  `{{pid}}`: the file loaded, the dialog showed a Pid row, whatever the user
  typed into it was discarded, and the command reached the prompt with the
  placeholder still in it. Both sides of that lookup are now held to the same
  spelling, which is also the whole duplicate-name rule (`"pid"` and `"pid "`
  used to be two accepted arguments addressing one placeholder).
- Accepting a correction re-validates the edited draft against this surface's
  own 16 KiB budget. It was validated only by the shared review-input path,
  whose limit is 256 KiB, so a large paste into the correction field could be
  queued to the PTY from a surface that advertises a limit an order of magnitude
  smaller. The refusal is shown inline on the card.
- A leading or trailing space typed into a host-verified correction no longer
  downgrades it to **Insert for review**. The button's label and what pressing
  it does are now one decision taken against one validated string; the old
  predicate compared the raw field text to the proposed command by exact
  equality.
- The correction probe's stdout reader thread is named
  `anvil-command-correction-probe`, so a reader still blocked on a descendant
  that kept the pipe open is attributable to anvil in `ps`. The worker thread
  keeps its `anvil-command-correction-local` name.
- A saved AI chat library that is too large or unreadable no longer invalidates
  the whole session envelope. The chats are dropped on their own — while
  decoding and again in the post-decode audit — so the tabs, panes, cwds and
  restorable commands still restore. The `ai_conversation` format is shared,
  and siblings write bigger libraries than anvil ever emits, so importing one
  used to cost the user their workspace layout as well as their chats.
- Streaming an AI reply no longer rebuilds the entire transcript buffer and
  queues a scroll for every fragment. Only the new bytes are spliced in, the
  panel scrolls only when the reader is already at the bottom, and at most one
  idle scroll is pending, so a long reply into a long chat stops saturating the
  UI thread under the software renderer.
- Block/Unified 搜索现在把每个完成卡片的 render stamp 纳入游标身份。Resize、折叠/展开或
  输出过滤重新灌入 VTE 后，Next/Previous 会用保留的查询重建计数；即使搜索只有一个命中、
  逻辑游标停在原位，也会先验证 stamp，不再永久保留失效高亮。跨块结果按 surface 内实际
  命中数记录 occurrence（同一行多个命中分别计步），激活会从顶部精确定位；超过 4096 步
  或中途耗尽时 fail closed，而不是高亮较早的错误命中。
- 共享核心升级到 `jterm_core` `852d33d`（transitively `jagent` `2570e5e`）。
  Core 在暴露恢复会话前持久退役公开快照名，anvil 因此删除重复的恢复后
  目录同步失败门控；新 jagent 也在所有 JSON 边界拒绝重复对象成员。Cargo 与
  Nix 的精确 source hash 同步更新。

- A block whose completion nobody vouched for says so on the card. The caveat
  used to live in a card-level tooltip — the one place a doubt about an exit
  code cannot be seen, because the header's own chips and buttons shadow it and
  a tooltip has to be hunted for. It is now a header chip reading `inferred`,
  `recovered` or `incomplete`, from the same vocabulary Unified's status line
  uses, with the full explanation as the chip's own unshadowable tooltip.
  Background output, which never ran a command, keeps none of it.
- Card output stops being wedged into the bottom-left corner: cards gained
  bottom padding, and the prompt chevron moved from the command row into the
  header so the command and its output share one left edge. Neither costs a
  column — horizontal padding would have narrowed the output terminal, and its
  column count comes from that widget's pixel width, so `ls` would wrap
  differently inside a card than it did in the live pane.
- A filtered block no longer copies more than it shows, or zeroes find for the
  whole session. Copy-output took the full transcript out of a card the user had
  just filtered down — filtering is *how* you decide what to copy — with nothing
  to say the clipboard held more than the screen. And find counted hits in lines
  the filter had hidden: the VTE could not step to them, and that failure is
  read as "no matches", which cleared the query for every other block too. Both
  now read what the card is displaying.
- "Delete Block" deletes the blocks that are selected. Every sibling item in
  that menu already acted on the whole selection; this one removed one of five
  and left the rest highlighted. The label counts them, and removal walks the
  selection from the back so bookmarks, the unread badge and virtualization
  stay consistent.
- The card's metadata cluster stops jumping sideways on hover. The quick-action
  buttons were hidden rather than faded, so revealing them took ~150px out of a
  hexpand header and slid every timestamp, duration and exit badge left, then
  snapped them back on leave — once per card while dragging the pointer down a
  list. They now fade in place, and stay untargetable while faded so they cannot
  swallow the header click that selects the block.
- A healthy block no longer inherits a dead one's "this status could not be
  trusted" tooltip. Only a degraded record sets that tooltip, and only as an
  `if let Some` with no `else`, while the card shells it is set on are pooled
  and reused — so clearing a degraded block and running one ordinary command
  produced a perfectly healthy card explaining why its exit code was inferred.
  Both the pool teardown and the recycled-shell path now drop the tooltip.
- Block mode no longer flickers between two layouts at an idle prompt. A
  finished card's own scrollbar was a box sibling of its output terminal, so
  showing it took ~14px — one column — out of that terminal's allocation. But
  the condition that shows it is VTE's ring overflowing the visible page, and
  that is a function of the same width: hiding the scrollbar widened the
  terminal, the wider terminal rewrapped its ring to fewer rows, the ring
  stopped overflowing the page, and the next frame hid it again. The card (and
  the output row inside it) alternated between two states at frame rate for as
  long as the pane stayed open, burning ~16% of a core; blocks holding a
  transcript that lands near the overflow boundary — anything that entered and
  left the alternate screen, most visibly — reproduced it every time. The cycle
  closes entirely inside GTK, so none of the render-stamp guards on the re-feed
  paths could see it, let alone break it. The scrollbar now rides a non-measured
  overlay instead, exactly as the live card's already does, which removes the
  width edge rather than damping it. A display-backed regression test pins that
  toggling the scrollbar leaves the terminal's allocated width unchanged.

- Block mode no longer flashes a full-screen block on every command. The live
  cell was sized by state, not by content: at `CommandStart` it jumped from the
  ~6-row prompt to the whole viewport and stayed there until the next prompt, so
  the follow-bottom pin pushed every finished block off the top, and the card
  that finally replaced it was only as tall as its output — a page-tall blank
  cell appearing and collapsing around each command, however little that command
  printed. The live card now grows with the output it has actually produced
  (`max(MIN_INPUT_ROWS, rows written)`, capped by the viewport), which is the
  rule ember and frost already use, so history stays on screen and pans up a row
  at a time as output streams in.

  The terminal underneath is untouched: `vte.set_size` still hands a running
  command the full viewport grid — the winsize `pty_grid_size` reports to the
  child, and the rows anything that addresses the screen absolutely (`top`,
  `watch`, a bare `clear`) needs to draw into. Only the *card* is short, via a
  clip: a `gtk::Fixed` inside a non-measured, `Overflow::Hidden` overlay hands
  the terminal its full requested height while the card measures a spacer. GTK
  derives a VTE's grid from its allocation, so nothing else in the widget tree
  can keep the two apart — a ScrolledWindow/Viewport and a plain non-FILL
  overlay child were both measured squeezing the grid to the visible height.

  The row extent is read from the live terminal (top of the screen down to the
  cursor) and latched to a per-command high-water mark, so a `\r` progress bar
  or an `ESC[1A` redraw can never shrink the card under output already on
  screen. A command that clears the scrollback (`ESC[3J`) leaves VTE's
  adjustment and cursor in different coordinate spaces; that is detected and
  falls back to the old page-tall card rather than risk one that hides output.
  With `preserve_live_scrollback = true` the extent saturates the same way.
- Block mode no longer clears and repaints the whole history on every command.
  A finished block's output cap was derived from the space left over *above the
  live input cell*, and that cell grows to the full viewport while a command
  runs and collapses back at the next prompt — so every Enter squeezed each
  finished block down to three rows and expanded it again, re-feeding each
  block's VTE (a `reset` plus a re-render) twice per command. The block count
  was folded into the same change detector, so appending a block re-fitted every
  earlier one as well. The cap is now a constant reserve below the pane's own
  height, matching Forge, and the re-fit key is pure pane geometry: a real
  resize or font zoom re-fits, a command run does not. Measured over a
  five-command session, full-history layout passes went from 14 to 1 and block
  VTE re-feeds from 10 to 0.
- Scrolling the Block history no longer shifts under the reader. Virtualized
  blocks now stay in the document as fixed-height placeholders with their
  contents hidden, instead of being hidden outright and collapsing to zero
  height — which moved the scroll `upper` every time a block crossed the
  viewport edge, so the follow-bottom pin chased the change and blocks flipped
  in and out. Block height metadata now matches what the document really
  allocates, on screen and off.
- A pane resize no longer silently re-collapses a block the user had expanded
  unless the expansion was actually in effect, and no longer rewrites the expand
  button's icon and label on every pass.
- Background session and organism save failures are drained on the UI loop and
  reported before shutdown, with bounded text, per-operation aggregation, and
  a cooldown that prevents a failing filesystem from creating a toast storm.
- A CLI working directory containing non-UTF-8 bytes is rejected explicitly at
  the terminal's String-only boundary. It can no longer be changed silently
  into a different U+FFFD-named directory by `to_string_lossy`.
- Live session capture now shares the decoder's field budgets and session IDs
  consistently accept the configured 1024-byte boundary. Workspace growth is
  stopped with actionable feedback at the restorable 32-tab, 16-pane-per-tab,
  and 64-pane limits; an aggregate-size retry drops optional AI state and then
  replay commands while preserving the tab/pane layout.
- Persistence failures are generation-aware: a recovered write clears only
  older errors, draining an error allows a later failure to be reported again,
  and an older in-flight success cannot hide a newer rejected update.
- File-tree rows retain raw Unix path bytes in a reversible bounded identity
  instead of round-tripping through lossy UTF-8. Distinct invalid byte names no
  longer collide; notebook activation preserves the original `PathBuf`, and a
  normal non-UTF-8 file is refused with feedback rather than inserting a path
  containing U+FFFD. Flatpak notebook execution likewise fails explicitly when
  its working directory cannot cross the UTF-8-only host bridge, rather than
  running in a lossy replacement path.

- OSC 8 hyperlinks are now bounded and validated before becoming clickable:
  only the terminal's documented URI schemes are accepted, control/whitespace
  and oversized targets are rejected, and GTK tag names use opaque hashes so
  untrusted URI text can no longer become widget object names.
- Session owner, protocol, and short-lived inspection lock descriptors are now
  close-on-exec and explicitly unlocked when their logical guard ends. A shell
  forked concurrently can no longer inherit a lock that makes an exited window
  look live or prevents another instance from recovering its snapshot. Lock
  paths now accept only current-user, singly linked regular files, and the
  session directory is never followed through a symlink. The protocol also
  holds the directory inode, so renaming or replacing the visible protocol-lock
  entry cannot let a second cooperating instance enter the protected namespace.
- Updated `spin` within `flume`'s compatible `0.9` range from the yanked 0.9.8
  release to 0.9.9.
- The desktop integration now actually produces a launcher icon after
  `./scripts/install.sh`. Three separate causes:
  - The entry shipped `Exec=anvil` / `TryExec=anvil`, which depend on `PATH`.
    A desktop session fixes its `PATH` at login and the default target
    `~/.local/bin` is frequently absent from it, so `TryExec` failed and the
    entry vanished from the application list entirely. Both installers now
    rewrite those lines to the binary's absolute path; system bin directories
    such as `/usr/bin` keep the relocatable bare name.
  - Neither installer refreshed the desktop caches, so new entries and icons
    waited for the next login, and a stale `icon-theme.cache` could shadow a
    freshly installed icon indefinitely. Install and uninstall now validate the
    entry and refresh `update-desktop-database` and `gtk-update-icon-cache`,
    skipping the refresh for `DESTDIR` staging and generating those caches under
    a relaxed umask so a `sudo --prefix /usr` install cannot leave `0600` caches
    that no other user can read.
  - `StartupWMClass` carried the application ID, but GTK4 derives the X11
    `WM_CLASS` from the program name (measured: `anvil`). X11 sessions could
    not associate a running window with the entry, so the dock showed a second,
    icon-less item. It is now `anvil`; Wayland still matches on app_id.
- The installer now reports `PATH` problems it cannot fix: a target bin
  directory outside `PATH`, and any other `anvil` earlier in `PATH` (such as an
  old `cargo install` copy) that shadows the binary just installed.

- Inline images render again in block mode. The Kitty graphics assembler
  (`terminal/kitty_graphics.rs`) had no caller: block mode re-wrapped every
  APC G payload as `ESC _ … ESC \` and fed it to the live VTE, and since
  libvte implements no APC graphics handler, every `kitten icat` (or other
  Kitty-protocol) image was silently dropped — no image, no error, no
  diagnostic. The reader now feeds those payloads to the assembler instead;
  decoded textures accumulate against the running command and are mounted as
  GTK Pictures under the finished block's output, folding with the collapse
  chevron (image-only blocks keep a working chevron). Support probes are
  answered too: `a=q` validates the sample image, and commands carrying an
  `i=`/`I=` identifier receive an `OK`/`EINVAL`/`ENOTSUP` reply on the PTY
  (with `p=` echoed and `q=1`/`q=2` honored), so clients that block waiting
  for the terminal to answer no longer hang or fall back to text. The
  per-image (16 MiB encoded), per-block (16 MiB decoded), and dimension
  (16384 px) caps plus the pre-decode overflow guards are unchanged, and a
  half-uploaded image is discarded whenever the active block resets. Images
  are display-only: block history stays text-only, so restored sessions show
  the text without them. Ports forge's implementation.
- OSC color queries now answer with dynamic colors. When a program sets the
  foreground, background, or cursor color (OSC 10/11/12 with a value), the
  pane records the override — the raw bytes still pass through, so the live
  VTE recolors natively — and a later OSC 10/11/12 query reports the recorded
  color instead of the stale static theme; OSC 110/111/112 drops the override
  so queries fall back to the theme again. Finished-block widgets created
  after a dynamic change render with the overridden colors too, matching the
  recolored live view. Specs are parsed as `rgb:R/G/B` (XParseColor, 1–4 hex
  digits per channel), hex, or color names; unparseable specs leave the
  tracked state unchanged.
- "Undo clear blocks" now rebuilds blocks with the pane's active dynamic
  colors. The restore path used the plain theme, so undoing a clear while a
  program held an OSC 10/11/12 override produced theme-colored blocks sitting
  next to correctly recolored ones; the tracked overrides are now shared with
  the view and overlaid exactly as the reader does for new blocks.
- An explicit theme change now clears the pane's dynamic color overrides.
  Applying a theme repaints the live VTE and every finished-block snapshot from
  the theme, so keeping the app's OSC 10/11/12 values left color queries
  reporting a superseded color that nothing on screen used. A program that
  cares can set its colors again after the switch.
- The block id counter is now seeded past every restored history id, so a new
  block can no longer alias a restored one and corrupt id-keyed state
  (selection, bookmarks, undo-clear, context-menu copy).

### Security

- **The link opener refuses every scheme but HTTP(S), and refuses userinfo.**
  anvil handed `file://`, `ftp://`, `git://`, `ssh://`, `mailto:` and
  `https://user:token@host` straight to `gio::AppInfo::launch_default_for_uri`,
  with no authority rule at all. Link text is process-controlled, so any `cat`
  of a hostile file became a one-click local-file open with its default
  application, a network client launch, or a credential the user never typed
  handed to the browser. anvil now applies the family's single opener policy,
  `jterm_core::link::is_openable_url` — absolute HTTP(S), an authority with a
  valid host, no userinfo, no whitespace/controls/backslashes/visually
  ambiguous characters — and applies it to *detection* as well, so nothing is
  underlined as clickable that a click would then refuse. `file:` and `mailto:`
  links in block output stop being clickable; that is the point.
- **Journaled output now requires jsh's complete lifecycle envelope, captured
  at the start mark.** `CompletedExecution` carries an `ExecutionLifecycle`
  whose only constructor demands `id`, `session_id`, `seq` and `started_at_ms`
  on one OSC 133 `C`. anvil previously kept a bare id and *re-seated it from the
  `D` packet*, so a `D` that arrived without a matching `C` — the shape a
  foreground child printing its own marks produces — could rename the running
  execution and file the block's captured output under that name. Nothing about
  a command's identity is taken from `D` any more; a `D` id may only be
  compared. Core's writer re-checks all four fields against the authoritative
  on-disk Start under the journal's exclusive lock, so a stale or forged token
  buys a rejected append rather than a record. Fail-closed and user-visible: a
  shell that emits only `id=` no longer reaches the journal at all, though it
  keeps its blocks, its marker arbitration and its Agent correlation unchanged.
- Zone-history restore no longer stats a path and then reads it. The separate
  `stat` described the file as it was *before* the open, so a path replaced
  between the two calls was read unbounded and a file still being appended to
  could pass the size check and then deliver more. The shared reader bounds the
  descriptor it actually reads and additionally refuses what a stat cannot see:
  a symlinked or hard-linked path, a fifo (whose `open` would otherwise block
  the GTK main thread until some writer appeared, leaving a window that never
  draws), a file owned by another user, and one another user may write.

- Remote Files creation and transfer probes now treat dangling symbolic links
  as occupied destinations. The former `test -e` checks missed dangling links;
  `mkfile` could then follow one and create its target outside the directory the
  user selected, while rename/copy/upload could replace the link despite their
  no-overwrite contract. `mkdir`, `mkfile`, `mv`, `cp`, both `put` checks, and
  `untar` now share the `-e || -L` rule and return the existing-target status.
- **A symlinked workflow file is no longer loaded.** anvil opened workflow files
  with `O_NONBLOCK | O_CLOEXEC` and, alone among the four terminals, without
  `O_NOFOLLOW`, so a link planted at `~/.config/anvil/workflows/deploy.toml`
  pointing at a world-writable file (or another account's home) was followed and
  parsed, and its command became a palette entry that gets typed at a prompt.
  The three siblings refused the same planted link at `open`. anvil now refuses
  it too. This is user-visible: symlinking individual workflow files out of a
  dotfiles checkout is a legitimate habit and those files will stop appearing,
  so every refusal is now announced — anvil raises a toast naming the file and
  the reason whenever the set of refused files changes, and `--doctor` counts
  them. A symlinked *directory* in the search path is still scanned; only a
  symlinked file inside one is refused. Move such files in, or symlink the
  containing directory instead.
- The reason a workflow file was rejected is sanitised before it is logged or
  shown, not just the path it came from. anvil logged
  `workflows: skipping {path}: {err}` with the parser's message raw, and a TOML
  or YAML parse error quotes the offending source line back verbatim — so an
  unterminated `command = "echo <ESC>]0;title<BEL>` wrote that OSC sequence onto
  a warn line, into whatever terminal was tailing the log. Both halves of the
  new toast, and the "workflow not found" path beside it, cross
  `review_input::safe_inline_display` first, bounded to 256 bytes each: an
  attacker who can drop a file in a scanned directory chooses its name as well
  as its contents.
- **A helper binary owned by a third user is no longer executed.** Automatic
  correction helpers were resolved by scanning the user's own `PATH`, and the
  trust predicate — `owner_uid == euid || mode & 0o022 != 0` — called a binary
  owned by *another* account trusted: an `/opt/vendor/bin/bash` owned by
  `builder` at mode 0755, placed ahead of `/usr/bin` on a shared machine, was
  spawned automatically by any classified command failure. Giving the child a
  fixed system PATH, which the entry below described as the mitigation, never
  addressed this: the helper is itself the hostile binary. Resolution now goes
  through `jterm_core::helper`'s single trust predicate, the same one frost
  already used. The cost is honest: on a host whose only usable helper was such
  a binary, the `PATH` and APT evidence it produced simply disappears and only
  target-output corrections remain.
- The same predicate inverted for root: with euid 0, every root-owned system
  binary answered "untrusted", so anvil in a container or under `sudo` silently
  produced no APT- or `PATH`-verified corrections at all. Those work again.
- A candidate that hands a pipeline stage to a shell or interpreter the original
  did not — `| sh`, `|  sh`, `| /bin/sh`, `| zsh`, `| python3`, `| xargs sh -c`
  — is refused. The gate asked only whether the candidate introduced a shell
  syntax marker the original lacked, so against an original that already
  contained a pipe, appending `| sh` introduced no new marker and the candidate
  landed pre-filled in an auto-focused command field. The shared rule splits the
  pipeline and compares the set of interpreters its stages run, pinned by a test
  against jagent's own lexer.
- The AI correction fallback requires `ai_share_command_context`. See the first
  entry under **Changed**: the payload builder now takes a consent witness that
  only a consenting policy can produce, so the provider request is unreachable
  without consent by construction rather than by a call-site check.
- The AI chat panel now honours `ai_share_command_context` before attaching
  recent shell history to a provider prompt. "Include recent shell context"
  defaulted to on, so with the shipped default (consent off) the last five
  `$ command (exit N)` lines were sent with every question — the terminal
  content the setting promises will not leave the machine without an opt-in,
  and the setting the Codex/agent path already enforced. Both open paths pass
  the same `ai_enabled && ai_share_command_context` projection, the history
  file is not opened without it, and without consent the checkbox is off,
  unclickable and relabelled to name the config key.
- Configuration reads reject group- or world-writable files in addition to
  enforcing ownership, regular-file, link-count, and no-follow rules. This
  closes the local multi-user command-injection boundary for alternate or
  manually chmodded configs that control shells and startup commands.
- Automatic command-correction helpers are resolved only from absolute `PATH`
  entries to canonical executable files whose entire target namespace is
  system-owned, or owned by this user and not self-writable, and is writable by
  neither group nor others. The child receives a fixed system PATH; Flatpak
  helper probing fails closed, because anvil ships no host bridge for this
  surface. The ownership half of this rule was wrong until the entry above
  corrected it — see it for what that permitted.
- AI command-palette responses containing newlines or terminal control
  characters are rejected before any bytes reach the live PTY.
- Potentially destructive AI-generated commands are highlighted for review.
- Detached palette requests no longer permanently leak their cancellation
  token.
- Session recovery preserves command argument boundaries and does not execute
  legacy joined command strings; replay uses shell-specific POSIX or PowerShell
  quoting and skips unknown grammars. SSH session identifiers are bounded,
  control-free, and shell-quoted, and option parsing ends before the destination.
- PTY launch data and `exec` pointer arrays are validated and prepared before
  `fork`; the child path avoids Rust allocation and environment mutation.
- PTY reaping and shutdown signals share one lifecycle lock so a released PID
  can never be targeted by a delayed cleanup worker. Linux descendant signaling
  uses pidfds plus a bounded repeated session drain, while closing a Block pane
  also releases its reader source.
- Session snapshots use per-process unique identities, lifetime-held owner
  locks, and a serialized publication protocol instead of bare PIDs, preventing
  PID reuse, namespace changes, or lock-creation races from hiding, consuming,
  or overwriting another window's recovery state.
- Session restore now reads only current-user, singly linked regular files
  through nonblocking, no-follow descriptors, enforces a 4 MiB byte budget,
  and rejects more than 32 tabs, 16 panes per tab, or 64 panes total before any
  child process can be spawned. Replayable argv is independently capped at 256
  arguments, 64 KiB per argument and 256 KiB total, and is reclassified before
  spawn; arbitrary legacy shell command strings are never replayed.
- Session checkpoints now use a versioned envelope with a durable empty
  tombstone and a predecessor link. A crash after publishing a replacement but
  before deleting its claimed predecessor can no longer resurrect the old
  workspace, while a crash before the replacement is durable leaves the claim
  recoverable by the next process.
- Configuration reads and write locks apply the same owner, hard-link,
  symlink, FIFO, close-on-exec, and bounded-input checks; permission tightening
  is performed on validated descriptors so a substituted path cannot redirect
  it to an unrelated file or directory. Existing config parents must be owned
  by the current user and not group/world writable, and the parent directory is
  locked across revision checks, backup rotation and atomic publication.
- OSC 7 cwd classification combines a per-pane authenticated authority with
  sticky namespace state and live foreground ancestry (including Flatpak host
  wrappers), preventing remote output from relabeling a remote path as local.
- Shared command history writes are serialized across processes and compacted
  through unique, atomically replaced temporary files; corrupt unterminated
  records are skipped with bounded memory. Lock acquisition is time-bounded,
  the directory inode prevents lock-path replacement bypass, and retired pane
  identities cannot inherit another pane's saved revision.
- Agent snapshots are bounded, owner-checked, no-follow files and are consumed
  exactly once under a directory lock after successful validation. Approved
  commands are armed only at a clean prompt after a private inherited-FD shell
  capability handshake. The reviewed text is inserted without Enter, read back
  exactly from VTE with an empty suffix, and only then submitted separately;
  prompt generation, foreground ownership, token-bound OSC IDs, timeout, and
  completion must all match. Unsupported shells, remote/Flatpak bridges, stale
  prompts, write failures, and lost correlation fail closed.
- Notebook and workflow inputs now reject special files without blocking and
  enforce byte, file-count, field-count, segment, cell, and rendered-command
  budgets. Runnable notebook/workflow commands containing invisible,
  bidirectional, or unsafe control characters are disabled instead of relying
  on a visually misleading review surface; Git context labels make those
  characters visible and bound `.git` pointer/HEAD reads.
- Both PTY bridge writers and the VTE-response/AI-delta cross-thread queues are
  bounded. Kernel backpressure, terminal-query storms, or a very fast local
  model can no longer grow an unbounded userspace queue or monopolize one GTK
  dispatch; overload drops an entire non-authoritative message and final AI
  text remains the source of truth.
