//! Compares numbers by their digits. A `f64` would lose those that the comparison is about.

use std::cmp::Ordering;

/// What a number is, whatever way it is written.
struct Number {
    negative: bool,
    /// Without zeros at both ends. Nothing for 0.
    digits: String,
    /// The place of the last digit, such as 2 for hundreds.
    exponent: i64,
}

fn read(text: &str) -> Option<Number> {
    let text = text.trim();
    let (negative, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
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
    let place = i64::try_from(digits.len() - kept.len()).ok()?;
    let fraction = i64::try_from(fraction.len()).ok()?;
    Some(Number {
        negative,
        digits: kept.to_owned(),
        exponent: exponent.checked_add(place)?.checked_sub(fraction)?,
    })
}

/// The same text for all ways to write a number: `1.50`, `01.5` and `15e-1`. `None` for what is no
/// number, `NaN` and `Infinity` among it.
pub fn canonical_number(text: &str) -> Option<String> {
    let Number {
        negative,
        digits,
        exponent,
    } = read(text)?;
    if digits.is_empty() {
        return Some("0".to_owned());
    }
    let sign = if negative { "-" } else { "" };
    Some(format!("{sign}{digits}e{exponent}"))
}

/// Which of two numbers is larger. `None` when one is none.
pub fn compare_numbers(one: &str, other: &str) -> Option<Ordering> {
    let (one, other) = (read(one)?, read(other)?);
    let sign = |number: &Number| match (number.digits.is_empty(), number.negative) {
        (true, _) => 0,
        (false, true) => -1,
        (false, false) => 1,
    };
    let by_sign = sign(&one).cmp(&sign(&other));
    if by_sign != Ordering::Equal || sign(&one) == 0 {
        return Some(by_sign);
    }
    // The place of the first digit.
    let size = |number: &Number| {
        let length = i64::try_from(number.digits.len()).ok()?;
        number.exponent.checked_add(length)
    };
    let by_size = size(&one)?.cmp(&size(&other)?);
    let by_digits = by_size.then_with(|| one.digits.cmp(&other.digits));
    Some(if one.negative {
        by_digits.reverse()
    } else {
        by_digits
    })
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

    #[test]
    fn numbers_are_compared_by_all_their_digits() {
        let ordered = [
            "-1e400",
            "-9223372036854775809",
            "-9223372036854775808",
            "-1.50",
            "-1.05",
            "-0.001",
            "0",
            "1e-400",
            "0.1",
            "0.10000000000000000001",
            "9",
            "10",
            "9007199254740992",
            "9007199254740993",
            "1e20",
        ];
        for (at, one) in ordered.iter().enumerate() {
            for (other_at, other) in ordered.iter().enumerate() {
                let found = compare_numbers(one, other);
                assert_eq!(found, Some(at.cmp(&other_at)), "{one} {other}");
            }
        }
        assert_eq!(compare_numbers("-0.0", "0"), Some(Ordering::Equal));
        assert_eq!(compare_numbers("1.50", "15e-1"), Some(Ordering::Equal));
        assert_eq!(compare_numbers("NaN", "1"), None);
    }
}
