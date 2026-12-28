//! Common history predicates for the terminal family. Only compare completion
//! timestamps to the clock captured when the user opened the picker.
use std::time::{SystemTime, UNIX_EPOCH};

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
// Aether performs the same comparison in JavaScript.
const MAX_EXACT_MS: u64 = (1 << 53) - 1;

pub const HINT: &str = "Use positive whole minutes, hours or days, e.g. within:24h or older:7d";

pub fn now_ms() -> Option<u64> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

pub fn duration_ms(value: &str) -> Option<u64> {
    let split = value.find(|c: char| !c.is_ascii_digit())?;
    let (digits, unit) = value.split_at(split);
    let scale = match unit {
        "m" | "M" | "分钟" => MINUTE,
        "h" | "H" | "小时" => HOUR,
        "d" | "D" | "天" => DAY,
        _ => return None,
    };
    let ms = digits.parse::<u64>().ok()?.checked_mul(scale)?;
    (1..=MAX_EXACT_MS).contains(&ms).then_some(ms)
}

pub fn is_key(key: &str) -> bool {
    let key = key.strip_prefix('-').unwrap_or(key);
    key.eq_ignore_ascii_case("within")
        || key.eq_ignore_ascii_case("older")
        || matches!(key, "近" | "早于")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Window {
    within: Option<u64>,
    older: Option<u64>,
}

impl Window {
    /// Fold repeated constraints into a single interval (older, within].
    /// Malformed input must not leave a partial result eligible for recall.
    pub fn add(&mut self, key: &str, value: &str) -> bool {
        let Some(ms) = duration_ms(value) else {
            return false;
        };
        if key.eq_ignore_ascii_case("within") || key == "近" {
            self.within = Some(self.within.map_or(ms, |old| old.min(ms)));
        } else if key.eq_ignore_ascii_case("older") || key == "早于" {
            self.older = Some(self.older.map_or(ms, |old| old.max(ms)));
        } else {
            return false;
        }
        true
    }

    pub fn active(&self) -> bool {
        self.within.is_some() || self.older.is_some()
    }

    pub fn matches(&self, opened_at: Option<u64>, ended_at: Option<u64>) -> bool {
        if !self.active() {
            return true;
        }
        let Some(age) = elapsed(opened_at, ended_at) else {
            return false;
        };
        self.within.is_none_or(|cutoff| age <= cutoff)
            && self.older.is_none_or(|cutoff| age > cutoff)
    }
}

fn elapsed(opened_at: Option<u64>, ended_at: Option<u64>) -> Option<u64> {
    opened_at?.checked_sub(ended_at?)
}

pub fn age_label(opened_at: Option<u64>, ended_at: Option<u64>) -> Option<String> {
    let age = elapsed(opened_at, ended_at)?;
    Some(if age >= DAY {
        format!("{}d ago", age / DAY)
    } else if age >= HOUR {
        format!("{}h ago", age / HOUR)
    } else if age >= MINUTE {
        format!("{}m ago", age / MINUTE)
    } else {
        "just now".into()
    })
}

/// Preserve the original path exactly. No filesystem access or shell parsing.
pub fn copyable_directory(path: &str) -> bool {
    path.len() <= 16 * 1024
        && std::path::Path::new(path).is_absolute()
        && !path.chars().any(|c| {
            c.is_control()
                || c == '\u{fffd}'
                || jterm_core::review_input::is_terminal_visual_spoofing_character(c)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_filters_tighten_each_side_and_cutoffs_are_complementary() {
        let origin = 10 * DAY;
        let mut w = Window::default();
        assert!(w.matches(None, None));
        for (key, value) in [
            ("WITHIN", "10D"),
            ("近", "7天"),
            ("older", "30m"),
            ("早于", "24小时"),
        ] {
            assert!(is_key(key));
            assert!(w.add(key, value));
        }
        for age in [0, DAY - 1, DAY, DAY + 1, 7 * DAY - 1, 7 * DAY, 7 * DAY + 1] {
            assert_eq!(
                w.matches(Some(origin), Some(origin - age)),
                age > DAY && age <= 7 * DAY
            );
        }
        assert!(!w.matches(None, Some(origin)));
        assert!(!w.matches(Some(origin), None));
        assert!(!w.matches(Some(origin), Some(origin + 1)));
        assert!(w.add("within", "1440分钟"));
        assert!(!w.matches(Some(origin), Some(origin - DAY)));
    }

    #[test]
    fn bad_input_cannot_mutate_a_valid_range() {
        let mut w = Window::default();
        assert!(w.add("within", "1h"));
        let good = w;
        for s in [
            "",
            "0",
            "0m",
            "-1h",
            "+1d",
            "m",
            "1.5h",
            "3w",
            "2h0m",
            "١h",
            "1 h",
            "1h\n",
            "150119987580m",
            "18446744073709551615d",
        ] {
            assert!(!w.add("older", s), "{s:?}");
        }
        assert_eq!(duration_ms("150119987579m"), Some(9_007_199_254_740_000));
        for key in ["-older", "-within", "-早于", "-近"] {
            assert!(is_key(key));
            assert!(!w.add(key, "1h"));
        }
        assert!(!is_key("oldest"));
        assert_eq!(w, good);
    }

    #[test]
    fn labels_round_down_and_unknown_clocks_stay_unknown() {
        assert_eq!(age_label(Some(DAY), None), None);
        assert_eq!(age_label(Some(0), Some(1)), None);
        for (ms, label) in [
            (0, "just now"),
            (MINUTE, "1m ago"),
            (HOUR - 1, "59m ago"),
            (HOUR, "1h ago"),
            (DAY, "1d ago"),
        ] {
            assert_eq!(age_label(Some(ms), Some(0)).as_deref(), Some(label));
        }
    }

    #[cfg(unix)]
    #[test]
    fn recorded_directory_never_comes_from_a_clipped_or_unsafe_label() {
        assert!(copyable_directory("/"));
        assert!(copyable_directory("/work/项目 甲/src"));
        assert!(copyable_directory(&"/".repeat(16 * 1024)));
        for path in [
            "",
            "~",
            "foo",
            "../relative",
            "/tmp/a\nb",
            "/tmp/\u{202e}x",
            "/x\u{fffd}",
            "/x\u{fff9}",
            "/a\tb",
        ] {
            assert!(!copyable_directory(path), "{path:?}");
        }
        assert!(!copyable_directory(&"/".repeat(16 * 1024 + 1)));
    }
}
