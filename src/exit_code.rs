//! Exact shell status filters shared by history, block search and export.

/// Accept the same one to three decimal digits on every surface. In
/// particular, signs, whitespace and the fourth character retained by a
/// bounded GTK entry must not turn an invalid filter into a different code.
pub(crate) fn parse_exit_code(value: &str) -> Option<i32> {
    if !(1..=3).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse::<u8>().ok().map(i32::from)
}

#[cfg(test)]
mod tests {
    use super::parse_exit_code;

    #[test]
    fn every_shell_status_accepts_decimal_and_zero_padded_forms() {
        for code in 0..=255 {
            assert_eq!(parse_exit_code(&code.to_string()), Some(code));
            assert_eq!(parse_exit_code(&format!("{code:03}")), Some(code));
        }
    }

    #[test]
    fn invalid_status_never_becomes_a_valid_prefix() {
        for input in [
            "", "-1", "+0", " 1", "0 ", "1\n", "１", "256", "999", "0000", "1010", "0x1", "0..1",
            "1,2", "1\0", "1a",
        ] {
            assert_eq!(parse_exit_code(input), None, "{input:?}");
        }
    }
}
