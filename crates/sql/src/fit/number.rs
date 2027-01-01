//! Numbers as texts: what they are worth, digit by digit.

use std::borrow::Cow;

use super::{Misfit, Reason};

/// `digits` times ten to the power of `exponent`, without zeros at either end. No digits mean zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Number {
    pub negative: bool,
    pub digits: String,
    pub exponent: i64,
}

impl Number {
    /// `None` for what is no plain number, `NaN` among it.
    pub fn read(text: &str) -> Option<Self> {
        let (negative, rest) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text.strip_prefix('+').unwrap_or(text)),
        };
        let (number, exponent) = match rest.split_once(['e', 'E']) {
            Some((number, exponent)) => {
                let digits = exponent.trim_start_matches(['+', '-']);
                if digits.len() + 1 < exponent.len() || !is_digits(digits) {
                    return None;
                }
                (number, exponent.parse::<i64>().ok()?)
            }
            None => (rest, 0),
        };
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        let all = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        if whole.len() + fraction.len() == 0 || !all(whole) || !all(fraction) {
            return None;
        }
        let mut digits = format!("{whole}{fraction}");
        let mut exponent = exponent.checked_sub(i64::try_from(fraction.len()).ok()?)?;
        while digits.ends_with('0') {
            digits.pop();
            exponent = exponent.checked_add(1)?;
        }
        let digits = digits.trim_start_matches('0').to_owned();
        let is_zero = digits.is_empty();
        Some(Self {
            negative: negative && !is_zero,
            digits,
            exponent: if is_zero { 0 } else { exponent },
        })
    }

    /// Digits behind the point.
    pub fn fraction(&self) -> i64 {
        (-self.exponent).max(0)
    }

    /// Digits in front of the point, without zeros at the beginning. Negative for `0.001`.
    pub fn whole(&self) -> i64 {
        match self.digits.len() {
            0 => 0,
            length => (length as i64).saturating_add(self.exponent),
        }
    }

    /// Rounds to this many digits behind the point, halves away from zero as databases do.
    pub fn rounded(&self, places: i64) -> Self {
        let cut = (-self.exponent).saturating_sub(places);
        if cut <= 0 {
            return self.clone();
        }
        let length = self.digits.len() as i64;
        let zero = Self {
            negative: false,
            digits: String::new(),
            exponent: 0,
        };
        if cut > length {
            return zero;
        }
        let (kept, rest) = self.digits.split_at((length - cut) as usize);
        let mut kept = kept.as_bytes().to_vec();
        if rest.as_bytes()[0] >= b'5' {
            let mut at = kept.len();
            loop {
                if at == 0 {
                    kept.insert(0, b'1');
                    break;
                }
                at -= 1;
                if kept[at] == b'9' {
                    kept[at] = b'0';
                } else {
                    kept[at] += 1;
                    break;
                }
            }
        }
        let text = format!("{}e{}", String::from_utf8_lossy(&kept), -places);
        match Self::read(&text) {
            Some(mut number) if !number.digits.is_empty() => {
                number.negative = self.negative;
                number
            }
            _ => zero,
        }
    }

    /// Without an exponent. Only for numbers of a sensible size.
    pub fn plain(&self) -> String {
        if self.digits.is_empty() {
            return "0".to_owned();
        }
        let sign = if self.negative { "-" } else { "" };
        let zeros = |count: i64| "0".repeat(usize::try_from(count).unwrap_or(0).min(10_000));
        let whole = self.whole();
        if self.exponent >= 0 {
            format!("{sign}{}{}", self.digits, zeros(self.exponent))
        } else if whole <= 0 {
            format!("{sign}0.{}{}", zeros(-whole), self.digits)
        } else {
            let (before, behind) = self.digits.split_at(whole as usize);
            format!("{sign}{before}.{behind}")
        }
    }
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// Which mark stands in front of the fraction, and which between thousands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Numbers {
    /// `1234.50`, as databases write it. No mark between thousands.
    #[default]
    Point,
    /// `1.234,50`
    DecimalComma,
    /// `1,234.50`
    ThousandsComma,
}

