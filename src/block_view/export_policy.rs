//! Conservative export-only text filtering. Never changes persisted history.
//! This is a heuristic, not a guarantee that all secrets can be detected.
use crate::{
    directory_filter::{DirectoryFilter, DIRECTORY_FILTER_ERROR},
    duration_filter::{DurationFilter, DURATION_FILTER_ERROR},
    exit_code::ExitCodes,
};
use std::collections::HashSet;

pub(super) const MAX_EXPORT_RECORDS: usize = 4096;
pub(crate) const SEARCH_RESULT_LIMIT: usize = 500;

/// Freeze only the displayed matches, never the search text or excerpts.
/// A block can have several hits, each of which consumes one displayed row.
#[derive(Clone, Debug)]
pub(crate) struct SearchResults {
    ids: Vec<u64>,
    displayed_rows: usize,
    newest_first: bool,
}

impl SearchResults {
    pub(crate) fn from_rows(rows: impl IntoIterator<Item = u64>) -> Result<Self, &'static str> {
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        let mut displayed_rows = 0;
        for id in rows {
            if displayed_rows == SEARCH_RESULT_LIMIT {
                return Err("Too many search results. Narrow the search and try again.");
            }
            displayed_rows += 1;
            if seen.insert(id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Err("No displayed search results to export.");
        }
        Ok(Self {
            ids,
            displayed_rows,
            newest_first: false,
        })
    }

    pub(crate) fn with_newest_first(mut self, newest_first: bool) -> Self {
        self.newest_first = newest_first;
        self
    }

    pub(crate) fn newest_first(&self) -> bool {
        self.newest_first
    }

    pub(crate) fn block_count(&self) -> usize {
        self.ids.len()
    }

    pub(crate) fn row_count(&self) -> usize {
        self.displayed_rows
    }

    pub(crate) fn at_limit(&self) -> bool {
        self.displayed_rows == SEARCH_RESULT_LIMIT
    }
}

impl serde::Serialize for SearchResults {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut fields =
            serializer.serialize_struct("SearchResults", 3 + usize::from(self.newest_first()))?;
        fields.serialize_field("displayed_rows", &self.row_count())?;
        fields.serialize_field("unique_blocks", &self.block_count())?;
        fields.serialize_field("at_limit", &self.at_limit())?;
        if self.newest_first() {
            fields.serialize_field("order", "newest_first")?;
        }
        fields.end()
    }
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ExportSelection {
    All,
    /// The same foreground failures as the terminal’s Failed filter.
    Failed,
    /// An exact reported status, including success and interruptions.
    ExitCode {
        code: i32,
    },
    /// Canonical ascending codes for a list or inclusive range.
    ExitCodes {
        #[serde(serialize_with = "serialize_codes")]
        codes: ExitCodes,
    },
    /// Inclusive elapsed time in milliseconds. Null means unbounded.
    CommandDuration {
        #[serde(flatten)]
        duration: DurationFilter,
    },
    /// Both filters apply to one completed command. Keep a single code
    /// in the same canonical array as a list for this combined scope.
    ExitCodesAndDuration {
        #[serde(serialize_with = "serialize_codes")]
        codes: ExitCodes,
        #[serde(flatten)]
        duration: DurationFilter,
    },
    /// The search text can itself be a sensitive path. Never write it
    /// into the selection metadata, including for Original exports.
    WorkingDirectory {
        #[serde(skip)]
        folder: DirectoryFilter,
        #[serde(flatten)]
        conditions: DirectoryConditions,
    },
    /// IDs are frozen at dialog open. Keep large sets out of the review prefix.
    Bookmarked {
        #[serde(skip)]
        ids: Vec<u64>,
    },
    SearchResults {
        #[serde(flatten)]
        results: SearchResults,
    },
    Ids {
        ids: Vec<u64>,
    },
    /// Inclusive authoritative command-start timestamps, in Unix milliseconds.
    TimeRange {
        start_ms: u64,
        end_ms: u64,
    },
}

