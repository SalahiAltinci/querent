//! Talks to the person at the terminal.

use std::{
    fmt,
    fs::File,
    io::{self, BufRead, IsTerminal, Write},
    sync::{Mutex, PoisonError},
};

use querent_core::text::escape;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Whether somebody is there to answer a question.
pub fn can_ask() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// Whether somebody is there to type a passphrase. That comes from the terminal itself, so stdin
/// can be a file or a pipe.
pub fn can_ask_secret() -> bool {
    io::stderr().is_terminal() && File::open("/dev/tty").is_ok()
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

/// What has to be done before anything else is printed: a line that somebody has typed, and that
/// nothing has taken yet, is blanked. Every function here that prints does it first, so no message
/// can stand below such a line, whoever prints it and why.
static BEFORE_OUTPUT: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

/// Runs `blank` before the next output, unless `keep_line` is called before that.
pub fn blank_before_output(blank: impl FnOnce() + Send + 'static) {
    *BEFORE_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(blank));
}

/// The line that was typed may stay as it is.
pub fn keep_line() {
    BEFORE_OUTPUT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
}

pub fn blank_now() {
    let blank = BEFORE_OUTPUT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(blank) = blank {
        blank();
    }
}

pub fn write_out(text: fmt::Arguments<'_>) -> io::Result<()> {
    blank_now();
    match writeln!(io::stdout(), "{text}") {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

pub fn write_note(text: fmt::Arguments<'_>) {
    blank_now();
    let _ = writeln!(io::stderr(), "{text}");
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
    let question = format!("{} [y/N]", printable_lines(question));
    let question = match width() {
        Some(width) => wrap(&question, width),
        None => question,
    };
    let answer = ask(&format!("{question} "))?.unwrap_or_default();
    Ok(matches!(answer.as_str(), "y" | "Y" | "yes"))
}

/// Asks for a line, without the blanks around it. `None` at the end of the input. What was typed
/// before the question was there is thrown away: nobody can have meant it as the answer.
pub fn ask(question: &str) -> io::Result<Option<String>> {
    blank_now();
    forget_typed();
    write!(io::stderr(), "{question}")?;
    let mut answer = Vec::new();
    if io::stdin().lock().read_until(b'\n', &mut answer)? == 0 {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8_lossy(answer.trim_ascii()).into_owned(),
    ))
}

/// Throws away what was typed and nobody has read yet.
pub fn forget_typed() {
    // SAFETY: only takes numbers. For anything but a terminal it fails and changes nothing.
    unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
}

/// The start of a line that nobody may overlook, in red where the terminal shows colors.
pub fn alarm(text: &str) -> String {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
    let is_dumb = std::env::var_os("TERM").is_some_and(|value| value == "dumb");
    if no_color || is_dumb || !io::stderr().is_terminal() {
        return text.to_owned();
    }
    format!("\x1b[1;31m{text}\x1b[0m")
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

/// Whether somebody is typing something that the terminal doesn't show.
pub fn is_asking_for_secret() -> bool {
    let mut modes = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: the pointer is valid for writing, and is read only when the call has worked.
    unsafe {
        libc::tcgetattr(libc::STDIN_FILENO, modes.as_mut_ptr()) == 0
            && modes.assume_init().c_lflag & libc::ECHO == 0
    }
}

/// How many columns the terminal has.
pub fn columns() -> usize {
    width().unwrap_or(80)
}

/// Without a line break at the end, for a text that moves the cursor itself.
pub fn write_as_is(text: &str) {
    blank_now();
    let mut error = io::stderr().lock();
    let _ = error.write_all(text.as_bytes());
    let _ = error.flush();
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

/// The margin in front of what a server, a file or a plan says.
pub const MARGIN: &str = "     | ";
/// The same for what `ssh` says.
pub const SSH_MARGIN: &str = "  ssh: ";

/// Text from outside, such as what a server, a file or a plan says, ready to be printed: what
/// can't be seen is made visible, and every line begins with the margin, so that none of it can
/// pose as a line of Querent's own. `wrap` keeps the margin on every row that a narrow terminal
/// needs. All such text goes through here.
pub fn set_apart(text: &str) -> String {
    set_behind(MARGIN, text)
}

pub fn set_behind(margin: &str, text: &str) -> String {
    let text = printable_lines(text);
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| format!("{margin}{line}"))
        .collect();
    lines.join("\n")
}

/// The width in columns of the terminal behind a standard stream, or `None` when there is none
/// that tells it.
fn width_of(file: libc::c_int) -> Option<usize> {
    let size = size_of(file)?;
    (size.ws_col > 0).then_some(usize::from(size.ws_col))
}

/// How many rows the terminal has that shows the errors and questions.
pub fn rows() -> Option<usize> {
    let size = size_of(libc::STDERR_FILENO)?;
    (size.ws_row > 0).then_some(usize::from(size.ws_row))
}

fn size_of(file: libc::c_int) -> Option<libc::winsize> {
    let mut size = std::mem::MaybeUninit::<libc::winsize>::zeroed();
    // SAFETY: the pointer is valid for writing one `winsize`, and it is read only when the call
    // has worked. All zeros is a valid `winsize`.
    unsafe {
        if libc::ioctl(file, libc::TIOCGWINSZ, size.as_mut_ptr()) != 0 {
            return None;
        }
        Some(size.assume_init())
    }
}

/// The width of the terminal that shows the errors and questions.
pub fn width() -> Option<usize> {
    width_of(libc::STDERR_FILENO)
}

/// Prints to stderr, broken by Querent where the terminal would break.
pub fn note_wrapped(text: &str) {
    match width() {
        Some(width) => write_note(format_args!("{}", wrap(text, width))),
        None => write_note(format_args!("{text}")),
    }
}

/// The same for stdout. To a pipe or a file nothing is broken.
pub fn out_wrapped(text: &str) -> io::Result<()> {
    match width_of(libc::STDOUT_FILENO) {
        Some(width) => write_out(format_args!("{}", wrap(text, width))),
        None => write_out(format_args!("{text}")),
    }
}

/// Prints a line to stdout whose rows after the first are indented.
pub fn out_hanging(line: &str, indent: usize) -> io::Result<()> {
    match width_of(libc::STDOUT_FILENO) {
        Some(width) if line.width() > width => {
            let next = " ".repeat(indent.min(width / 2));
            write_out(format_args!("{}", words("", &next, line, width)))
        }
        _ => write_out(format_args!("{line}")),
    }
}

/// Breaks text between words, to rows of at most `width` columns. A line that begins with a
/// margin has it on every row. A line with an indent keeps it, also when a word is longer than a
/// row. Only a word at the beginning of a line stays in one piece: that is Querent's own.
pub fn wrap(text: &str, width: usize) -> String {
    text.split('\n')
        .map(|line| match margin_of(line) {
            _ if line.width() <= width => line.to_owned(),
            Some(margin) => behind_margin(margin, &line[margin.len()..], width),
            None => {
                let indent = line.len() - line.trim_start_matches(' ').len();
                let indent = " ".repeat(indent.min(width / 2));
                words(&indent, &indent, line.trim_start_matches(' '), width)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Wraps the text of a question. It can hold a value from a file in its brackets, so every row
/// after the first has an indent.
pub fn wrap_label(label: &str, width: usize) -> String {
    if label.width() <= width {
        return label.to_owned();
    }
    words("", "  ", label, width)
}

/// The margin that stands in front of what comes from outside, such as `   2 | `.
fn margin_of(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix(SSH_MARGIN) {
        return Some(&line[..line.len() - rest.len()]);
    }
    let at = line.find("| ")?;
    let before = &line[..at];
    let is_margin = before.len() <= 6 && before.chars().all(|c| c == ' ' || c.is_ascii_digit());
    is_margin.then(|| &line[..at + 2])
}

/// Text from outside keeps its blanks. A line with a number and the mark below it are cut at the
/// same column, so that the mark stays under its place.
fn behind_margin(margin: &str, text: &str, width: usize) -> String {
    let next = match margin.strip_suffix("| ") {
        Some(number) => format!("{}| ", " ".repeat(number.len())),
        None => margin.to_owned(),
    };
    let keeps_columns = margin.chars().any(|c| c.is_ascii_digit()) || text.trim_start() == "^";
    let mut rows = Vec::new();
    let (mut margin, mut text) = (margin, text);
    loop {
        let room = width.saturating_sub(margin.width()).max(2);
        if text.width() <= room {
            rows.push(format!("{margin}{text}"));
            return rows.join("\n");
        }
        let fits = start_that_fits(text, room);
        let cut = match text[..fits].rfind(' ') {
            Some(blank) if blank > 0 && !keeps_columns => blank + 1,
            _ => fits,
        };
        rows.push(format!("{margin}{}", &text[..cut]));
        (margin, text) = (&next, &text[cut..]);
    }
}

/// How many bytes at the start of a text fit into the columns, at least one character.
fn start_that_fits(text: &str, room: usize) -> usize {
    let mut used = 0;
    let too_far = text.char_indices().find(|(_, c)| {
        used += c.width().unwrap_or(0);
        used > room
    });
    match too_far {
        Some((0, c)) => c.len_utf8(),
        Some((at, _)) => at,
        None => text.len(),
    }
}

fn words(first: &str, next: &str, text: &str, width: usize) -> String {
    let room = width.saturating_sub(next.width()).max(2);
    let mut lines = Vec::new();
    let mut current = first.to_owned();
    let mut is_empty = true;
    for word in text.split(' ').filter(|word| !word.is_empty()) {
        for (part, is_joined) in parts(word, !next.is_empty(), room) {
            let space = usize::from(!is_empty && !is_joined);
            if current.width() + space + part.width() > width && !is_empty {
                lines.push(std::mem::replace(&mut current, next.to_owned()));
                is_empty = true;
            }
            if !is_empty && !is_joined {
                current.push(' ');
            }
            current += part;
            is_empty = false;
        }
    }
    lines.push(current);
    lines.join("\n")
}

/// A path or a name that is longer than a row is broken behind its `/`, or its `.`, so that the
/// terminal doesn't break inside of a name. With `may_cut`, what is still longer is cut, so that
/// no row lacks the indent. The flag says that a part goes on the one before.
fn parts(word: &str, may_cut: bool, room: usize) -> Vec<(&str, bool)> {
    if word.width() <= room {
        return vec![(word, false)];
    }
    let mark = if word.contains('/') { '/' } else { '.' };
    let mut parts = Vec::new();
    for mut piece in word.split_inclusive(mark) {
        while may_cut && piece.width() > room {
            let fits = start_that_fits(piece, room);
            parts.push((&piece[..fits], !parts.is_empty()));
            piece = &piece[fits..];
        }
        parts.push((piece, !parts.is_empty()));
    }
    parts
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Also the text of a hostile server, which must never begin a row without the margin.
        #[test]
        fn wrapped_lines_fit_and_keep_their_margin(
            text in "[a-z/. 漢é^]{0,80}", width in 10usize..60,
        ) {
            let line = set_apart(&text);
            for row in wrap(&line, width).split('\n') {
                prop_assert!(row.width() <= width.max(line.width().min(width)), "{row}");
                prop_assert!(row.starts_with("     | "), "{row}");
            }
        }

        #[test]
        fn an_indented_line_keeps_its_indent(
            text in "[a-z/. ]{1,80}", width in 10usize..60,
        ) {
            for row in wrap(&format!("  {text}"), width).split('\n') {
                prop_assert!(row.width() <= width, "{row:?}");
                prop_assert!(row.starts_with("  "), "{row:?}");
            }
        }
    }

    #[test]
    fn lines_break_between_words_and_margins_stay() {
        assert_eq!(wrap("one two three", 7), "one two\nthree");
        assert_eq!(wrap("  one two three", 9), "  one two\n  three");
        assert_eq!(
            wrap("see /a/long/path/to/it now", 10),
            "see /a/\nlong/path/\nto/it now"
        );
        // What comes from outside has its margin on every row, also within a word.
        assert_eq!(
            wrap("     | abc  defghijklmnop", 13),
            "     | abc  \n     | defghi\n     | jklmno\n     | p"
        );
        // A numbered line and the mark below it stay in step.
        assert_eq!(
            wrap("   2 | abc defghij\n     |         ^", 12),
            "   2 | abc d\n     | efghi\n     | j\n     |      \n     |    ^"
        );
        // A word that is longer than a row of an indented line is cut, with the indent.
        assert_eq!(wrap("  abcdefghijkl", 8), "  abcdef\n  ghijkl");
        assert_eq!(wrap_label("Host [a b c]:", 9), "Host [a b\n  c]:");
    }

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