impl Numbers {
    /// What a text is worth when it is read in this way, such as `1234` for `1.234`. `None` if it
    /// is no number then.
    pub fn read(self, value: &str) -> Option<String> {
        let read = Number::read(&plain(value, self).ok()?)?;
        Some(read.plain())
    }
}

/// Currencies, and what else people write next to a number.
const UNITS: [&str; 26] = [
    "€", "$", "£", "¥", "₺", "₽", "₹", "₩", "₴", "₪", "₫", "%", "EUR", "USD", "GBP", "TRY", "TL",
    "CHF", "JPY", "PLN", "SEK", "NOK", "DKK", "kr", "zł", "Kč",
];

/// What stands next to the digits in `99,90 €` or `$5`, and the number without it.
pub fn unit(value: &str) -> Option<(&'static str, &str)> {
    let value = value.trim();
    UNITS.into_iter().find_map(|unit| {
        let rest = value
            .strip_suffix(unit)
            .or_else(|| value.strip_prefix(unit))?;
        Some((unit, rest.trim()))
    })
}

/// Whether people would call this a number or an amount of money, in whatever form.
pub fn looks_like_one(value: &str) -> bool {
    let value = unit(value).map_or(value, |(_, rest)| rest).trim();
    // Telephone numbers begin with it.
    !value.starts_with('+')
        && [
            Numbers::Point,
            Numbers::DecimalComma,
            Numbers::ThousandsComma,
        ]
        .into_iter()
        .any(|numbers| plain(value, numbers).is_ok())
}