/// The only directory filters a full report may retain. An absent
/// duration omits both endpoints, unlike an open-ended range.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct DirectoryConditions {
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_optional_codes"
    )]
    pub(super) codes: Option<ExitCodes>,
    #[serde(flatten)]
    pub(super) duration: Option<DurationFilter>,
}

fn serialize_optional_codes<S: serde::Serializer>(
    codes: &Option<ExitCodes>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match codes {
        Some(codes) => serialize_codes(codes, serializer),
        None => serializer.serialize_none(),
    }
}

fn serialize_codes<S: serde::Serializer>(
    codes: &ExitCodes,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(codes.iter())
}

fn parse_exit_codes(text: &str) -> Result<ExitCodes, &'static str> {
    ExitCodes::parse(text).ok_or(
        "Enter an exit code or list from 0 to 255 without spaces (e.g. 1,101,126-127, max 64 characters).",
    )
}

fn parse_duration(text: &str) -> Result<DurationFilter, &'static str> {
    DurationFilter::parse(text).ok_or(DURATION_FILTER_ERROR)
}

impl ExportSelection {
    pub(crate) fn by_directory(
        folder: &str,
        exit_text: &str,
        duration_text: &str,
    ) -> Result<Self, &'static str> {
        let folder = DirectoryFilter::parse(folder).ok_or(DIRECTORY_FILTER_ERROR)?;
        let codes = (!exit_text.is_empty())
            .then(|| parse_exit_codes(exit_text))
            .transpose()?;
        let duration = (!duration_text.is_empty())
            .then(|| parse_duration(duration_text))
            .transpose()?;
        Ok(Self::WorkingDirectory {
            folder,
            conditions: DirectoryConditions { codes, duration },
        })
    }

    pub(crate) fn by_exit_and_duration(
        exit_text: &str,
        duration_text: &str,
    ) -> Result<Self, &'static str> {
        Ok(Self::ExitCodesAndDuration {
            codes: parse_exit_codes(exit_text)?,
            duration: parse_duration(duration_text)?,
        })
    }

    pub(crate) fn by_duration(text: &str) -> Result<Self, &'static str> {
        Ok(Self::CommandDuration {
            duration: parse_duration(text)?,
        })
    }

    pub(crate) fn by_exit(text: &str) -> Result<Self, &'static str> {
        let codes = parse_exit_codes(text)?;
        // Keep the established single-code schema, even for equivalent lists.
        let mut values = codes.iter();
        match (values.next(), values.next()) {
            (Some(code), None) => Ok(Self::ExitCode { code }),
            _ => Ok(Self::ExitCodes { codes }),
        }
    }

    /// Build the membership index once. An empty index means a predicate
    /// range only. Explicit selections must contain at least one unique ID.
    pub(super) fn validated_ids(&self) -> Result<HashSet<u64>, &'static str> {
        match self {
            Self::Bookmarked { ids } if ids.is_empty() => {
                Err("No bookmarks when this window opened. Bookmark blocks and reopen Export.")
            }
            Self::Ids { ids }
            | Self::Bookmarked { ids }
            | Self::SearchResults {
                results: SearchResults { ids, .. },
            } => {
                if ids.is_empty() || ids.len() > MAX_EXPORT_RECORDS {
                    return Err("Choose 1–4096 block IDs.");
                }
                let selected: HashSet<_> = ids.iter().copied().collect();
                if selected.len() != ids.len() {
                    return Err("Choose each block ID only once.");
                }
                Ok(selected)
            }
            Self::ExitCode { code } if !(0..=255).contains(code) => {
                Err("Enter an exit code from 0 to 255.")
            }
            Self::TimeRange { start_ms, end_ms } if start_ms > end_ms => {
                Err("Start must precede end.")
            }
            _ => Ok(HashSet::new()),
        }
    }
}

