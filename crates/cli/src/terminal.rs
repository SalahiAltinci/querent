//! Talks to the person at the terminal.

use std::io::{self, BufRead, IsTerminal, Write};

use querent_core::Secret;

/// Whether somebody is there to answer a question.
pub fn can_ask() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// Asks without showing what is typed.
pub fn ask_secret(question: &str) -> io::Result<Secret> {
    rpassword::prompt_password(question).map(Secret::new)
}

/// Asks a question whose answer is no, unless the person says yes.
pub fn confirm(question: &str) -> io::Result<bool> {
    eprint!("{question} [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Shows control characters instead of sending them. A text from a database could otherwise
/// move the cursor, change the title of the window or worse.
pub fn printable(text: &str) -> String {
    escape(text, char::is_control)
}

/// The same, but leaves line breaks alone.
pub fn printable_lines(text: &str) -> String {
    escape(text, |c| c.is_control() && c != '\n')
}

fn escape(text: &str, is_bad: impl Fn(char) -> bool) -> String {
    let mut result = String::with_capacity(text.len());
    for c in text.chars() {
        // The two marks that turn the direction of the text around can make it look like
        // something else.
        if is_bad(c) || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            result.extend(c.escape_default());
        } else {
            result.push(c);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_become_visible() {
        assert_eq!(printable("a\x1b[2Jb\nc\tü"), "a\\u{1b}[2Jb\\nc\\tü");
        assert_eq!(printable_lines("a\nb\r"), "a\nb\\r");
        assert_eq!(printable("a\u{202e}b"), "a\\u{202e}b");
    }
}