/// Reads a number as people write it. The error says why it is none.
pub fn plain(value: &str, numbers: Numbers) -> Result<Cow<'_, str>, Misfit> {
    let value = value.trim();
    let is_no_number = || {
        let shown = super::shortened(value);
        let why = match unit(value) {
            Some((unit, rest)) if rest.contains(|c: char| c.is_ascii_digit()) => {
                format!(", because of the `{unit}`")
            }
            _ => String::new(),
        };
        Err(Misfit::new(
            Reason::Number,
            format!("`{shown}` is no number{why}"),
        ))
    };
    let marks = match numbers {
        Numbers::Point => None,
        Numbers::DecimalComma => Some((',', '.')),
        Numbers::ThousandsComma => Some(('.', ',')),
    };
    let changed: Cow<'_, str> = match marks {
        Some((point, between)) if value.contains([',', '.']) => {
            let (whole, fraction) = match value.split_once(point) {
                Some((whole, fraction)) => (whole, Some(fraction)),
                None => (value, None),
            };
            // `1.234.567,89`: in every group but the first, there are three digits.
            let mut groups = whole.trim_start_matches(['-', '+']).split(between);
            let first = groups.next().unwrap_or_default();
            let mut has_groups = false;
            for group in groups {
                has_groups = true;
                if group.len() != 3 || !is_digits(group) {
                    return is_no_number();
                }
            }
            // `0.125` is no 125.
            if has_groups && (!(1..=3).contains(&first.len()) || first.starts_with('0')) {
                return is_no_number();
            }
            let whole = whole.replace(between, "");
            Cow::Owned(match fraction {
                Some(fraction) => format!("{whole}.{fraction}"),
                None => whole,
            })
        }
        _ => Cow::Borrowed(value),
    };
    if Number::read(&changed).is_none() {
        return is_no_number();
    }
    // `+5`, `.5` and `5.` mean the same everywhere without these.
    let bare = changed.trim_start_matches(['-', '+']);
    if changed.starts_with('+')
        || bare.starts_with('.')
        || bare.contains(".e")
        || bare.ends_with('.')
    {
        let sign = if changed.starts_with('-') { "-" } else { "" };
        let zero = if bare.starts_with('.') { "0" } else { "" };
        let bare = bare.trim_end_matches('.').replace(".e", "e");
        return Ok(Cow::Owned(format!("{sign}{zero}{bare}")));
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_keep_all_of_their_digits() {
        for (text, whole, fraction, plain) in [
            ("1.50", 1, 1, "1.5"),
            ("-007", 1, 0, "-7"),
            ("1e3", 4, 0, "1000"),
            ("1.25E-2", -1, 4, "0.0125"),
            ("-0.00", 0, 0, "0"),
            (
                "12345678901234567890.123",
                20,
                3,
                "12345678901234567890.123",
            ),
        ] {
            let number = Number::read(text).unwrap();
            assert_eq!(
                (number.whole(), number.fraction()),
                (whole, fraction),
                "{text}"
            );
            assert_eq!(number.plain(), plain);
        }
        for text in [
            "", ".", "-", "1e", "1e+", "1e++5", "0x1", "NaN", "1 2", "1_000", "٣",
        ] {
            assert_eq!(Number::read(text), None, "{text}");
        }
        assert!(Number::read("1e999999999999").is_some());
        assert!(Number::read("1e99999999999999999999").is_none());
    }

    #[test]
    fn halves_are_rounded_away_from_zero() {
        for (text, places, rounded) in [
            ("1.005", 2, "1.01"),
            ("-1.005", 2, "-1.01"),
            ("9.995", 2, "10"),
            ("0.004", 2, "0"),
            ("0.005", 2, "0.01"),
            ("-0.001", 2, "0"),
            ("150", -2, "200"),
            ("49", -2, "0"),
            ("1.5", 3, "1.5"),
        ] {
            assert_eq!(Number::read(text).unwrap().rounded(places).plain(), rounded);
        }
    }

    #[test]
    fn a_comma_is_a_point_only_when_somebody_says_so() {
        for (text, number) in [
            ("1,5", "1.5"),
            ("1.234,50", "1234.50"),
            ("-1.234.567", "-1234567"),
            ("12", "12"),
            (",5", "0.5"),
        ] {
            assert_eq!(
                plain(text, Numbers::DecimalComma).as_deref(),
                Ok(number),
                "{text}"
            );
        }
        for (text, number) in [
            ("1,234.50", "1234.50"),
            ("-1,234,567", "-1234567"),
            ("0.5", "0.5"),
            ("1234.5", "1234.5"),
        ] {
            assert_eq!(
                plain(text, Numbers::ThousandsComma).as_deref(),
                Ok(number),
                "{text}"
            );
        }
        for text in ["1,5", "0,125", "1,23.4", "1234,567.8", "1.234,5"] {
            assert!(plain(text, Numbers::ThousandsComma).is_err(), "{text}");
        }
        for text in ["1.5", "0.125", "1.23,4", "1234.567,8", "1,2,3", "1.234,5.6"] {
            assert!(plain(text, Numbers::DecimalComma).is_err(), "{text}");
        }
        for (text, number) in [
            ("1.5", "1.5"),
            (" 7 ", "7"),
            ("+.5", "0.5"),
            ("-5.", "-5"),
            ("1e5", "1e5"),
        ] {
            assert_eq!(plain(text, Numbers::Point).as_deref(), Ok(number), "{text}");
        }
        for (numbers, number) in [
            (Numbers::Point, Some("1.25")),
            (Numbers::DecimalComma, Some("1250")),
            (Numbers::ThousandsComma, Some("1.25")),
        ] {
            assert_eq!(numbers.read("1.250").as_deref(), number);
        }
        assert_eq!(Numbers::DecimalComma.read("1.25"), None);
        let error = plain("99,90 €", Numbers::DecimalComma).unwrap_err();
        assert_eq!(error.text, "`99,90 €` is no number, because of the `€`");
        for text in ["1.234,50", "1,234.5", "$5", "99,90 €", "12 %", "007"] {
            assert!(looks_like_one(text), "{text}");
        }
        for text in ["", "€", "+49 30 1234", "1.2.3", "192.168.0.1", "12,5o"] {
            assert!(!looks_like_one(text), "{text}");
        }
        for text in ["1,234.5", "$5", "5 €", "1 234", "", "inf"] {
            assert!(plain(text, Numbers::Point).is_err(), "{text}");
        }
    }
}
