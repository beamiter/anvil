# Block workspace navigation and triage

Anvil and Forge provide the same search, selected-output actions, and geometric
pane navigation. Their GTK ownership and dispatch code remain frontend-specific.

In a narrow Block pane, Anvil stacks the elapsed time under the status
badge so more of the command fits next to it. Widen the pane to put the
status and time back on one line. Hover over a shortened workspace
subtitle to see the full text.

## Browse retained commands

Open **Search Blocks** (`Ctrl+Shift+G`) with an empty query to browse the retained
history immediately. Filters are optional. Each eligible block contributes one
representative row, oldest first by default, up to the 500-result cap.
In Anvil, `Failed`, `Exit`, `Slow`, `Duration`, `Folder`, `Bookmarked` and
`Background` all apply before that cap.

Use `Alt+P` when unassigned to focus **Folder**. Enter part of the
recorded working directory, including any spaces, then press `Enter`.
Matching is literal and case sensitive. For example, `Beam Project` with
**Exit** set to `101` and **Duration** set to `2s` finds each attempt in
that project that ran for at least two seconds and returned 101.
**Folder** skips background output and records without a directory. The
**Folder filter** label stays visible even if the entry scrolls out of
view. Clear the field or reset all filters with `Ctrl+Shift+U`.

`All` prefers the command's first meaningful line. `Cmd` lists command rows.
Neither needs to inspect a command's retained output to build that browse row;
a large output cannot consume the byte budget reserved for subsequent command
metadata. `Out` uses the first meaningful retained output line and continues to
spend the output scan budget. Commandless background records in `All` also need
retained output; no synthetic command or output is invented when it is absent.

Typing a query restores ordinary literal/regex matching. The existing case,
whole-word, scope, bookmark, refresh, exact navigation, and snapshot fallback
rules apply in both modes. Clearing the query returns to browsing. Reset clears
the query and search controls and then browses the retained history again.
Running output is not promoted into completed-record browse results.

## Search across repeated runs

Suppose the first build printed 600 lines containing `warning` and the
next two builds each printed one. By default, the first 500 rows all
come from the first build. In Anvil you can combine two controls to
reach the later runs.

- **One per block** (`Alt+I`) stops at the first matching line of each
  block, so all three builds appear. In `All`, a command match takes
  priority over any output. Use `Out` for the first matching output line.
  An empty query already shows one row per block.
- **Newest first** (`Alt+N`) starts with the latest block, then the
  preceding block. Within each block, lines stay in their original order.
  With both options enabled, the third build comes first and the first
  build comes last.

These shortcuts work when unassigned. Both settings survive closing
and reopening the search in that pane. `Ctrl+U` clears just the query.
`Ctrl+Shift+U` resets the entire search.

