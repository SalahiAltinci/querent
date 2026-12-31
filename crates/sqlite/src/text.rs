//! Finds where the first statement of a text ends, with the rules of SQLite for quotes and
//! comments.

use std::ffi::CString;

use rusqlite::ffi;

/// The first statement, and whether anything but blanks, comments and semicolons follows it.
///
/// The text is split before anything of it is prepared, because SQLite carries out some pragmas
/// while it prepares them.
pub fn first_statement(text: &str) -> (&str, bool) {
    let bytes = text.as_bytes();
    let mut at = 0;
    let mut first = true;
    let mut word_before = (0, 0);
    while at < bytes.len() {
        let byte = bytes[at];
        match byte {
            b'\'' | b'"' | b'`' | b'[' => {
                let close = if byte == b'[' { b']' } else { byte };
                at += 1;
                while at < bytes.len() && bytes[at] != close {
                    at += 1;
                }
                word_before = (0, 0);
                at += 1;
            }
            b'-' | b'/' if skip_comment(bytes, at).is_some() => {
                at = skip_comment(bytes, at).unwrap_or(at + 1);
            }
            b';' => {
                // Only a trigger goes on behind a semicolon, and ends with `end;`.
                let word = &bytes[word_before.0..word_before.1];
                if (first || word.eq_ignore_ascii_case(b"end")) && is_complete(&text[..=at]) {
                    return (&text[..=at], !is_blank(&bytes[at + 1..]));
                }
                first = false;
                word_before = (0, 0);
                at += 1;
            }
            _ if byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80 => {
                let start = at;
                while at < bytes.len()
                    && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_' || bytes[at] >= 0x80)
                {
                    at += 1;
                }
                word_before = (start, at);
            }
            _ => {
                if !byte.is_ascii_whitespace() {
                    word_before = (0, 0);
                }
                at += 1;
            }
        }
    }
    (text, false)
}

/// Where the comment at `at` ends, if one begins there.
fn skip_comment(bytes: &[u8], at: usize) -> Option<usize> {
    let rest = &bytes[at..];
    if rest.starts_with(b"--") {
        let end = rest.iter().position(|&b| b == b'\n');
        Some(end.map_or(bytes.len(), |end| at + end + 1))
    } else if rest.starts_with(b"/*") {
        let end = rest[2..].windows(2).position(|pair| pair == b"*/");
        Some(end.map_or(bytes.len(), |end| at + end + 4))
    } else {
        None
    }
}

/// Nothing that SQLite would run.
pub fn is_blank(bytes: &[u8]) -> bool {
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_whitespace() || bytes[at] == b';' {
            at += 1;
        } else if let Some(end) = skip_comment(bytes, at) {
            at = end;
        } else {
            return false;
        }
    }
    true
}

fn is_complete(text: &str) -> bool {
    let Ok(text) = CString::new(text) else {
        return false;
    };
    // SAFETY: the pointer is a string that ends with a zero and outlives the call, which only
    // reads it.
    unsafe { ffi::sqlite3_complete(text.as_ptr()) == 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_statement_is_found_however_it_hides() {
        for one in [
            "select 1",
            "select 1;",
            "select 1; -- and nothing\n /* else */ ;",
            "select ';', \";\", `;`, [;] from t",
            "select 1 -- ; delete from t",
            "select 1 /* ; delete from t */",
            "create trigger t after insert on a begin delete from b; delete from c; end",
            "create temp trigger t after insert on a begin select case when 1 then 2 end; end;",
        ] {
            assert!(!first_statement(one).1, "{one}");
        }
        for two in [
            "select 1; select 2",
            "select 1;pragma user_version = 3",
            "select '--'; delete from t",
            "select 1 - 1; delete from t",
            "create trigger t after insert on a begin delete from b; end; delete from a",
        ] {
            assert!(first_statement(two).1, "{two}");
        }
    }
}