pub(super) fn in_time_range(start_ms: u64, end_ms: u64, start: Option<u64>) -> bool {
    start.is_some_and(|time| (start_ms..=end_ms).contains(&time))
}

#[derive(Clone, Copy, Debug, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExportPrivacy {
    Redacted,
    Original,
}
pub(crate) const WARNING: &str = "Heuristic redaction can miss secrets or remove useful context. Review before sharing. Original exports contain unfiltered text. No upload occurs.";

// URL userinfo can be a password or an unlabeled access token. Inspect the
// authority only, so ordinary @mentions in paths or query strings survive.
// Each authority ends by the next slash, even on long runs of nested URLs.
fn has_url_userinfo(line: &str) -> bool {
    if !line.contains('@') {
        return false;
    }
    line.match_indices("//").any(|(offset, _)| {
        line[offset + 2..]
            .bytes()
            .take_while(|byte| !byte.is_ascii_whitespace() && !matches!(byte, b'/' | b'?' | b'#'))
            .any(|byte| byte == b'@')
    })
}

/// Omit complete suspicious lines rather than risk retaining quoted/multiline
/// values. PEM bodies stay suppressed through END (or EOF). All directory
/// fields are separately replaced; home-directory lines are suppressed too.
pub(crate) fn redact(text: &mut String) -> usize {
    let mut pem = false;
    let mut count = 0;
    let mut result = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let lower = line.to_ascii_lowercase();
        let begin = lower.contains("-----begin ") && lower.contains("private key-----");
        let sensitive = pem
            || begin
            || has_url_userinfo(line)
            || [
                "token",
                "secret",
                "password",
                "passwd",
                "authorization",
                "api_key",
                "api-key",
                "apikey",
                "bearer ",
                "ghp_",
                "github_pat_",
                "sk-",
                "akia",
                "/home/",
                "/users/",
                "c:\\users\\",
            ]
            .iter()
            .any(|word| lower.contains(word));
        if sensitive {
            // Never amplify a short suspicious line into a longer marker.
            let length = line.trim_end_matches('\n').len();
            if length < "[REDACTED LINE]".len() {
                result.extend(std::iter::repeat_n('*', length));
            } else {
                result.push_str("[REDACTED LINE]");
            }
            if line.ends_with('\n') {
                result.push('\n');
            }
            count += 1;
        } else {
            result.push_str(line);
        }
        if begin {
            pem = true;
        }
        if lower.contains("-----end ") && lower.contains("private key-----") {
            pem = false;
        }
    }
    *text = result;
    count
}

