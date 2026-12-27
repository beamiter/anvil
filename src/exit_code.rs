//! Reported shell status filters shared by history, block search and export.

/// GTK entries keep one extra character so a clipped paste cannot become a
/// valid expression. Count characters, including Chinese separators, not bytes.
pub(crate) const EXIT_FILTER_LIMIT: usize = 64;

fn parse_exit_code(value: &str) -> Option<u8> {
    if !(1..=3).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Nonempty set of shell statuses. Parse once per query and check membership
/// without allocating or rescanning a list for each command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExitCodes([u64; 4]);

impl ExitCodes {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text.chars().nth(EXIT_FILTER_LIMIT).is_some() {
            return None;
        }
        let mut codes = Self([0; 4]);
        for part in text.split([',', '，', '、']) {
            let (first, last) = match part.split_once('-') {
                Some((a, b)) => (parse_exit_code(a)?, parse_exit_code(b)?),
                None => {
                    let code = parse_exit_code(part)?;
                    (code, code)
                }
            };
            if first > last {
                return None;
            }
            for code in first..=last {
                codes.0[usize::from(code / 64)] |= 1u64 << (code % 64);
            }
        }
        Some(codes)
    }

    pub(crate) fn contains(&self, code: i32) -> bool {
        let Ok(code) = u8::try_from(code) else {
            return false;
        };
        self.0[usize::from(code / 64)] & (1u64 << (code % 64)) != 0
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = i32> + '_ {
        (0..=255).filter(|&code| self.contains(code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shell_status_accepts_decimal_and_zero_padded_forms() {
        for code in 0..=255 {
            let codes = ExitCodes::parse(&code.to_string()).unwrap();
            assert_eq!(codes.iter().collect::<Vec<_>>(), [code]);
            assert_eq!(ExitCodes::parse(&format!("{code:03}")), Some(codes));
        }
    }

    #[test]
    fn combines_inclusive_ranges_and_lists_across_word_boundaries() {
        let codes = ExitCodes::parse("255，063-065、127-128,64-66,191-192,0,255").unwrap();
        assert_eq!(
            codes.iter().collect::<Vec<_>>(),
            [0, 63, 64, 65, 66, 127, 128, 191, 192, 255]
        );
        let all = ExitCodes::parse("0-255").unwrap();
        assert_eq!(all.iter().count(), 256);
        assert!(!all.contains(-1) && !all.contains(256));
        assert_eq!(ExitCodes::parse("101,101-101"), ExitCodes::parse("101"));
    }

    #[test]
    fn invalid_status_never_becomes_a_valid_prefix() {
        for input in [
            "",
            "-1",
            "+0",
            " 1",
            "0 ",
            "1\n",
            "１",
            "256",
            "999",
            "0000",
            "1010",
            "0x1",
            "0..1",
            "1\0",
            "1a",
            "1,",
            ",2",
            "0,,1",
            "0，、1",
            "1, 2",
            "1-",
            "1--2",
            "1-3-5",
            "0,3-2",
            "255-256",
            "1,256",
            "0,0000",
            "0,1\n2",
            "0,3,not-a-code",
        ] {
            assert_eq!(ExitCodes::parse(input), None, "{input:?}");
        }
        // Both would otherwise parse, even after a GTK paste clips the tail.
        let exact = format!("{}01", "0、".repeat(31));
        assert_eq!(exact.chars().count(), EXIT_FILTER_LIMIT);
        assert!(ExitCodes::parse(&exact).is_some());
        assert!(ExitCodes::parse(&format!("{exact}2")).is_none());
    }
}
