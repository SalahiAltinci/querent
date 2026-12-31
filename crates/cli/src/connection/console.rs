//! The terminal as the questions of `connection add`, `edit` and `import` see it: a line editor of
//! its own, so that Up can go back and Esc can leave, and text that never breaks in the middle of
//! a word, also in the small window of an editor.

use std::io::{self, Read, Write};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use zeroize::Zeroizing;

use crate::{
    hidden::Hidden,
    terminal::{end_of_input, printable},
};

/// The room that an answer needs next to its question, or it goes into the line below: a free
/// text, one of the choices, and nothing for what isn't shown.
const ROOM: usize = 24;
const SHORT: usize = 8;
const HIDDEN: usize = 0;
/// How long after Esc the rest of an arrow key can follow, also over a slow connection.
const ESCAPE: i32 = 100;

/// What the person did instead of, or with, an answer.
pub enum Reply {
    /// The line, when Enter was pressed.
    Line(Zeroizing<String>),
    /// Up: the question before, please.
    Back,
    /// Esc or Ctrl-C.
    Leave,
}

/// Holds the terminal from the first question to the last, so that nothing that is typed ahead
/// gets lost or shown.
pub struct Console {
    terminal: Hidden,
}

/// The width of the terminal in columns, or `None` when there is no terminal to ask.
pub fn width() -> Option<usize> {
    let mut size = std::mem::MaybeUninit::<libc::winsize>::zeroed();
    // SAFETY: the pointer is valid for writing one `winsize`, and it is read only when the call
    // has worked. All zeros is a valid `winsize`.
    let size = unsafe {
        if libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, size.as_mut_ptr()) != 0 {
            return None;
        }
        size.assume_init()
    };
    (size.ws_col > 0).then_some(usize::from(size.ws_col))
}

/// Breaks text between words, to lines of at most `width` columns. A line that begins with a
/// margin keeps it on every row, so that text of a database can't pose as the words of Querent.
/// A word that is longer than a line stays in one piece, except behind a margin.
pub fn wrap(text: &str, width: usize) -> String {
    text.split('\n')
        .map(|line| wrap_line(line, width))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The margin that `querent run` puts in front of what a database says, such as `   2 | `.
fn margin_of(line: &str) -> Option<&str> {
    let at = line.find("| ")?;
    let before = &line[..at];
    let is_margin = before.len() <= 6 && before.chars().all(|c| c == ' ' || c.is_ascii_digit());
    is_margin.then(|| &line[..at + 2])
}

fn wrap_line(line: &str, width: usize) -> String {
    if line.width() <= width {
        return line.to_owned();
    }
    let margin = margin_of(line);
    let (first, rest) = match margin {
        Some(margin) => (margin.to_owned(), &line[margin.len()..]),
        None => {
            let indent = line.len() - line.trim_start_matches(' ').len();
            (
                " ".repeat(indent.min(width / 2)),
                line.trim_start_matches(' '),
            )
        }
    };
    // Behind a margin, the rows below have the same one without a line number.
    let next = match margin {
        Some(margin) => format!("{}| ", " ".repeat(margin.len() - 2)),
        None => first.clone(),
    };
    let mut lines = Vec::new();
    let mut current = first.clone();
    let mut is_empty = true;
    let room = width.saturating_sub(first.width());
    let words = rest.split(' ').filter(|word| !word.is_empty());
    for (word, is_part) in words.flat_map(|word| parts(word, margin.is_none(), room)) {
        let space = usize::from(!is_empty && !is_part);
        if current.width() + space + word.width() > width && !is_empty {
            lines.push(std::mem::replace(&mut current, next.clone()));
            is_empty = true;
        }
        if !is_empty && !is_part {
            current.push(' ');
        }
        current += word;
        is_empty = false;
        // A database could otherwise begin a row without the margin.
        while margin.is_some() && current.width() > width && width > next.width() {
            let mut used = 0;
            let cut = current
                .char_indices()
                .find(|(_, c)| {
                    used += c.width().unwrap_or(0);
                    used > width
                })
                .map_or(current.len(), |(at, _)| at);
            let tail = current.split_off(cut);
            lines.push(std::mem::replace(&mut current, next.clone() + &tail));
        }
    }
    lines.push(current);
    lines.join("\n")
}

/// A path or a name that is longer than a line is broken behind its `/`, or its `.`, so that the
/// terminal doesn't break inside of a name. The flag says that a part goes on the one before.
fn parts(word: &str, may_split: bool, room: usize) -> Vec<(&str, bool)> {
    if !may_split || word.width() <= room {
        return vec![(word, false)];
    }
    let mark = if word.contains('/') { '/' } else { '.' };
    let pieces = word.split_inclusive(mark).enumerate();
    pieces.map(|(at, piece)| (piece, at > 0)).collect()
}

/// Prints to stderr, broken between words.
pub fn say(text: &str) {
    let text = match width() {
        Some(width) => wrap(text, width),
        None => text.to_owned(),
    };
    let _ = writeln!(io::stderr(), "{text}");
}

/// The line that is being typed.
struct Line<'a> {
    prefix: String,
    /// Columns for the answer, unlimited without a terminal that tells its width.
    room: usize,
    text: Zeroizing<Vec<char>>,
    cursor: usize,
    /// Whether what is typed is shown.
    shown: bool,
    out: &'a mut io::Stderr,
}

