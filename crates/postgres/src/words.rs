//! The first words of a statement. This is not what keeps an agent from writing, the read-only
//! transaction does that. It tells the few statements apart that control a transaction.

/// Up to `count` words from the beginning, in lower case. Comments don't count, and neither do
/// semicolons before the first word, because the server skips empty statements.
pub fn first_words(statement: &str, count: usize) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = statement;
    while words.len() < count {
        rest = skip_blank(rest, words.is_empty());
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii()))
            .unwrap_or(rest.len());
        if end == 0 {
            break;
        }
        words.push(rest[..end].to_ascii_lowercase());
        rest = &rest[end..];
    }
    words
}

pub fn first_word(statement: &str) -> String {
    first_words(statement, 1).pop().unwrap_or_default()
}

fn skip_blank(text: &str, semicolons: bool) -> &str {
    let mut rest = text;
    loop {
        // What the scanner of PostgreSQL takes for white space.
        rest = rest.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
        if let Some(comment) = rest.strip_prefix("--") {
            let end = comment.find(['\n', '\r']).unwrap_or(comment.len());
            rest = &comment[end..];
        } else if rest.starts_with("/*") {
            rest = skip_comment(rest);
        } else if semicolons && rest.starts_with(';') {
            rest = &rest[1..];
        } else {
            return rest;
        }
    }
}

/// Comments between `/*` and `*/` can contain others.
fn skip_comment(text: &str) -> &str {
    let mut depth = 0;
    let mut rest = text;
    loop {
        if let Some(inner) = rest.strip_prefix("/*") {
            depth += 1;
            rest = inner;
        } else if let Some(outer) = rest.strip_prefix("*/") {
            depth -= 1;
            rest = outer;
            if depth == 0 {
                return rest;
            }
        } else {
            let mut chars = rest.chars();
            if chars.next().is_none() {
                return rest;
            }
            rest = chars.as_str();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_words_are_found_behind_comments_and_empty_statements() {
        let words = |text| first_words(text, 2).join(" ");
        assert_eq!(
            words("/* a /* b */ begin */ ;; -- x\rPREPARE\x0c--\n/**/Transaction 'x'"),
            "prepare transaction"
        );
        assert_eq!(words("commit;"), "commit");
        assert_eq!(words("begin/**/work"), "begin work");
        assert_eq!(words("begin; select 1"), "begin");
        assert_eq!(words("beginä"), "beginä");
        assert_eq!(words("(select 1)"), "");
        assert_eq!(words("/* open /*"), "");
        assert_eq!(first_word(""), "");
    }
}
