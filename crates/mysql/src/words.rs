//! The first words of a statement, to tell apart what the driver has to treat differently. It
//! never decides whether a statement may write: the database does that.

/// What [`first_words`] gives for `/*! */`. Whether the server runs what is inside depends on its
/// version, so nothing can be told from there on.
pub const RUNS_MAYBE: &str = "/*!";

/// Up to `count` words in lower case, without the comments in front of and between them.
pub fn first_words(statement: &str, count: usize) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = statement;
    while words.len() < count {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '(');
        if rest.starts_with("/*!") || rest.starts_with("/*M!") {
            words.push(RUNS_MAYBE.to_owned());
            break;
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, after)| after);
        } else if rest.starts_with('#')
            || rest.starts_with("--")
                && rest[2..].starts_with(|c: char| c.is_ascii_whitespace() || c.is_ascii_control())
        {
            rest = rest.split_once('\n').map_or("", |(_, after)| after);
        } else {
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            if end == 0 {
                break;
            }
            words.push(rest[..end].to_ascii_lowercase());
            rest = &rest[end..];
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_dont_hide_the_first_word() {
        for text in [
            "call p()",
            "  /* a */ CALL p()",
            "-- a\ncall p()",
            "# a\n# b\ncall p()",
        ] {
            assert_eq!(first_words(text, 1), ["call"], "{text}");
        }
        for text in [
            "/*! call p() */",
            "/*!99999 select */ call p()",
            "/*M! x */",
        ] {
            assert_eq!(first_words(text, 1), [RUNS_MAYBE], "{text}");
        }
        assert_eq!(first_words("begin /* x */ not atomic", 3).len(), 3);
        assert!(first_words("--1", 1).is_empty());
    }
}
