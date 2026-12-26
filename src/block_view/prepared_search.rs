//! A bounded, pane-owned compiled pattern for cooperative history searches.
//!
//! Continuing a scan or refreshing retained records must not compile the same
//! expression again. The cache owns one query, including a failed compilation;
//! it never owns terminal output or changes the scan's cursor/generation rules.

use std::{cell::OnceCell, rc::Rc};

pub(super) const MAX_QUERY_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PatternOptions {
    pub(super) case_sensitive: bool,
    pub(super) regex: bool,
    pub(super) whole_word: bool,
}

struct Entry {
    query: String,
    options: PatternOptions,
    size_limit: usize,
    compiled: Result<CompiledPattern, String>,
}

#[derive(Default)]
pub(super) struct PreparedSearch {
    entry: Option<Entry>,
    #[cfg(test)]
    compilations: usize,
}

// Validate the query on its own before nesting it. Printing the parsed AST
// also removes trailing verbose-mode comments that could swallow a wrapper.
pub(super) fn whole_word_body(pattern: &str) -> Result<String, String> {
    regex_syntax::ast::parse::Parser::new()
        .parse(pattern)
        .map(|ast| ast.to_string())
        .map_err(|error| error.to_string())
}

/// The ordinary engine treats decimal digits as word characters, but not
/// superscripts and fractions. Only a rejected numeric neighbour needs the
/// more expensive context captures. Share the result with GTK activation.
#[derive(Clone, Debug)]
pub(super) struct CompiledPattern {
    fast: regex::Regex,
    numeric: Option<Rc<NumericPattern>>,
}

#[derive(Debug)]
struct NumericPattern {
    body: String,
    ascii_literal: Option<Box<str>>,
    case_sensitive: bool,
    size_limit: usize,
    compiled: OnceCell<Result<regex::Regex, String>>,
}