**Copy matches** (`Alt+M`) copies the displayed lines in that order
without redaction. To review the matching blocks, choose **Export results** (`Alt+E` when
unassigned). Anvil freezes the distinct block IDs from the displayed rows
without changing the selection or bookmarks. See
[Export search results](session-export.md#export-search-results) for the
difference between full blocks and matching lines.

Each pane retains one prepared search expression. Continuation slices and
refreshes with the same query and matching options reuse its compiled regex;
invalid regex results are reused too until the query or options change. The
cache stores no terminal output, is never shared between panes, and disappears
with its pane. The 8 KiB query-byte limit is enforced inside the search API as
well as in the dialog, before allocation or compilation, alongside the
independent regex compilation size budget.

Search scans cooperate with the GTK loop. The shared palette slice aims to
yield after 8 ms; live Find uses a 4 ms target and a smaller byte allowance.
These are cooperative checks between units of work, not guaranteed frame
latency limits. Regex compilation, an individual text operation, and GTK row
construction can take additional time. Existing continuation cursors and
search-generation checks still cancel obsolete scans when the user edits the
query, changes scope, or closes the dialog.

## Compare runs from search

In Anvil, select a row after the search finishes and choose **Compare**
(`Alt+R` when unassigned). This also works when browsing with an empty
query. Anvil looks back through retained history for the nearest earlier
run with exactly the same command text and working directory. The previous
run can be outside the filtered list. Automatic pairing requires a known
directory and complete command text. If either block or its output snapshot
has expired, the comparison stops. Anvil never substitutes an older run.

To compare a failure with a successful retry, turn on **Failed**, select
the failure and choose **Set baseline** (`Alt+B` when unassigned). Clear
**Failed**, enter `0` in **Exit**, select the retry and choose **Compare**.
The two blocks can have different commands or folders. **Before** is
always the earlier run, even with **Newest first** enabled. Two lines of
one block or a background record cannot form a pair.

The comparison uses retained text and shows any truncation warnings.
Press `F3` or `Shift+F3` to step through changes. Use `Alt+Home` and
`Alt+End` to jump to the first and last displayed changes.
Press `Alt+W` to toggle line wrapping. Wide output wraps to fit the
window without adding line breaks to copied text.
Press `Alt+F` to fold or expand long runs of unchanged output. Selected
text stays selected if it appears in full in both views. A selection
that includes hidden lines or a fold marker clears when you switch.
`Alt+C` copies the current change and `Alt+A` copies all displayed changes.
To copy one side of the highlighted change, use `Alt+Right` for its added
lines or `Alt+Left` for its removed lines. For all displayed changes, use
`Alt+=` for additions or `Alt+-` for removals. The arrow beside
**Copy all changes** offers both scopes. These actions omit the diff
markers and preserve the displayed escape sequences. If the highlighted
change only adds lines, `Alt+Left` leaves the clipboard untouched.
The copied text is unredacted. Check it for sensitive values before sharing.

Press `Esc` to return to the same search without changing the terminal
selection. The baseline survives query and filter changes. **Clear baseline**
(`Alt+B`) works even when there are no results. Resetting the search
(`Ctrl+Shift+U`) or closing it also clears the baseline.

## Fold the explicit selection

Select finished cards and open the command palette. Two actions make a mixed
selection deterministic:

| Action | GTK configuration key | Shared action alias |
| --- | --- | --- |
| Collapse selected output | `collapse_selected_blocks` | `block:collapse_selected` |
| Expand selected output | `expand_selected_blocks` | `block:expand_selected` |

Both actions have no default shortcut. For example:

```toml
[keybindings]
collapse_selected_blocks = "F8"
expand_selected_blocks = "F9"
```

The whole selected identity set is validated before any card changes. If
retention removed any selected card, the operation refuses the batch and asks
for a fresh selection; it cannot partially affect a different set. Empty
selection does not fall back to the newest card. A no-output card or a card
already in the requested state stays unchanged. The completion notice reports
the number of cards that actually changed.

The selected ids, active edge, range anchor, keyboard focus, live typed input,
and running command state remain owned by their existing controls. Only
finished Block/Chat output is eligible; conventional or Unified VTE surfaces
and alternate-screen ownership cannot be folded through these actions.
Virtualization heights are updated in one batch; filtered cards keep their
zero document-height sentinel. Fold state remains local to the running pane
and is not saved across restarts.

**Collapse all blocks**, **Expand all blocks**, and **Collapse or expand block**
retain their existing targets. The single-card toggle still targets the active
selected card, or the newest finished card when there is no selection.

## Move between uneven splits

Directional pane focus uses `jterm_core::pane_layout::directional_focus_target`,
the same selector as Ember and Frost. It compares pane edges and perpendicular
span overlap, so an uneven nested split selects an adjacent pane along the
requested direction. Only mapped widgets with valid, nonzero geometry are
eligible. Moving beyond the outer edge leaves focus in place, and zoom-hidden
panes cannot take focus. The active-pane header refreshes with the focus change.
Existing `Ctrl+Alt+Arrow` and `Ctrl+Alt+H/J/K/L` bindings stay available.

## Focused regressions

The pure tests exercise repeated/invalid regex preparation, byte admission,
exact selection validation, keybinding aliases, and large-output browse budgets
against the production code. Run:

```sh
cargo test --locked prepared_search
cargo test --locked selection_folding
cargo test --locked selected_output_actions
cargo test --locked empty_query_browse_does_not_spend_output_budget
```

The native test uses real GTK/VTE finished cards and a nonexecuting PTY. It
checks unfiltered empty-query browsing, the direct-call query limit, mixed
output/no-output selections, repeat operations, stale identities, focus and
input preservation, and alternate-screen refusal:

```sh
xvfb-run -a cargo test --locked selected_output_batch_preserves_live_input_focus_and_exact_selection -- --ignored --test-threads=1
```
