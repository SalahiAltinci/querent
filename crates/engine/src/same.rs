//! Whether the database has stored what the user has typed. Digits that got lost have to show, so
//! nothing here goes through a `f64`.

use std::collections::BTreeMap;

use querent_sql::{Given, GivenKind, canonical_number};
use serde_json::value::RawValue;

pub fn is_same_value(given: &Given, stored: &str) -> bool {
    let typed = &given.text;
    // `char(5)` fills up with blanks.
    let rest = stored.strip_prefix(typed.as_str());
    if rest.is_some_and(|rest| rest.bytes().all(|byte| byte == b' ')) {
        return true;
    }
    match given.kind {
        GivenKind::Text => false,
        GivenKind::Number => is_same(canonical_number(typed), canonical_number(stored)),
        GivenKind::Json => is_same(canonical_json(typed), canonical_json(stored)),
    }
}

fn is_same(one: Option<String>, other: Option<String>) -> bool {
    one.is_some() && one == other
}

/// The same text for all ways to write a value, without the spaces and the order of the keys. Of a
/// key that comes twice, the last one counts, as for the databases.
fn canonical_json(text: &str) -> Option<String> {
    // Reading the whole refuses what is nested too deeply for the calls below.
    canonical(serde_json::from_str(text).ok()?)
}

fn canonical(value: &RawValue) -> Option<String> {
    let text = value.get();
    Some(match text.as_bytes().first()? {
        b'{' => {
            let parts: BTreeMap<String, &RawValue> = serde_json::from_str(text).ok()?;
            let parts: Option<Vec<String>> = parts
                .into_iter()
                .map(|(key, value)| Some(format!("{key:?}:{}", canonical(value)?)))
                .collect();
            format!("{{{}}}", parts?.join(","))
        }
        b'[' => {
            let parts: Vec<&RawValue> = serde_json::from_str(text).ok()?;
            let parts: Option<Vec<String>> = parts.into_iter().map(canonical).collect();
            format!("[{}]", parts?.join(","))
        }
        b'"' => format!("{:?}", serde_json::from_str::<String>(text).ok()?),
        b't' | b'f' | b'n' => text.to_owned(),
        _ => canonical_number(text)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_value_that_was_kept_is_the_same() {
        let is_same = |kind, text: &str, stored| {
            let text = text.to_owned();
            let column = 0;
            is_same_value(&Given { column, text, kind }, stored)
        };
        for (kind, typed, stored) in [
            (GivenKind::Text, "ab", "ab   "),
            (GivenKind::Number, "1.5", "1.50"),
            (GivenKind::Number, "NaN", "NaN"),
            (
                GivenKind::Json,
                r#"{"b":1.0,"a":["é"]}"#,
                r#"{"a": ["é"], "b": 1}"#,
            ),
            (GivenKind::Json, r#"{"a":1,"a":2}"#, r#"{"a": 2}"#),
        ] {
            assert!(is_same(kind, typed, stored), "{typed}");
        }
        for (kind, typed, stored) in [
            (GivenKind::Text, "ab", "AB"),
            (GivenKind::Text, "a\n", "a"),
            (GivenKind::Text, "a ", "a"),
            (GivenKind::Text, "007", "7"),
            (GivenKind::Number, "9007199254740993", "9007199254740992"),
            (GivenKind::Number, "1e500", "Inf"),
            (
                GivenKind::Json,
                "12345678901234567890123.10",
                "1.2345678901234568e22",
            ),
            (GivenKind::Json, r#"["1"]"#, "[1]"),
        ] {
            assert!(!is_same(kind, typed, stored), "{typed}");
        }
        let deep = "[".repeat(100_000);
        assert!(!is_same(GivenKind::Json, &deep, "[]"));
    }
}