/// The part of the answer that fits, and how far the cursor is from its end. A line never wraps,
/// so that it can be drawn again, and a long address doesn't fill the screen.
fn window(text: &[char], cursor: usize, room: usize) -> (String, usize) {
    let width = |part: &[char]| -> usize { part.iter().map(|c| c.width().unwrap_or(0)).sum() };
    let shown = |part: &[char]| -> String { part.iter().collect() };
    if width(text) <= room {
        return (shown(text), width(&text[cursor..]));
    }
    // As much in front of the cursor as fits, then as much behind it. One column of the room is
    // for the `…` of what follows, if something does.
    let before = room - usize::from(cursor < text.len());
    let mut start = cursor;
    while start > 0 && width(&text[start - 1..cursor]) < before {
        start -= 1;
    }
    let mut end = cursor;
    let mut head = width(&text[start..cursor]) + usize::from(start > 0);
    while end < text.len() {
        let next = text[end].width().unwrap_or(0);
        let more = usize::from(end + 1 < text.len());
        if head + next + more > room {
            break;
        }
        head += next;
        end += 1;
    }
    let mut part = String::new();
    if start > 0 {
        part.push('…');
    }
    part += &shown(&text[start..end]);
    let mut behind = width(&text[cursor..end]);
    if end < text.len() {
        part.push('…');
        behind += 1;
    }
    (part, behind)
}

impl Line<'_> {
    fn draw(&mut self) -> io::Result<()> {
        if !self.shown {
            return Ok(());
        }
        let (part, behind) = window(&self.text, self.cursor, self.room);
        write!(self.out, "\r{}{part}\x1b[K", self.prefix)?;
        if behind > 0 {
            write!(self.out, "\x1b[{behind}D")?;
        }
        self.out.flush()
    }

    /// Draws the line again without the password, if there is one to see, before it stays.
    fn hide_password(&mut self, mask: &dyn Fn(&str) -> Option<String>) -> io::Result<()> {
        let text = Zeroizing::new(self.text.iter().collect::<String>());
        if let Some(masked) = mask(&text) {
            self.text = Zeroizing::new(printable(&masked).chars().collect());
            // Of a long one the beginning says most: the kind and the user.
            let width: usize = self.text.iter().map(|c| c.width().unwrap_or(0)).sum();
            self.cursor = if width <= self.room {
                self.text.len()
            } else {
                0
            };
            self.draw()?;
        }
        Ok(())
    }

    fn insert(&mut self, c: char) -> io::Result<()> {
        self.text.insert(self.cursor, c);
        self.cursor += 1;
        let width: usize = self.text.iter().map(|c| c.width().unwrap_or(0)).sum();
        // Writing the one character keeps what a person copies from the screen in one piece.
        if self.shown && self.cursor == self.text.len() && width <= self.room {
            write!(self.out, "{c}")?;
            return self.out.flush();
        }
        self.draw()
    }

    fn remove(&mut self, from: usize, to: usize) -> io::Result<()> {
        self.text.drain(from..to);
        self.cursor = from;
        self.draw()
    }

    fn move_to(&mut self, cursor: usize) -> io::Result<()> {
        self.cursor = cursor.min(self.text.len());
        self.draw()
    }

    /// Ctrl-W: the word in front of the cursor.
    fn word_start(&self) -> usize {
        let before = &self.text[..self.cursor];
        let end = before
            .iter()
            .rposition(|c| *c != ' ')
            .map_or(0, |at| at + 1);
        before[..end]
            .iter()
            .rposition(|c| *c == ' ')
            .map_or(0, |at| at + 1)
    }
}

enum Key {
    Char(char),
    /// A byte that is no part of a text in UTF-8.
    Invalid,
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Up,
    Escape,
    Interrupt,
    EndOfInput,
    ClearBefore,
    ClearAfter,
    DeleteWord,
    Other,
}