impl CompiledPattern {
    pub(super) fn check_numeric_budget(&self) -> Result<(), String> {
        if let Some(Err(error)) = self.numeric.as_ref().and_then(|n| n.compiled.get()) {
            return Err(error.clone());
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn is_match(&self, text: &str) -> bool {
        self.fast.is_match(text)
    }
}

pub(super) trait LinePattern {
    fn fast(&self) -> &regex::Regex;
    fn ascii_literal(&self) -> Option<(&str, bool)> {
        None
    }
    fn numeric(&self) -> Option<&regex::Regex> {
        None
    }
}

#[cfg(test)]
impl LinePattern for regex::Regex {
    fn fast(&self) -> &regex::Regex {
        self
    }
}

impl LinePattern for CompiledPattern {
    fn fast(&self) -> &regex::Regex {
        &self.fast
    }

    fn ascii_literal(&self) -> Option<(&str, bool)> {
        let pattern = self.numeric.as_ref()?;
        Some((pattern.ascii_literal.as_deref()?, pattern.case_sensitive))
    }

    fn numeric(&self) -> Option<&regex::Regex> {
        let numeric = self.numeric.as_ref()?;
        numeric
            .compiled
            .get_or_init(|| {
                // Group one is the user's match. The two optional line edges
                // consume at most one scalar each and never enter the selection.
                let pattern = format!(r"(?:\A|[^\w\p{{N}}])({})(?:\z|[^\w\p{{N}}])", numeric.body);
                build(&pattern, numeric.case_sensitive, numeric.size_limit)
            })
            .as_ref()
            .ok()
    }
}

fn build(pattern: &str, case_sensitive: bool, size_limit: usize) -> Result<regex::Regex, String> {
    regex::RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .multi_line(true)
        .size_limit(size_limit)
        .build()
        .map_err(|error| error.to_string())
}

fn compile(
    query: &str,
    options: PatternOptions,
    size_limit: usize,
) -> Result<CompiledPattern, String> {
    let pattern = if !options.regex {
        regex::escape(query)
    } else if options.whole_word {
        whole_word_body(query)?
    } else {
        query.to_owned()
    };
    let (fast, numeric) = if options.whole_word {
        let wrapped = format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}");
        let fast = build(&wrapped, options.case_sensitive, size_limit)?;
        let numeric = NumericPattern {
            body: pattern,
            // Bound work for repeated prefixes. Only plain regex text has
            // the same semantics as a byte-for-byte literal on ASCII lines.
            ascii_literal: ((1..=64).contains(&query.len())
                && query.is_ascii()
                && (!options.regex || !query.chars().any(regex_syntax::is_meta_character)))
            .then(|| Box::from(query)),
            case_sensitive: options.case_sensitive,
            size_limit,
            compiled: OnceCell::new(),
        };
        (fast, Some(Rc::new(numeric)))
    } else {
        (build(&pattern, options.case_sensitive, size_limit)?, None)
    };
    Ok(CompiledPattern { fast, numeric })
}

impl PreparedSearch {
    pub(super) fn prepare(
        &mut self,
        query: &str,
        options: PatternOptions,
        size_limit: usize,
    ) -> Result<&CompiledPattern, String> {
        // Apply the admission cap here as well as in the dialog: direct callers
        // and future entry points must never allocate or compile an unbounded
        // pattern. An oversized query is not retained in the cache.
        if query.len() > MAX_QUERY_BYTES {
            return Err("Query is too long (maximum 8 KiB).".into());
        }
        let reusable = self.entry.as_ref().is_some_and(|entry| {
            entry.query == query && entry.options == options && entry.size_limit == size_limit
        });
        if !reusable {
            // Release the old automaton before building the replacement, so
            // rapid edits do not temporarily retain two compiled expressions.
            self.entry = None;
            let compiled = compile(query, options, size_limit);
            #[cfg(test)]
            {
                self.compilations += 1;
            }
            self.entry = Some(Entry {
                query: query.to_owned(),
                options,
                size_limit,
                compiled,
            });
        }
        self.entry
            .as_ref()
            .expect("an admitted query always owns one entry")
            .compiled
            .as_ref()
            .map_err(Clone::clone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE_LIMIT: usize = 2 * 1024 * 1024;

    #[test]
    fn resumed_scans_and_refreshes_compile_the_query_once() {
        let mut cache = PreparedSearch::default();
        let options = PatternOptions {
            regex: true,
            ..PatternOptions::default()
        };
        for page in 0..200 {
            let pattern = cache
                .prepare(r"^error\s+\d+$", options, SIZE_LIMIT)
                .unwrap();
            assert!(pattern.is_match(&format!("ignored\nERROR {page}\nignored")));
            assert!(!pattern.is_match("error x"));
        }
        assert_eq!(cache.compilations, 1);
    }

    #[test]
    fn matching_options_and_query_changes_replace_one_entry() {
        let mut cache = PreparedSearch::default();
        let literal = PatternOptions::default();
        assert!(cache
            .prepare("a.b", literal, SIZE_LIMIT)
            .unwrap()
            .is_match("A.B"));
        assert!(!cache
            .prepare("a.b", literal, SIZE_LIMIT)
            .unwrap()
            .is_match("axb"));
        let sensitive = PatternOptions {
            case_sensitive: true,
            ..literal
        };
        assert!(!cache
            .prepare("a.b", sensitive, SIZE_LIMIT)
            .unwrap()
            .is_match("A.B"));
        let regex = PatternOptions {
            regex: true,
            ..sensitive
        };
        assert!(cache
            .prepare("a.b", regex, SIZE_LIMIT)
            .unwrap()
            .is_match("axb"));
        let words = PatternOptions {
            whole_word: true,
            ..regex
        };
        cache.prepare("a.b", words, SIZE_LIMIT).unwrap();
        assert_eq!(cache.entry.as_ref().unwrap().options, words);
        cache.prepare("next", words, SIZE_LIMIT).unwrap();
        assert_eq!(cache.entry.as_ref().unwrap().query, "next");
        cache.prepare("a.b", literal, SIZE_LIMIT).unwrap();
        assert_eq!(
            cache.compilations, 6,
            "the old query was evicted, not accumulated"
        );
    }

    #[test]
    fn invalid_patterns_are_cached_and_recover_on_the_next_edit() {
        let mut cache = PreparedSearch::default();
        let options = PatternOptions {
            regex: true,
            ..PatternOptions::default()
        };
        let first = cache.prepare("[", options, SIZE_LIMIT).unwrap_err();
        for _ in 0..100 {
            assert_eq!(cache.prepare("[", options, SIZE_LIMIT).unwrap_err(), first);
        }
        assert_eq!(cache.compilations, 1);
        assert!(cache
            .prepare("[ab]", options, SIZE_LIMIT)
            .unwrap()
            .is_match("b"));
        assert_eq!(cache.compilations, 2);
    }

    #[test]
    fn the_byte_cap_precedes_allocation_and_compilation() {
        let mut cache = PreparedSearch::default();
        let options = PatternOptions::default();
        cache.prepare("ready", options, SIZE_LIMIT).unwrap();
        for query in [
            "x".repeat(MAX_QUERY_BYTES + 1),
            "界".repeat(MAX_QUERY_BYTES / 3 + 1),
        ] {
            assert!(cache
                .prepare(&query, options, SIZE_LIMIT)
                .unwrap_err()
                .contains("8 KiB"));
        }
        assert_eq!(cache.compilations, 1);
        assert_eq!(cache.entry.as_ref().unwrap().query, "ready");
        // Exactly 8 KiB is admitted (the independent regex-size limit may
        // still reject some expressions).
        assert!(cache
            .prepare(&"x".repeat(MAX_QUERY_BYTES), options, SIZE_LIMIT)
            .is_ok());
        assert_eq!(cache.compilations, 2);
    }

    #[test]
    fn a_tighter_regex_budget_cannot_reuse_a_wider_compilation() {
        let mut cache = PreparedSearch::default();
        let options = PatternOptions {
            regex: true,
            ..PatternOptions::default()
        };
        cache.prepare("[a-z]+", options, SIZE_LIMIT).unwrap();
        assert!(cache.prepare("[a-z]+", options, 1).is_err());
        assert_eq!(cache.compilations, 2);
        assert!(cache.prepare("[a-z]+", options, 1).is_err());
        assert_eq!(cache.compilations, 2);
    }

    #[test]
    fn numeric_boundaries_are_lazy_shared_and_bounded() {
        let options = PatternOptions {
            whole_word: true,
            ..PatternOptions::default()
        };
        let mut cache = PreparedSearch::default();
        let expression = cache.prepare("foo", options, SIZE_LIMIT).unwrap();
        let jump = expression.clone();
        for text in ["foo", "foo foo", "超foo", "普通中文"] {
            let _ = super::super::cross_block_matches::line_hit(expression, text, true);
        }
        assert!(expression
            .numeric
            .as_ref()
            .unwrap()
            .compiled
            .get()
            .is_none());
        assert!(super::super::cross_block_matches::line_hit(expression, "foo²", true).is_none());
        assert!(std::ptr::eq(
            expression.numeric().unwrap(),
            jump.numeric().unwrap()
        ));
        let constrained = cache.prepare("foo", options, 4096).unwrap();
        assert!(constrained.numeric().is_none());
        assert!(constrained.check_numeric_budget().is_err());
        assert!(cache
            .prepare("foo", options, SIZE_LIMIT)
            .unwrap()
            .numeric()
            .is_some());
    }
}
