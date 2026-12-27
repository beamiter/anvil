# Reviewed session export

The JSON and Markdown session-export actions open a review dialog. Nothing is
written until **Save reviewed export**. Cancel or closing the review window
writes nothing, including while the CPU-only preview worker is running.

## Export search results

1. Open **Search Blocks** with `Ctrl+Shift+G`. Search for an error or leave
   the query empty and filter the retained blocks. For example, enter
   `Beam Project` in **Folder** and `101` in **Exit** to find failed runs
   from that project.
2. Once the results are ready, choose **Export results** or press `Alt+E`
   if unassigned. The review shows how many displayed rows and distinct
   blocks it captured. Wait for any refresh to finish and make sure at least
   one row is visible. Finish or cancel any existing review for this pane first.
3. Press `Alt+F` to choose JSON (the default) or Markdown. A full report includes each
   block’s retained command and output, including lines that did not match
   and text outside the search preview. For a shorter report, check
   **Command summary only**. Redaction is on by default.
4. Prepare the preview, check it, then copy or save. Cancelling leaves the
   search open. To use a different set of results, close the review and
   export again from the updated search.

For example, if two lines in the first run and one in a retry match, the
default report contains both runs in session order. Its selection metadata is
`{"kind":"search_results","displayed_rows":3,"unique_blocks":2,"at_limit":false}`.
Both full reports and summaries omit the query, filters and ID list from
this metadata. Individual records retain their IDs and can contain the
searched text. For a plain copy of matching lines alone, use **Copy
matches** in the search window.

Choose **One per block** (`Alt+I`) to take the first match per block
before applying the 500-row limit. In the example above, the review now
shows two rows and two blocks. The full report still contains both
complete retained outputs. With **Newest first** (`Alt+N`), the retry
comes first and the selection metadata gains `"order":"newest_first"`.
This order also applies to Markdown and command summaries.

Only blocks represented in the displayed rows are included. At 500 rows,
`at_limit` is true even if all matches fit. Opening the review fixes the
set of block IDs and their order. **Prepare**
captures the retained content for those IDs. If an ID has disappeared or
is ambiguous, preparation stops without a partial export.

## Choose a session range

If cards are selected, or Unified has an explicitly chosen command, the dialog
starts with **Current selection**. That option captures the exact IDs when the
dialog opens; changing the terminal selection or switching panes cannot change
them. It never falls back to all records. A missing or duplicate ID stops the
entire export so a partly retained selection cannot become a misleading file.

To collect related commands, press `Ctrl+Shift+G` and use the star or
`Ctrl+Shift+B` on each result you want to keep. Close search and open the
JSON or Markdown session export. Choose **Bookmarked blocks** to export those
records in session order, even when you marked them in a different order.
Only this pane’s bookmarks at the time the dialog opened count. Reopen
Export after changing them. An empty set, more than 4096 bookmarks, or a
missing or duplicate record stops preparation. The metadata records
`{"kind":"bookmarked"}` without repeating the entire list of IDs in the preview.

Choose **Failed commands** for a troubleshooting report covering the whole pane.
This range uses the terminal's Failed filter. It keeps each retained failure in
session order, even if a later retry succeeded. Background output, interruptions,
suspended jobs and unknown outcomes are skipped. If there are no failures,
choose another range to continue. The JSON and Markdown metadata record the
selection as `{"kind":"failed"}` and count all omitted records.

Choose **Exit codes** to include every retained command that reported
a matching status. Each code uses one to three ASCII digits from `0` to `255`.
For example, if `cargo test` returned 101 twice and then succeeded, selecting
`101` keeps both earlier runs in session order. The history palette uses
only the latest saved run of each command.

You can select successes (`0`) or interruptions (`130`) directly. Background
output and unknown statuses are always omitted. Invalid input or a code with
no matches stops preparation. The JSON and Markdown metadata use
`{"kind":"exit_code","code":101}` for this example, including in a command
summary. Review the preview before saving or copying.

