//! The terminal as the questions of `connection add`, `edit` and `import` see it: a line editor of
//! its own, so that Up can go back and Esc can leave, and text that never breaks in the middle of
//! a word, also in the small window of an editor.

use std::io::{self, Read, Write};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use zeroize::Zeroizing;

use super::address;
use crate::{
    hidden::Hidden,
    terminal::{self, end_of_input, note_wrapped, printable, width, wrap_label},
};

/// The room that an answer needs next to its question, or it goes into the line below: a free
/// text, one of the choices, and nothing for what isn't shown.
const ROOM: usize = 24;
const SHORT: usize = 8;
const HIDDEN: usize = 0;
/// How long after Esc the rest of an arrow key can follow, also over a slow connection.
const ESCAPE: i32 = 100;
/// How long a pasted text can pause.
const PASTE: i32 = 2000;

/// What the person did at a question.
pub enum Reply<T> {
    /// What their line was taken for.
    Answer(T),
    /// Up: the question before, please.
    Back,
    /// Esc or Ctrl-C.
    Leave,
}

/// How a line that was being typed has ended.
enum Entered {
    /// With Enter. `is_text` is false for bytes that are no UTF-8.
    Line {
        text: Zeroizing<String>,
        is_text: bool,
    },
    Back,
    Leave,
}

const LEFT_OUT: &str = "  the rest of what came with it was left out";

/// Holds the terminal from the first question to the last, so that nothing that is typed ahead
/// gets lost or shown.
pub struct Console {
    terminal: Hidden,
    /// Between the two sequences around what is pasted.
    is_pasting: bool,
}

/// A line as it stays on the screen.
struct Typed {
    prefix: String,
    text: Zeroizing<String>,
    /// What is shown of it, after the prefix.
    part: String,
    width: Option<usize>,
}

/// Prints to stderr, broken between words.
pub fn say(text: &str) {
    note_wrapped(text);
}

/// Goes back to the line above, where the last answer stands, and draws only its beginning.
fn blank_above(last: &Typed) -> io::Result<()> {
    let Some(text) = blanked(&last.text) else {
        return Ok(());
    };
    let now = width();
    // A window that has become narrower has broken the line into rows.
    let rows = match now {
        Some(now) if Some(now) != last.width => (last.prefix.width() + last.part.width())
            .div_ceil(now)
            .max(1),
        _ => 1,
    };
    let chars: Vec<char> = printable(&text).chars().collect();
    let (part, _) = window(&chars, 0, room(now, &last.prefix));
    let mut out = io::stderr();
    let prefix = with_alarm(&last.prefix);
    writeln!(out, "\r\x1b[{rows}A\x1b[J{prefix}{part}")
}

/// A piece of a question, with the word in red that says that the database is a production one. The
/// words around it can be on other lines. A table can have that name too, and stays as it is.
fn with_alarm(text: &str) -> String {
    const WORD: &str = "PRODUCTION";
    let found = text.rfind(WORD).filter(|at| {
        let mut before = text[..*at].split_whitespace().rev();
        let behind = text[at + WORD.len()..].split_whitespace().next();
        before.next().is_none_or(|word| word == "a")
            && before.next().is_none_or(|word| word.ends_with(','))
            && behind.is_none_or(|word| word == "database?")
    });
    match found {
        Some(at) => format!(
            "{}{}{}",
            &text[..at],
            terminal::alarm(WORD),
            &text[at + WORD.len()..]
        ),
        None => text.to_owned(),
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        // Also when an error ends the questions.
        terminal::blank_now();
    }
}

/// The line that is being typed.
struct Line<'a> {
    prefix: String,
    /// The width of the terminal when the line was drawn last, `None` when it tells none.
    width: Option<usize>,
    /// Columns for the answer.
    room: usize,
    text: Zeroizing<Vec<char>>,
    cursor: usize,
    /// The column of the cursor, counted from the start of the line, also over several rows.
    column: usize,
    /// What the screen shows of the text.
    part: String,
    /// Whether what is typed is shown.
    shown: bool,
    out: &'a mut io::Stderr,
}

/// One column stays free, or the terminal wraps by itself.
fn room(width: Option<usize>, prefix: &str) -> usize {
    width.map_or(usize::MAX, |width| {
        width.saturating_sub(prefix.width() + 1).max(8)
    })
}

