//! Inclusive command runtimes shared by cross-block search and session export.
//! Parse once at the UI boundary. Only integer milliseconds reach the records.

pub(crate) const DURATION_FILTER_LIMIT: usize = 64;
pub(crate) const DURATION_FILTER_ERROR: &str =
    "Use a minimum (2s) or a range (500ms..2s, ..1.5s, 1m..). Use ms, s, m or h without spaces, up to 64 characters.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct DurationFilter {
    min_ms: Option<u64>,
    max_ms: Option<u64>,
}

impl DurationFilter {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        // Validate the overflow character retained by the bounded GTK entries.
        if text.chars().nth(DURATION_FILTER_LIMIT).is_some() {
            return None;
        }
        let (lower, upper) = text.split_once("..").unwrap_or((text, ""));
        let min_ms = if lower.is_empty() {
            None
        } else {
            Some(milliseconds(lower)?)
        };
        let max_ms = if upper.is_empty() {
            None
        } else {
            Some(milliseconds(upper)?)
        };
        if (min_ms.is_none() && max_ms.is_none()) || min_ms.zip(max_ms).is_some_and(|(a, b)| a > b)
        {
            return None;
        }
        Some(Self { min_ms, max_ms })
    }

    pub(crate) fn contains(self, ms: u64) -> bool {
        self.min_ms.is_none_or(|min| ms >= min) && self.max_ms.is_none_or(|max| ms <= max)
    }
}

fn milliseconds(input: &str) -> Option<u64> {
    fn decimal(digits: &str) -> Option<u64> {
        if !digits.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()
    }

    let unit = input
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(input.len());
    let (value, suffix) = input.split_at(unit);
    let scale = match suffix {
        "" | "ms" | "毫秒" => 1,
        "s" | "秒" => 1_000,
        "m" | "分" | "分钟" => 60_000,
        "h" | "小时" => 3_600_000,
        _ => return None,
    };
    // Keep the endpoints exact. Never round a fractional millisecond or
    // wrap a large value into the range of an unrelated command.
    let Some((whole, fraction)) = value.split_once('.') else {
        return decimal(value)?.checked_mul(scale);
    };
    if scale == 1 || !(1..=3).contains(&fraction.len()) {
        return None;
    }
    let divisor = 10_u64.pow(fraction.len() as u32);
    let extra_ms = decimal(fraction)? * (scale / divisor);
    decimal(whole)?.checked_mul(scale)?.checked_add(extra_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_milliseconds_and_exact_fractional_units() {
        for (input, minimum) in [
            ("0", 0),
            ("0002ms", 2),
            ("51毫秒", 51),
            ("0.001s", 1),
            ("1.5秒", 1500),
            ("2.05s", 2050),
            ("1.001m", 60_060),
            ("1分", 60_000),
            ("2分钟", 120_000),
            ("1.5h", 5_400_000),
            ("1.999小时", 7_196_400),
            ("18446744073709551.615s", u64::MAX),
            ("18446744073709551615", u64::MAX),
        ] {
            let range = DurationFilter::parse(input).unwrap();
            assert_eq!(range.min_ms, Some(minimum), "{input}");
            assert_eq!(range.max_ms, None);
            assert!(range.contains(minimum) && range.contains(u64::MAX));
            assert_eq!(DurationFilter::parse(&format!("{input}..")), Some(range));
        }
    }

    #[test]
    fn inclusive_bounds_do_not_inherit_the_other_endpoints_unit() {
        for input in ["500..2s", "500ms..2s", "0.5秒..2000毫秒"] {
            let range = DurationFilter::parse(input).unwrap();
            assert!(!range.contains(499));
            assert!(range.contains(500) && range.contains(2000));
            assert!(!range.contains(2001));
            assert_eq!(
                serde_json::to_value(range).unwrap(),
                serde_json::json!({"min_ms":500,"max_ms":2000})
            );
        }
        let exact = DurationFilter::parse("1m..60s").unwrap();
        assert!(exact.contains(60_000) && !exact.contains(60_001));
        let upper = DurationFilter::parse("..0").unwrap();
        assert!(upper.contains(0) && !upper.contains(1));
        assert_eq!(
            serde_json::to_value(upper).unwrap(),
            serde_json::json!({"min_ms":null,"max_ms":0})
        );
    }

    #[test]
    fn malformed_or_overflowing_bounds_never_widen_a_search() {
        for input in [
            "",
            "..",
            ".",
            "...",
            "1...2",
            "1..2..3",
            "2s..1999ms",
            "1m..59.999s",
            "-1",
            "+1",
            ".5s",
            "1.s",
            "1.25",
            "0.1ms",
            "1.0001s",
            "1.1.2s",
            "2s..1.",
            "2.0s...3s",
            "0..+1s",
            "1s ..2s",
            " 1s",
            "3s\n",
            "1e3",
            "2min",
            "h",
            "１s",
            "1\u{200b}s",
            "2s..s",
            "1s..5sx",
            "18446744073709551616",
            "18446744073709551.616s",
            "5124095576031h",
        ] {
            assert_eq!(DurationFilter::parse(input), None, "{input:?}");
        }
        assert!(DURATION_FILTER_ERROR.contains(&DURATION_FILTER_LIMIT.to_string()));
        let limit = format!("{}1秒", "0".repeat(DURATION_FILTER_LIMIT - 2));
        assert!(DurationFilter::parse(&limit).is_some());
        let zeros = "0".repeat(DURATION_FILTER_LIMIT);
        assert!(DurationFilter::parse(&zeros).is_some());
        assert!(DurationFilter::parse(&format!("{zeros}1")).is_none());
    }
}