For several statuses, enter `1,101,126-127` to match 1, 101, 126 or 127.
Separate items with `,`, `，` or `、`. The list is limited to 64 characters
and cannot contain spaces. Each range includes both endpoints. A reversed
range or an incomplete item stops the entire preview. Overlapping ranges
never duplicate a record. Multiple distinct codes use ascending numeric
metadata, for example `{"kind":"exit_codes","codes":[1,101,126,127]}`.
A list resolving to just one code keeps the single-code format.

Choose **Command duration** to collect foreground commands by elapsed time.
It uses the same inclusive bounds as **Duration** in cross-block search.

| Input | Commands included |
| --- | --- |
| `2s` or `2s..` | At least two seconds |
| `500ms..2s` | From 500 through 2,000 milliseconds |
| `..1.5s` | At most 1,500 milliseconds |
| `250..250` | Exactly 250 milliseconds |
| `1分钟..2分钟` | From one through two minutes |

Each endpoint accepts an unsigned integer in milliseconds or a value with a
unit. Use `ms`, `s`, `m` or `h`, or `毫秒`, `秒`, `分`, `分钟` or `小时`.
Seconds, minutes and hours accept up to three decimal places. Units apply
to each endpoint separately. Use at most 64 characters without spaces.
Empty input, reversed bounds and ranges with no matches stop preparation.

A measured zero is valid. Background output, missing durations and inferred
command boundaries are skipped. A full export records the range in milliseconds,
for example `{"kind":"command_duration","min_ms":2000,"max_ms":null}`.
A null endpoint is open. **Command summary only** keeps just the selection
kind and omits both bounds as well as individual runtimes.

Choose **Exit codes and duration** to require both conditions on the same
run. For example, press `Alt+E` and enter `1,101`, then press `Alt+D` and
enter `2s`. A fast failure and a slow success both drop out. Each matching
attempt stays in session order. Both fields are required. If no record
matches both, the window stays editable so you can adjust the range.

In a full report the combined selection always stores a sorted array of
unique codes, even for a single code. The example above produces
`{"kind":"exit_codes_and_duration","codes":[1,101],"min_ms":2000,"max_ms":null}`.
With **Command summary only**, the selection is
`{"kind":"exit_codes_and_duration"}`. Each command keeps its actual exit
status. To apply just one condition, switch to **Exit codes** or
**Command duration**. Hidden fields have no effect.

Choose **Working directory** to collect attempts from one project. Press
`Alt+P` and enter part of the recorded path, such as `Beam Project`. This
matches `/work/Beam Project/src` and skips `/work/beam Project/src`. Enter up
to 512 characters on one line, including any literal spaces. Blank, overlong
or unsafe text stops preparation. Quotes, `~`, wildcards and `..` are literal.
Anvil only reads the recorded directory string, so the folder can be offline.

Each foreground run must have a matching directory. Optionally enter exit
codes with `Alt+E` and a duration with `Alt+D`. For example, `101` and `2s`
keep runs in this folder that returned 101 after at least two seconds.
Retries remain separate. Switching away and back keeps the folder fields
separate from the other ranges. A new export starts with empty folder fields.

The selection metadata never includes the text entered in **Folder**.
With both optional fields set, the full report for this example records
`{"kind":"working_directory","codes":[101],"min_ms":2000,"max_ms":null}`.
Leaving an optional field empty omits its values. A command summary only
records `{"kind":"working_directory"}` for the selection. Full Original
reports keep each actual directory. Even redacted reports may include
paths in commands or output. Check the preview before sharing.

A directory selection scans at most 16 MiB of foreground directory text.
This counts unmatched records and applies to summaries too. Exceeding the
limit stops the entire export.

You can also choose all completed records, comma-separated block IDs, or an
inclusive range of authoritative command-start timestamps in Unix milliseconds.
The ID field accepts up to 25,000 characters. Each timestamp accepts up to 20
digits. An overlong paste stops preparation. Commands with unknown timestamps
are omitted from time ranges. Press **Prepare** to take the snapshot and lock
the range and privacy controls. Later terminal activity stays out of this
preview. Cancel and reopen to change the settings.

## Choose what to share

Select **Command summary only** to share a list of commands and exit statuses
without copying terminal output, prompts, command markup, directory fields
or timing into the snapshot. You can combine it with any range. For example,
choose **Failed commands** and **Command summary only** for a list of failed
attempts without their logs. A command can itself contain a path or a secret.

