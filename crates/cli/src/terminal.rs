//! Talks to the person at the terminal.

use std::{
    fmt,
    fs::File,
    io::{self, BufRead, IsTerminal, Write},
};

use querent_core::Secret;

use crate::hidden::Hidden;

/// Whether somebody is there to answer a question.
pub fn can_ask() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// Whether somebody is there to type a passphrase. That comes from the terminal itself, so stdin
/// can be a file or a pipe.
pub fn can_ask_secret() -> bool {
    io::stderr().is_terminal() && File::open("/dev/tty").is_ok()
}

/// Asks one question without showing what is typed.
pub fn ask_secret(question: &str) -> io::Result<Secret> {
    Hidden::new()?.ask(question)
}

/// Like `println!`, but returns errors instead of ending the program with them. When nobody
/// reads any more, as with `| head`, that is none.
macro_rules! out {
    ($($text:tt)*) => {
        $crate::terminal::write_out(format_args!($($text)*))
    };
}

/// Like `eprintln!`, but goes on when nobody can read it.
macro_rules! note {
    ($($text:tt)*) => {
        $crate::terminal::write_note(format_args!($($text)*))
    };
}

pub(crate) use {note, out};

pub fn write_out(text: fmt::Arguments<'_>) -> io::Result<()> {
    match writeln!(io::stdout(), "{text}") {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

pub fn write_note(text: fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr(), "{text}");
}

/// Asks a question. Ctrl-D is an error, because an empty answer often means "as it is".
pub fn ask(question: &str) -> io::Result<String> {
    loop {
        write!(io::stderr(), "{question}")?;
        let mut answer = Vec::new();
        if io::stdin().lock().read_until(b'\n', &mut answer)? == 0 {
            note!("");
            return Err(end_of_input());
        }
        match str::from_utf8(&answer) {
            Ok(answer) => return Ok(answer.trim().to_owned()),
            Err(_) => note!("  {NOT_UTF8}"),
        }
    }
}

/// For a terminal that is set to another encoding.
pub const NOT_UTF8: &str = "this is not UTF-8 text, please type it again";

pub fn end_of_input() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the input has ended, nothing was changed",
    )
}

/// Asks a question whose answer is no, unless the person says yes.
pub fn confirm(question: &str) -> io::Result<bool> {
    write!(io::stderr(), "{question} [y/N] ")?;
    let mut answer = Vec::new();
    io::stdin().lock().read_until(b'\n', &mut answer)?;
    Ok(matches!(answer.trim_ascii(), b"y" | b"Y" | b"yes"))
}

/// Shows characters that nobody can see instead of sending them: control characters, which could
/// move the cursor, change the title of the window or worse, and those that are invisible or
/// turn the direction of the text around, which could make it look like something else.
pub fn printable(text: &str) -> String {
    escape(text, |c| c.is_control(), rust_escape)
}

/// The same, but leaves line breaks alone.
pub fn printable_lines(text: &str) -> String {
    escape(text, |c| c.is_control() && c != '\n', rust_escape)
}

/// A text of somebody else in quotes, so that it can't pose as a part of the sentence.
pub fn quoted(text: &str) -> String {
    let text = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{}\"", printable(&text))
}

/// The same as TOML, on one line whatever is in it.
pub fn toml_text(text: &str) -> String {
    let is_bad = |c: char| c.is_control() || matches!(c, '"' | '\\');
    let escaped = escape(text, is_bad, |c| match c {
        '"' | '\\' => format!("\\{c}"),
        c => format!("\\U{:08X}", u32::from(c)),
    });
    format!("\"{escaped}\"")
}

fn rust_escape(c: char) -> String {
    c.escape_default().to_string()
}

fn escape(text: &str, is_bad: impl Fn(char) -> bool, show: impl Fn(char) -> String) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_become_visible() {
        assert_eq!(printable("a\x1b[2Jb\nc\tü"), "a\\u{1b}[2Jb\\nc\\tü");
        assert_eq!(printable_lines("a\nb\r"), "a\nb\\r");
        assert_eq!(quoted("a\"\\\n"), r#""a\"\\\n""#);
    }

    #[test]
    fn invisible_characters_become_visible() {
        let hidden = "\u{ad}\u{34f}\u{61c}\u{200b}\u{200e}\u{200f}\u{2028}\u{2029}\u{202e}\u{2060}\
                      \u{2066}\u{3164}\u{feff}\u{e0041}\u{e007f}";
        for c in hidden.chars() {
            let expected = format!("ü{}b", c.escape_default());
            assert_eq!(printable(&format!("ü{c}b")), expected);
        }
        // Nor can those that are allowed carry a message or separate two names that look alike.
        for (text, expected) in [
            ("ad\u{200d}min", "ad\\u{200d}min"),
            ("a\u{fe0f}", "a\\u{fe0f}"),
            ("ü\u{200d}\u{200c}", "ü\u{200d}\\u{200c}"),
            ("ü\u{fe01}\u{fe02}", "ü\u{fe01}\\u{fe02}"),
        ] {
            assert_eq!(printable(text), expected);
        }
    }

    #[test]
    fn normal_text_stays_as_it_is() {
        for text in [
            "Iğdır, İstanbul, Şırnak",
            "e\u{301}",
            "العربية",
            "می\u{200c}خواهم",
            "क्\u{200d}ष",
            "שלום",
            "李小龙",
            "👩\u{200d}👩\u{200d}👧",
            "❤\u{fe0f}\u{200d}🔥",
            "👋🏽 1\u{fe0f}\u{20e3}",
            "葛\u{e0100}",
        ] {
            assert_eq!(printable(text), text);
        }
    }
}