/// What stays on the screen of a line that is left or refused. It can be a part of an address
/// with a password, which nothing can tell for sure, so only its beginning stays.
fn blanked(text: &str) -> Option<String> {
    // Behind `postgres://` or `jdbc:mysql://`, else behind the first `:`, `/` or `=`. A `://`
    // further on doesn't count: a password can stand in front of it.
    let is_scheme = |start: &str| {
        let start = start.trim_start_matches([' ', '"', '\'']);
        let start = start.strip_prefix("jdbc:").unwrap_or(start);
        start.starts_with(|c: char| c.is_ascii_alphabetic())
            && start
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    };
    let end = match text.find("://").filter(|at| is_scheme(&text[..*at])) {
        Some(at) => at + 3,
        None => text.find([':', '/', '='])? + 1,
    };
    (end < text.len()).then(|| format!("{}***", &text[..end]))
}

/// The places where the cursor can stand: between what a person sees as one character, such as
/// a letter with its mark, or an emoji of several parts.
fn places(text: &[char]) -> Vec<usize> {
    let text: Zeroizing<String> = Zeroizing::new(text.iter().collect());
    let mut at = 0;
    let mut places = vec![0];
    for cluster in text.graphemes(true) {
        at += cluster.chars().count();
        places.push(at);
    }
    places
}