impl Console {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            terminal: Hidden::for_editing()?,
        })
    }

    /// Asks for one line. `mask` changes what stays on the screen afterwards.
    pub fn ask(&mut self, label: &str, mask: impl Fn(&str) -> Option<String>) -> io::Result<Reply> {
        self.line(label, ROOM, &mask)
    }

    /// Asks for one of a few short answers.
    pub fn ask_short(&mut self, label: &str) -> io::Result<Reply> {
        self.line(label, SHORT, &|_| None)
    }

    /// Asks for one line without showing what is typed.
    pub fn ask_secret(&mut self, label: &str) -> io::Result<Reply> {
        self.line(label, HIDDEN, &|_| None)
    }

    /// Asks a question that takes yes or no. `None` for Up, and `Some(None)` for leaving.
    pub fn confirm(&mut self, question: &str, is_yes: bool) -> io::Result<Option<Option<bool>>> {
        let choices = if is_yes { "[Y/n]" } else { "[y/N]" };
        loop {
            let answer = match self.ask_short(&format!("{question} {choices}"))? {
                Reply::Line(answer) => answer,
                Reply::Back => return Ok(None),
                Reply::Leave => return Ok(Some(None)),
            };
            match answer.trim().to_ascii_lowercase().as_str() {
                "" => return Ok(Some(Some(is_yes))),
                "y" | "yes" => return Ok(Some(Some(true))),
                "n" | "no" => return Ok(Some(Some(false))),
                _ => say("  please answer with yes or no"),
            }
        }
    }

    /// Asks until the line is a text.
    fn line(
        &mut self,
        label: &str,
        needed: usize,
        mask: &dyn Fn(&str) -> Option<String>,
    ) -> io::Result<Reply> {
        loop {
            if let Some(reply) = self.line_once(label, needed, mask)? {
                return Ok(reply);
            }
            say("  this is not UTF-8 text, please type it again");
        }
    }

    /// `None` when what was typed is no text.
    fn line_once(
        &mut self,
        label: &str,
        needed: usize,
        mask: &dyn Fn(&str) -> Option<String>,
    ) -> io::Result<Option<Reply>> {
        let shown = needed != HIDDEN;
        let width = width();
        let mut out = io::stderr();
        // A question that is a sentence needs no colon.
        let is_sentence = ["?", "[Y/n]", "[y/N]"]
            .iter()
            .any(|end| label.ends_with(end));
        let label = if is_sentence {
            label.to_owned()
        } else {
            format!("{label}:")
        };
        let (above, prefix) = match width {
            Some(width) => {
                let wrapped = wrap(&label, width);
                let (above, last) = match wrapped.rsplit_once('\n') {
                    Some((above, last)) => (Some(above.to_owned()), last.to_owned()),
                    None => (None, wrapped.clone()),
                };
                if last.width() + 1 + needed > width {
                    (Some(wrapped), "> ".to_owned())
                } else {
                    (above, last + " ")
                }
            }
            None => (None, label + " "),
        };
        if let Some(above) = above {
            writeln!(out, "{above}")?;
        }
        // One column stays free, or the terminal wraps by itself.
        let room = width.map_or(usize::MAX, |width| {
            width.saturating_sub(prefix.width() + 1).max(8)
        });
        write!(out, "{prefix}")?;
        out.flush()?;
        let mut line = Line {
            prefix,
            room,
            text: Zeroizing::default(),
            cursor: 0,
            shown,
            out: &mut out,
        };
        let mut is_invalid = false;
        let reply = loop {
            match self.key()? {
                Key::Char(c) => line.insert(c)?,
                Key::Invalid => {
                    is_invalid = true;
                    line.insert(char::REPLACEMENT_CHARACTER)?;
                }
                Key::Enter => {
                    let text = Zeroizing::new(line.text.iter().collect::<String>());
                    line.hide_password(mask)?;
                    break Reply::Line(text);
                }
                Key::Backspace if line.cursor > 0 => {
                    line.remove(line.cursor - 1, line.cursor)?;
                }
                Key::Delete if line.cursor < line.text.len() => {
                    line.remove(line.cursor, line.cursor + 1)?;
                }
                Key::Left if line.cursor > 0 => line.move_to(line.cursor - 1)?,
                Key::Right => line.move_to(line.cursor + 1)?,
                Key::Home => line.move_to(0)?,
                Key::End => line.move_to(usize::MAX)?,
                Key::ClearBefore => line.remove(0, line.cursor)?,
                Key::ClearAfter => line.remove(line.cursor, line.text.len())?,
                Key::DeleteWord => line.remove(line.word_start(), line.cursor)?,
                Key::Up => {
                    line.hide_password(mask)?;
                    break Reply::Back;
                }
                Key::Escape | Key::Interrupt => {
                    line.hide_password(mask)?;
                    break Reply::Leave;
                }
                Key::EndOfInput if line.text.is_empty() => {
                    writeln!(line.out)?;
                    return Err(end_of_input());
                }
                Key::EndOfInput if line.cursor < line.text.len() => {
                    line.remove(line.cursor, line.cursor + 1)?;
                }
                _ => {}
            }
        };
        writeln!(out)?;
        Ok((!(is_invalid && matches!(reply, Reply::Line(_)))).then_some(reply))
    }

    fn byte(&mut self) -> io::Result<Option<u8>> {
        let mut byte = [0];
        Ok((self.terminal.read(&mut byte)? == 1).then_some(byte[0]))
    }

    fn key(&mut self) -> io::Result<Key> {
        let Some(first) = self.byte()? else {
            return Err(end_of_input());
        };
        Ok(match first {
            b'\r' | b'\n' => Key::Enter,
            0x7f | 0x08 => Key::Backspace,
            0x01 => Key::Home,
            0x02 => Key::Left,
            0x03 => Key::Interrupt,
            0x04 => Key::EndOfInput,
            0x05 => Key::End,
            0x06 => Key::Right,
            0x0b => Key::ClearAfter,
            0x10 => Key::Up,
            0x15 => Key::ClearBefore,
            0x17 => Key::DeleteWord,
            0x1b => self.escape()?,
            0x00..0x20 => Key::Other,
            0x20..0x80 => Key::Char(first.into()),
            _ => {
                let length = match first {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 => 4,
                    _ => return Ok(Key::Invalid),
                };
                let mut bytes = vec![first];
                while bytes.len() < length && self.terminal.has_input(ESCAPE) {
                    match self.byte()? {
                        Some(next @ 0x80..=0xbf) => bytes.push(next),
                        // Such as Enter after a letter of another encoding. It counts by itself.
                        Some(b'\r' | b'\n') => return Ok(Key::Invalid),
                        _ => break,
                    }
                }
                match std::str::from_utf8(&bytes) {
                    Ok(text) => text.chars().next().map_or(Key::Invalid, |c| {
                        if c.is_control() {
                            Key::Other
                        } else {
                            Key::Char(c)
                        }
                    }),
                    Err(_) => Key::Invalid,
                }
            }
        })
    }

    /// What follows an Esc: nothing, if the key was Esc.
    fn escape(&mut self) -> io::Result<Key> {
        if !self.terminal.has_input(ESCAPE) {
            return Ok(Key::Escape);
        }
        match self.byte()? {
            Some(b'[' | b'O') => {}
            Some(0x1b) => return Ok(Key::Escape),
            // Alt with a key.
            _ => return Ok(Key::Other),
        }
        let mut sequence = Vec::new();
        while self.terminal.has_input(ESCAPE) {
            let Some(byte) = self.byte()? else { break };
            sequence.push(byte);
            if (0x40..=0x7e).contains(&byte) {
                break;
            }
        }
        Ok(match &sequence[..] {
            b"A" => Key::Up,
            b"C" => Key::Right,
            b"D" => Key::Left,
            b"H" | b"1~" | b"7~" => Key::Home,
            b"F" | b"4~" | b"8~" => Key::End,
            b"3~" => Key::Delete,
            _ => Key::Other,
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn lines_break_between_words_and_margins_stay() {
        assert_eq!(wrap("one two three", 7), "one two\nthree");
        assert_eq!(wrap("  one two three", 9), "  one two\n  three");
        assert_eq!(
            wrap("see /a/long/path/to/it now", 10),
            "see /a/\nlong/path/\nto/it now"
        );
        // What a database says keeps its margin on every row, also within a word.
        assert_eq!(
            wrap("   2 | abc defghijklmnop", 12),
            "   2 | abc\n     | defgh\n     | ijklm\n     | nop"
        );
    }

    #[test]
    fn a_long_answer_is_shown_around_the_cursor() {
        let text: Vec<char> = "abcdefghij".chars().collect();
        assert_eq!(window(&text, 10, 20), ("abcdefghij".to_owned(), 0));
        assert_eq!(window(&text, 10, 5), ("…ghij".to_owned(), 0));
        assert_eq!(window(&text, 0, 5), ("abcd…".to_owned(), 5));
        assert_eq!(window(&text, 6, 5), ("…def…".to_owned(), 1));
    }

    proptest! {
        #[test]
        fn a_window_never_is_wider_than_its_room(
            text in "[a-z 漢é]{0,40}", cursor in 0usize..45, room in 8usize..30,
        ) {
            let text: Vec<char> = text.chars().collect();
            let cursor = cursor.min(text.len());
            let (part, behind) = window(&text, cursor, room);
            prop_assert!(part.width() <= room, "{part}");
            prop_assert!(behind <= part.width());
        }

        /// Also the text of a hostile database, which must never begin a row without the margin.
        #[test]
        fn wrapped_lines_fit_and_keep_their_margin(
            text in "[a-z/. 漢é]{0,80}", width in 10usize..60,
        ) {
            let line = format!("     | {text}");
            for row in wrap(&line, width).split('\n') {
                prop_assert!(row.width() <= width.max(line.width().min(width)), "{row}");
                prop_assert!(row.starts_with("     | "), "{row}");
            }
        }
    }
}