Each summary retains the record ID, command, exit status, background flag
and flags for exact and truncated command text. Unknown status remains
unknown. Background records keep their IDs with an empty command and no
exit status. A command changed by redaction is never marked exact.

Redacted is the default. **Export ORIGINAL text, including secrets and private
paths** explicitly opts into unfiltered text. Both choices show the same bounded
preview before Save. Original keeps only the chosen fields, so selecting it
with **Command summary only** still leaves out all output. No data is uploaded.
Saved files stay under Anvil's local
exports directory with the existing atomic, owner-only (0600) publication flow.

## Copy a reviewed report

After **Prepare**, review the document and press `Alt+C` or choose
**Copy redacted export**. This copies the entire redacted JSON or Markdown
document to the system clipboard. It works with both full exports and command
summaries. The window stays open and no file is created. You can still save
the same report. Closing the window leaves the clipboard unchanged.

The button is disabled for Original text and for documents larger than the
64 KiB preview. Choose a smaller range or a command summary to reduce the size.
A raw NUL byte in Markdown appears as `␀` in the preview and disables copying.
JSON escapes NUL bytes. These limits apply to the copy action only.
Clipboard managers may retain copied content. Review for sensitive data first.

## Redaction limitations

This conservative heuristic suppresses entire lines containing common credential
labels (token, secret, password, authorization, API key), bearer and common token
prefixes, common home-directory paths and URLs with embedded login information
such as `https://user:pass@host/` or `//user@host/`. Ordinary mentions such as
`/hello/@name` are kept. A second `//` can look like a new URL, so a path
containing `//team@work` can also cause the line to be hidden.
Private-key PEM sections are suppressed
through their END marker or end of that text field. All directory fields are
masked. Block prompt, command, markup and output, and Unified command and retained
output, pass through this export-only filter. Short sensitive lines use asterisks
so filtering cannot increase retained text size.

This is not a secret scanner or a guarantee. Encoded, obfuscated, split, unlabeled
or unfamiliar secrets and other private paths may remain. False positives can
remove useful context. Review before sharing, especially when choosing Original.
Persisted history and live terminal contents are never changed.

## Format and bounds

Reviewed JSON is a versioned object with `export_metadata` and `records`, rather
than the legacy bare record array. Metadata records the selection, privacy mode,
included field categories, omitted record count, redacted line/directory counts,
truncated command/output counts and unavailable output count. Markdown includes
the same metadata in a fenced JSON preamble. Legacy internal export serializers
retain their existing formats.

Summary exports set `export_metadata.content` to `"command_summary"`. Each JSON
record has only `id`, `cmd`, `exit_code`, `is_background`, `command_exact` and
`command_truncated`. Output truncation and availability counts are zero because
the summary excludes output by design. For a current selection or an explicit
list of IDs, summary metadata records `{"kind":"ids","count":3}` for three
records. Each record carries its own ID, leaving room for commands in the
preview. Time ranges filter the records without exporting the start and end
bounds in the summary. Full exports keep their existing schema.

A snapshot copies at most 4096 selected records and 16 MiB of retained text and
record overhead. Only included fields count toward the text budget, so a large
log can still fit as a summary. Oversized selections fail without truncation. Range
selection scans at most 65536 retained records and uses hashed ID membership.
The preview shows at most 64 KiB of serialized bytes plus a truncation notice.
It can end inside a JSON token or UTF-8 character (displayed with a replacement
character). A truncated JSON preview may be incomplete. The saved file contains
the entire selected snapshot. Full exports mark truncated or unavailable output
explicitly. No original text is added back after preview.

Formatting, filtering and file I/O run off the GTK main thread. A process-wide
single-worker admission guard is acquired before copying a preview snapshot and
held until that worker finishes, even after Cancel. Reopening while it is busy
shows a retry message without copying another snapshot or blocking GTK. Closing
a preview cancels work that has not begun; an already-running bounded CPU
calculation may finish and discard its result, but cannot publish a file. A save uses the existing asynchronous progress
and cancellation window. Once atomic publication has entered its non-cancellable
commit, Cancel displays “Finishing…” rather than claiming cancellation succeeded.
