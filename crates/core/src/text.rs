//! Makes texts of others safe to show, to people and to AI agents.

/// Replaces what `is_bad` says and all characters that nobody can see, which could make a text look
/// like something else or hide a message in it.
pub fn escape(text: &str, is_bad: impl Fn(char) -> bool, show: impl Fn(char) -> String) -> String {
    let mut result = String::with_capacity(text.len());
    let mut before = None;
    for c in text.chars() {
        if is_bad(c) || is_invisible(c, before) {
            result += &show(c);
        } else {
            result.push(c);
        }
        before = Some(c);
    }
    result
}

/// Some invisible characters belong to normal text: the joiners in emoji and in the scripts of
/// Persian and India, and the selectors for a variant of the character before. They are fine
/// one at a time and after a character that isn't ASCII.
fn is_invisible(c: char, before: Option<char>) -> bool {
    match c {
        '\u{200c}' | '\u{200d}' => !before.is_some_and(|b| !b.is_ascii() && !is_joiner(b)),
        '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}' => {
            // As in the emoji of digits.
            let is_key = |b: char| b.is_ascii_digit() || matches!(b, '#' | '*');
            !before.is_some_and(|b| is_key(b) || !b.is_ascii() && !is_joiner(b) && !is_selector(b))
        }
        // Soft hyphen, Arabic letter mark, fillers of Hangul and Khmer, Mongolian separator.
        '\u{ad}'
        | '\u{34f}'
        | '\u{61c}'
        | '\u{115f}'
        | '\u{1160}'
        | '\u{17b4}'
        | '\u{17b5}'
        | '\u{180b}'..='\u{180f}'
        | '\u{3164}'
        | '\u{ffa0}' => true,
        // Spaces without width, marks and embeddings of direction, separators of lines.
        '\u{200b}'
        | '\u{200e}'
        | '\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{feff}'
        | '\u{fff0}'..='\u{fffb}'
        | '\u{1d173}'..='\u{1d17a}'
        // Tags, which can hide a whole ASCII text.
        | '\u{e0000}'..='\u{e00ff}'
        | '\u{e01f0}'..='\u{e0fff}' => true,
        _ => false,
    }
}

fn is_joiner(c: char) -> bool {
    matches!(c, '\u{200c}' | '\u{200d}')
}

fn is_selector(c: char) -> bool {
    matches!(c, '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
}