/// Process-wide admission bounds active preview CPU workers across panes and
/// repeated Cancel/reopen. Only the worker owns a successful permit; closing
/// its UI cannot release it while computation is still running.
pub(crate) struct PreviewPermit(());
static PREVIEW_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
impl PreviewPermit {
    pub(crate) fn try_acquire() -> Option<Self> {
        PREVIEW_RUNNING
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .ok()
            .map(|_| Self(()))
    }
    #[cfg(test)]
    pub(crate) fn is_running() -> bool {
        PREVIEW_RUNNING.load(std::sync::atomic::Ordering::Acquire)
    }
}
impl Drop for PreviewPermit {
    fn drop(&mut self) {
        PREVIEW_RUNNING.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_results_bound_rows_before_deduplication_and_omit_ids() {
        assert!(SearchResults::from_rows([]).is_err());
        let results = SearchResults::from_rows([42, 7, 42, 9, 7]).unwrap();
        assert_eq!(results.ids, [42, 7, 9]);
        assert_eq!(results.row_count(), 5);
        assert_eq!(results.block_count(), 3);
        assert!(!results.at_limit());

        let results = SearchResults::from_rows([42; SEARCH_RESULT_LIMIT]).unwrap();
        assert!(results.at_limit());
        let selection = ExportSelection::SearchResults { results };
        assert_eq!(selection.validated_ids().unwrap(), HashSet::from([42]));
        assert_eq!(
            serde_json::to_value(selection).unwrap(),
            serde_json::json!({
                "kind": "search_results", "displayed_rows": 500, "unique_blocks": 1, "at_limit": true
            })
        );
        assert!(SearchResults::from_rows([42; SEARCH_RESULT_LIMIT + 1]).is_err());
    }

    #[test]
    fn newest_first_is_optional_and_does_not_change_membership() {
        let results = SearchResults::from_rows([50, 7, 15, 7]).unwrap();
        assert!(!results.newest_first());
        let default_scope = serde_json::to_value(&results).unwrap();
        assert!(default_scope.get("order").is_none());
        let reversed = results.with_newest_first(true);
        assert!(reversed.newest_first());
        assert_eq!(reversed.ids, [50, 7, 15]);
        assert_eq!(
            serde_json::to_value(&reversed).unwrap(),
            serde_json::json!({
                "displayed_rows": 4, "unique_blocks": 3, "at_limit": false,
                "order": "newest_first"
            })
        );
        assert_eq!(
            serde_json::to_value(reversed.with_newest_first(false)).unwrap(),
            default_scope
        );
    }

    #[test]
    fn fixtures_are_removed_without_losing_safe_lines() {
        let mut s = "safe error\nTOKEN=fixture-alpha\nAuthorization: Bearer fixture-beta\n/home/private-user/log\n-----BEGIN RSA PRIVATE KEY-----\nfixture-body\n-----END RSA PRIVATE KEY-----\nsafe tail".to_string();
        assert_eq!(redact(&mut s), 6);
        for secret in [
            "fixture-alpha",
            "fixture-beta",
            "private-user",
            "fixture-body",
        ] {
            assert!(!s.contains(secret));
        }
        assert!(s.contains("safe error") && s.ends_with("safe tail"));
    }
    #[test]
    fn redacts_url_logins_but_keeps_mentions_outside_the_authority() {
        let safe = "curl https://example.test/@user?q=x@y#p@z";
        let mut text = format!(
            "{safe}\nHTTPS://a:p%40ss@host:443/\ngit+ssh://name@host/a\n\
             curl https://example.test/ https://opaque@host\n\
             db://user:p@ss@[::1]/db\nhttps://host/?redirect=https://a:b@host\n\
             //user:pass@site/share\n{safe}"
        );
        assert_eq!(redact(&mut text), 6);
        let marker = "[REDACTED LINE]\n";
        assert_eq!(text, format!("{safe}\n{}{safe}", marker.repeat(6)));
        let mut short = "x://p@h".to_owned();
        assert_eq!(redact(&mut short), 1);
        assert_eq!(short, "*******");
    }

    #[test]
    fn short_secret_lines_never_expand_the_snapshot() {
        let mut text = "sk-\n".repeat(100_000);
        let before = text.len();
        assert_eq!(redact(&mut text), 100_000);
        assert!(text.len() <= before);
        assert!(!text.contains("sk-"));
    }
    #[test]
    fn duration_selection_rejects_empty_and_reversed_bounds_and_preserves_open_ends() {
        for input in ["", "..", "1s..999ms", "2s\n0", &"0".repeat(65)] {
            assert_eq!(
                ExportSelection::by_duration(input).unwrap_err(),
                DURATION_FILTER_ERROR
            );
        }
        for (input, min, max) in [
            ("2s", Some(2000), None),
            ("..1.5s", None, Some(1500)),
            ("0..0", Some(0), Some(0)),
        ] {
            let selection = ExportSelection::by_duration(input).unwrap();
            assert!(selection.validated_ids().unwrap().is_empty());
            assert_eq!(
                serde_json::to_value(selection).unwrap(),
                serde_json::json!({"kind":"command_duration", "min_ms":min, "max_ms":max})
            );
        }
    }

    #[test]
    fn combined_selection_requires_both_complete_filters() {
        let combined = ExportSelection::by_exit_and_duration;
        let invalid_exit = ExportSelection::by_exit("").unwrap_err();
        let too_many = format!("{}012", "0、".repeat(31));
        for codes in ["", "256", "0,2-1", "1\n", &too_many] {
            assert_eq!(combined(codes, "0").unwrap_err(), invalid_exit);
        }
        assert_eq!(combined("", "").unwrap_err(), invalid_exit);
        for duration in ["", "..", "1s..999", "0\n", &"0".repeat(65)] {
            assert_eq!(combined("0", duration).unwrap_err(), DURATION_FILTER_ERROR);
        }
        for (codes, expected) in [
            ("000,0-0", vec![0]),
            ("255、130，126-127,127", vec![126, 127, 130, 255]),
        ] {
            let selection = combined(codes, "..1.5秒").unwrap();
            assert_eq!(
                serde_json::to_value(selection).unwrap(),
                serde_json::json!({
                    "kind": "exit_codes_and_duration", "codes": expected,
                    "min_ms": null, "max_ms": 1500
                })
            );
        }
    }

    #[test]
    fn directory_selection_requires_a_literal_and_keeps_it_out_of_metadata() {
        use crate::directory_filter::DIRECTORY_FILTER_LIMIT;
        use serde_json::json;
        let directory = ExportSelection::by_directory;
        for folder in [
            "",
            " ",
            "a\nb",
            "a\u{202e}b",
            &"界".repeat(DIRECTORY_FILTER_LIMIT + 1),
        ] {
            assert_eq!(
                directory(folder, "1", "2s").unwrap_err(),
                DIRECTORY_FILTER_ERROR
            );
        }
        for codes in [" ", "256", "1,"] {
            assert_eq!(
                directory("src", codes, "").unwrap_err(),
                ExportSelection::by_exit(codes).unwrap_err()
            );
        }
        for duration in [" ", "0\n", "2s..1s"] {
            assert_eq!(
                directory("src", "", duration).unwrap_err(),
                DURATION_FILTER_ERROR
            );
        }
        for (codes, duration, expected) in [
            ("", "", json!({"kind":"working_directory"})),
            ("1", "", json!({"kind":"working_directory", "codes":[1]})),
            (
                "",
                "2s",
                json!({"kind":"working_directory", "min_ms":2000, "max_ms":null}),
            ),
            (
                "2,0-1",
                "..0",
                json!({"kind":"working_directory", "codes":[0,1,2], "min_ms":null, "max_ms":0}),
            ),
        ] {
            let selection = directory("Private Folder", codes, duration).unwrap();
            assert!(!format!("{selection:?}").contains("Private Folder"));
            assert_eq!(serde_json::to_value(selection).unwrap(), expected);
        }
    }

    #[test]
    fn range_is_inclusive_and_unknown_is_omitted() {
        assert!(in_time_range(10, 20, Some(10)) && in_time_range(10, 20, Some(20)));
        assert!(!in_time_range(10, 20, None) && !in_time_range(10, 20, Some(21)));
        assert!(ExportSelection::TimeRange {
            start_ms: 2,
            end_ms: 1
        }
        .validated_ids()
        .is_err());
        assert!(ExportSelection::Ids { ids: vec![] }
            .validated_ids()
            .is_err());
        assert!(ExportSelection::Ids { ids: vec![7, 7] }
            .validated_ids()
            .is_err());
    }
}

#[cfg(test)]
mod admission_tests {
    use super::PreviewPermit;
    #[test]
    fn worker_owns_admission_until_it_finishes() {
        let permit = PreviewPermit::try_acquire().unwrap();
        let (entered, entered_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _permit = permit;
            entered.send(()).unwrap();
            release_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(PreviewPermit::is_running());
        for _ in 0..100 {
            assert!(PreviewPermit::try_acquire().is_none());
        }
        release.send(()).unwrap();
        worker.join().unwrap();
        assert!(!PreviewPermit::is_running());
        assert!(PreviewPermit::try_acquire().is_some());
    }
}