fn columns(text: &[char]) -> usize {
    text.iter().map(|c| c.width().unwrap_or(0)).sum()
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
        let now = width();
        if now != self.width {
            self.start_over(now)?;
        }
        let (part, behind) = window(&self.text, self.cursor, self.room);
        write!(self.out, "\r{}{part}\x1b[K", with_alarm(&self.prefix))?;
        if behind > 0 {
            write!(self.out, "\x1b[{behind}D")?;
        }
        self.column = self.prefix.width() + part.width() - behind;
        self.part = part;
        self.out.flush()
    }

    /// A terminal that becomes narrower breaks the line into several rows, and drawing the last
    /// one again would leave the others, perhaps with a password in them. So the line is cleared
    /// from its first row.
    fn start_over(&mut self, width: Option<usize>) -> io::Result<()> {
        let above = width.map_or(0, |width| self.column / width);
        write!(self.out, "\r")?;
        if above > 0 {
            write!(self.out, "\x1b[{above}A")?;
        }
        write!(self.out, "\x1b[J")?;
        if width.is_some_and(|width| self.prefix.width() + 8 >= width) {
            "> ".clone_into(&mut self.prefix);
        }
        self.width = width;
        self.room = room(width, &self.prefix);
        Ok(())
    }

    /// Draws the line once more before it stays, with `text` in place of what was typed, or as
    /// it is when the window has changed.
    fn end_with(&mut self, text: Option<String>) -> io::Result<()> {
        let is_other = text.is_some();
        if let Some(text) = text {
            self.text = Zeroizing::new(printable(&text).chars().collect());
            // Of a long one the beginning says most: the kind and the user.
            self.cursor = if columns(&self.text) <= self.room {
                self.text.len()
            } else {
                0
            };
        }
        if is_other || width() != self.width {
            self.draw()?;
        }
        Ok(())
    }

    fn insert(&mut self, c: char) -> io::Result<()> {
        self.text.insert(self.cursor, c);
        self.cursor += 1;
        // Writing the one character keeps what a person copies from the screen in one piece.
        let is_at_end = self.cursor == self.text.len() && columns(&self.text) <= self.room;
        if self.shown && is_at_end && width() == self.width {
            write!(self.out, "{c}")?;
            self.column += c.width().unwrap_or(0);
            self.part.push(c);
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

    fn before_cursor(&self) -> usize {
        let places = places(&self.text);
        let before = places.iter().rev().find(|at| **at < self.cursor);
        before.copied().unwrap_or(0)
    }

    fn after_cursor(&self) -> usize {
        let places = places(&self.text);
        let after = places.iter().find(|at| **at > self.cursor);
        after.copied().unwrap_or(self.text.len())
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
    PasteStart,
    PasteEnd,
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
            is_pasting: false,
        })
    }

    /// Asks until `judge` takes the line, and returns what it makes of it. `mask` changes what
    /// stays on the screen. `judge` only looks, and whatever is to be said about an answer is said
    /// afterwards.
    pub fn ask<T>(
        &mut self,
        label: &str,
        mask: impl Fn(&str) -> Option<String>,
        judge: impl FnMut(&str) -> Result<T, String>,
    ) -> io::Result<Reply<T>> {
        self.judged(label, ROOM, &mask, judge)
    }

    /// Asks for one of a few short answers.
    pub fn ask_short<T>(
        &mut self,
        label: &str,
        judge: impl FnMut(&str) -> Result<T, String>,
    ) -> io::Result<Reply<T>> {
        self.judged(label, SHORT, &|_| None, judge)
    }

    /// Asks for one line without showing what is typed.
    pub fn ask_secret(&mut self, label: &str) -> io::Result<Reply<Zeroizing<String>>> {
        let taken = |line: &str| Ok(Zeroizing::new(line.to_owned()));
        self.judged(label, HIDDEN, &|_| None, taken)
    }

    /// The one place where a typed line is taken. Until then it counts as refused, and is blanked
    /// before anything else is printed, so that nobody has to remember to do that.
    fn judged<T>(
        &mut self,
        label: &str,
        needed: usize,
        mask: &dyn Fn(&str) -> Option<String>,
        mut judge: impl FnMut(&str) -> Result<T, String>,
    ) -> io::Result<Reply<T>> {
        loop {
            let (text, is_text) = match self.line(label, needed, mask)? {
                Entered::Line { text, is_text } => (text, is_text),
                Entered::Back => return Ok(Reply::Back),
                Entered::Leave => return Ok(Reply::Leave),
            };
            let judged = match is_text {
                true => judge(&text),
                false => Err("this is not UTF-8 text, please type it again".to_owned()),
            };
            if judged.is_ok() {
                terminal::keep_line();
            }
            // Without bracketed paste, the rest of a pasted text that was broken into lines is
            // not taken as the answers to the next questions.
            let is_address = needed != HIDDEN && address::is_address(text.trim());
            let is_cut = (is_address || judged.is_err()) && self.drop_typed_ahead()?;
            let problem = match judged {
                Ok(value) => {
                    if is_cut {
                        say(LEFT_OUT);
                    }
                    return Ok(Reply::Answer(value));
                }
                Err(problem) => problem,
            };
            say(&format!("  {problem}"));
            if is_cut {
                say(LEFT_OUT);
            }
        }
    }

    /// Asks a question that takes yes or no. `None` for Up, and `Some(None)` for leaving.
    pub fn confirm(&mut self, question: &str, is_yes: bool) -> io::Result<Option<Option<bool>>> {
        let choices = if is_yes { "[Y/n]" } else { "[y/N]" };
        let judge = |answer: &str| match answer.trim().to_ascii_lowercase().as_str() {
            "" => Ok(is_yes),
            "y" | "yes" => Ok(true),
            "n" | "no" => Ok(false),
            _ => Err("please answer with yes or no".to_owned()),
        };
        Ok(
            match self.ask_short(&format!("{question} {choices}"), judge)? {
                Reply::Answer(answer) => Some(Some(answer)),
                Reply::Back => None,
                Reply::Leave => Some(None),
            },
        )
    }

    /// Reads one line. It stays on the screen only if `terminal::keep_line` is called before
    /// anything else is printed.
    fn line(
        &mut self,
        label: &str,
        needed: usize,
        mask: &dyn Fn(&str) -> Option<String>,
    ) -> io::Result<Entered> {
        // A question is output too.
        terminal::blank_now();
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
                let wrapped = wrap_label(&label, width);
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
            writeln!(out, "{}", with_alarm(&above))?;
        }
        write!(out, "{}", with_alarm(&prefix))?;
        out.flush()?;
        let mut line = Line {
            column: prefix.width(),
            room: room(width, &prefix),
            width,
            prefix,
            text: Zeroizing::default(),
            cursor: 0,
            part: String::new(),
            shown,
            out: &mut out,
        };
        let mut is_text = true;
        let mut typed = Zeroizing::new(String::new());
        let entered = loop {
            let key = match self.key() {
                Ok(key) => key,
                // What is half typed goes too, before the error is printed.
                Err(error) => {
                    let text: Zeroizing<String> = Zeroizing::new(line.text.iter().collect());
                    line.end_with(blanked(&text).filter(|_| shown))?;
                    writeln!(line.out)?;
                    return Err(error);
                }
            };
            match key {
                Key::Char(c) => line.insert(c)?,
                Key::Invalid => {
                    is_text = false;
                    line.insert(char::REPLACEMENT_CHARACTER)?;
                }
                Key::Enter => {
                    typed = Zeroizing::new(line.text.iter().collect());
                    line.end_with(mask(&typed))?;
                    break Entered::Line {
                        text: typed.clone(),
                        is_text,
                    };
                }
                Key::Backspace if line.cursor > 0 => {
                    line.remove(line.before_cursor(), line.cursor)?;
                }
                Key::Delete if line.cursor < line.text.len() => {
                    line.remove(line.cursor, line.after_cursor())?;
                }
                Key::Left if line.cursor > 0 => line.move_to(line.before_cursor())?,
                Key::Right => line.move_to(line.after_cursor())?,
                Key::Home => line.move_to(0)?,
                Key::End => line.move_to(usize::MAX)?,
                Key::ClearBefore => line.remove(0, line.cursor)?,
                Key::ClearAfter => line.remove(line.cursor, line.text.len())?,
                Key::DeleteWord => line.remove(line.word_start(), line.cursor)?,
                key @ (Key::Up | Key::Escape | Key::Interrupt | Key::EndOfInput) => {
                    let text: Zeroizing<String> = Zeroizing::new(line.text.iter().collect());
                    match key {
                        Key::EndOfInput if !text.is_empty() => {
                            if line.cursor < line.text.len() {
                                line.remove(line.cursor, line.after_cursor())?;
                            }
                        }
                        Key::EndOfInput => {
                            writeln!(line.out)?;
                            return Err(end_of_input());
                        }
                        key => {
                            line.end_with(blanked(&text).filter(|_| shown))?;
                            break match key {
                                Key::Up => Entered::Back,
                                _ => Entered::Leave,
                            };
                        }
                    }
                }
                _ => {}
            }
        };
        let typed = (shown && matches!(entered, Entered::Line { .. })).then(|| Typed {
            prefix: line.prefix.clone(),
            text: typed.clone(),
            part: line.part.clone(),
            width: line.width,
        });
        writeln!(out)?;
        if let Some(typed) = typed {
            // There is nothing to do when the terminal is gone.
            terminal::blank_before_output(move || drop(blank_above(&typed)));
        }
        Ok(entered)
    }

    /// Reads away what has arrived already. Returns whether there was something.
    fn drop_typed_ahead(&mut self) -> io::Result<bool> {
        let mut dropped = false;
        while self.terminal.has_input(ESCAPE) && self.byte()?.is_some() {
            dropped = true;
        }
        Ok(dropped)
    }

    /// The next key. In a pasted text, line breaks and other keys are no keys.
    fn key(&mut self) -> io::Result<Key> {
        loop {
            // A terminal that never says where the pasted text ends can't hold up for good.
            if self.is_pasting && !self.terminal.has_input(PASTE) {
                self.is_pasting = false;
            }
            match self.read_key()? {
                Key::PasteStart => self.is_pasting = true,
                Key::PasteEnd => self.is_pasting = false,
                key @ (Key::Char(_) | Key::Invalid) => return Ok(key),
                _ if self.is_pasting => {}
                key => return Ok(key),
            }
        }
    }

    fn byte(&mut self) -> io::Result<Option<u8>> {
        let mut byte = [0];
        Ok((self.terminal.read(&mut byte)? == 1).then_some(byte[0]))
    }

    fn read_key(&mut self) -> io::Result<Key> {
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
            b"200~" => Key::PasteStart,
            b"201~" => Key::PasteEnd,
            _ => Key::Other,
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_long_answer_is_shown_around_the_cursor() {
        let text: Vec<char> = "abcdefghij".chars().collect();
        assert_eq!(window(&text, 10, 20), ("abcdefghij".to_owned(), 0));
        assert_eq!(window(&text, 10, 5), ("…ghij".to_owned(), 0));
        assert_eq!(window(&text, 0, 5), ("abcd…".to_owned(), 5));
        assert_eq!(window(&text, 6, 5), ("…def…".to_owned(), 1));
    }

    #[test]
    fn only_the_beginning_of_a_line_stays_when_it_is_refused() {
        for (typed, stays) in [
            ("postgres://app:Hunter2x", "postgres://***"),
            ("jdbc:mysql://db/x?password=Hunter2x", "jdbc:mysql://***"),
            ("jdbc:oracle:thin:app/Hunter2x", "jdbc:***"),
            (" jdbc:oracle:thin:app/Hunter2x@tcps://db/s", " jdbc:***"),
            ("app/Hunter2x@db/s", "app/***"),
            ("app:Hunter2x", "app:***"),
            ("app:pw://Hunter2x", "app:***"),
            ("host=db user=a password = Hunter2x", "host=***"),
            ("postgres://db/s?user=a&pass=Hunter2x", "postgres://***"),
        ] {
            assert_eq!(blanked(typed).as_deref(), Some(stays), "{typed}");
        }
        for typed in ["", "5433", "db.example.com", "yes", "app:"] {
            assert_eq!(blanked(typed), None, "{typed}");
        }
    }

    #[test]
    fn the_cursor_steps_over_what_is_seen_as_one() {
        let text: Vec<char> = "ae\u{301}👨\u{200d}👩b".chars().collect();
        assert_eq!(places(&text), [0, 1, 3, 6, 7]);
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
    }
}
