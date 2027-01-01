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

/// Writes out what looks like something else, for a text that somebody decides about: signs that
/// look like those of ASCII, blanks that aren't the usual one, and letters of another alphabet
/// among Latin ones. A word that is all in one alphabet stays as it is.
pub fn reveal(text: &str, show: impl Fn(char) -> String) -> String {
    let mut result = String::with_capacity(text.len());
    let mut word = String::new();
    let end_word = |word: &mut String, result: &mut String| {
        let has_latin = word.chars().any(is_latin);
        for c in word.drain(..) {
            if has_latin && !is_latin(c) && !c.is_numeric() {
                *result += &show(c);
            } else {
                result.push(c);
            }
        }
    };
    for c in text.chars() {
        if c.is_alphanumeric() {
            word.push(c);
            continue;
        }
        end_word(&mut word, &mut result);
        if is_look_alike(c) {
            result += &show(c);
        } else {
            result.push(c);
        }
    }
    end_word(&mut word, &mut result);
    result
}

fn is_latin(c: char) -> bool {
    c.is_alphabetic() && matches!(c, '\0'..='\u{24f}' | '\u{1e00}'..='\u{1eff}')
}

fn is_look_alike(c: char) -> bool {
    let is_other_blank = c.is_whitespace() && !matches!(c, ' ' | '\t' | '\n' | '\r');
    is_other_blank
        || matches!(
            c,
            // Blank patterns and fillers.
            '\u{2800}' | '\u{fe0e}' | '\u{fe0f}'
            // Quotes, commas and accents.
            | '\u{b4}' | '\u{2b9}'..='\u{2bf}' | '\u{2c8}' | '\u{2ca}'..='\u{2cb}'
            | '\u{2018}'..='\u{201f}' | '\u{2032}'..='\u{2037}' | '\u{a78c}' | '\u{3001}'
            // Semicolons and colons.
            | '\u{37e}' | '\u{204f}' | '\u{2236}' | '\u{a789}' | '\u{589}' | '\u{61b}'
            // Dashes and lines.
            | '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{2043}' | '\u{fe58}' | '\u{fe63}'
            // Slashes, stars, dots, bars, equals and brackets.
            | '\u{2044}' | '\u{2215}' | '\u{29f8}' | '\u{2217}' | '\u{204e}' | '\u{2024}'
            | '\u{2223}' | '\u{1c0}' | '\u{a78a}' | '\u{2e40}' | '\u{2768}'..='\u{2775}'
        )
        // The wide copies of all of ASCII.
        || matches!(c, '\u{ff01}'..='\u{ff5e}')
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_looks_like_something_else_is_written_out() {
        let shown = |text: &str| reveal(text, |c| format!("<{:x}>", c as u32));
        for (text, expected) in [
            ("\u{430}dmin", "<430>dmin"),
            ("1\u{37e} x", "1<37e> x"),
            ("a\u{a0}b\u{2800}", "a<a0>b<2800>"),
            ("it\u{2019}s", "it<2019>s"),
            ("\u{ff1d}", "<ff1d>"),
        ] {
            assert_eq!(shown(text), expected);
        }
        for text in [
            "Iğdır, 5 €",
            "Москва 2",
            "李小龙",
            "a\tb\r\n",
            "Größe: 3 °C",
        ] {
            assert_eq!(shown(text), text);
        }
    }
}
