//! What a terminal of a given width shows after the bytes that a program has written, for the few
//! sequences that Querent uses.

use unicode_width::UnicodeWidthChar;

pub struct Screen {
    pub text: String,
    /// How often the terminal broke a line itself, in the middle of whatever stood there.
    pub wrapped: usize,
}

pub fn screen(bytes: &str, columns: u16) -> Screen {
    let columns = usize::from(columns);
    let mut lines: Vec<Vec<char>> = vec![Vec::new()];
    let (mut row, mut column, mut wrapped) = (0, 0, 0);
    let mut chars = bytes.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.next_if_eq(&'[').is_none() {
                    continue;
                }
                let mut count = String::new();
                while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                    count.push(digit);
                }
                let count = count.parse().unwrap_or(1);
                match chars.next() {
                    Some('K') => lines[row].truncate(column),
                    Some('D') => column = column.saturating_sub(count),
                    Some('C') => column += count,
                    _ => {}
                }
            }
            '\r' => column = 0,
            '\n' => {
                row += 1;
                lines.resize(lines.len().max(row + 1), Vec::new());
            }
            c => {
                let width = c.width().unwrap_or(0);
                if column + width > columns {
                    wrapped += 1;
                    row += 1;
                    column = 0;
                    lines.resize(lines.len().max(row + 1), Vec::new());
                }
                if lines[row].len() < column {
                    lines[row].resize(column, ' ');
                }
                match lines[row].get_mut(column) {
                    Some(old) => *old = c,
                    None => lines[row].push(c),
                }
                column += width;
            }
        }
    }
    let text: Vec<String> = lines.iter().map(|line| line.iter().collect()).collect();
    Screen {
        text: text.join("\n"),
        wrapped,
    }
}
