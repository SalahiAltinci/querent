//! Compares numbers by their digits. A `f64` would lose those that the comparison is about.

/// The same text for all ways to write a number: `1.50`, `01.5` and `15e-1`. `None` for what is no
/// number, `NaN` and `Infinity` among it.
pub fn canonical_number(text: &str) -> Option<String> {
    let text = text.trim();
    let (sign, rest) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.strip_prefix('+').unwrap_or(text)),
    };
    let (number, exponent) = match rest.split_once(['e', 'E']) {
        Some((number, exponent)) => (number, exponent.parse::<i64>().ok()?),
        None => (rest, 0),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let digits = format!("{whole}{fraction}");
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let digits = digits.trim_start_matches('0');
    let kept = digits.trim_end_matches('0');
    if kept.is_empty() {
        return Some("0".to_owned());
    }
    // Of the last digit that counts.
    let place = i64::try_from(digits.len() - kept.len()).ok()?;
    let fraction = i64::try_from(fraction.len()).ok()?;
    let exponent = exponent.checked_add(place)?.checked_sub(fraction)?;
    Some(format!("{sign}{kept}e{exponent}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_the_same_whatever_way_they_are_written() {
        for (one, other) in [
            ("1.50", "1.5"),
            ("007", "7"),
            ("-1e3", "-1000.0"),
            ("0.00", "-0"),
            ("15e-1", "+1.5"),
            ("9.2233720368547758e+18", "9223372036854775800"),
        ] {
            assert_eq!(canonical_number(one), canonical_number(other), "{one}");
        }
        for (one, other) in [
            ("9007199254740993", "9007199254740992"),
            ("9223372036854775809", "9.2233720368547758e+18"),
            ("1", "-1"),
            ("1e2", "1e3"),
        ] {
            assert_ne!(canonical_number(one), canonical_number(other), "{one}");
        }
        for text in ["", "abc", "NaN", "1,5", "1e", ".", "--1", "1.2.3"] {
            assert_eq!(canonical_number(text), None, "{text}");
        }
    }
}
