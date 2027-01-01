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
                // `ESC [ ? 2004 h`, which shows nothing.
                if chars.next_if_eq(&'?').is_some() {
                    while chars.next_if(char::is_ascii_digit).is_some() {}
                    chars.next();
                    continue;
                }
                let mut count = String::new();
                while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                    count.push(digit);
                }
                // `ESC [ 1 ; 31 m`, a color.
                while chars.next_if(|c| c.is_ascii_digit() || *c == ';').is_some() {}
                let count = count.parse().unwrap_or(1);
                match chars.next() {
                    Some('K') => lines[row].truncate(column),
                    Some('D') => column = column.saturating_sub(count),
                    Some('C') => column += count,
                    Some('A') => row = row.saturating_sub(count),
                    Some('J') => {
                        lines[row].truncate(column);
                        lines.truncate(row + 1);
                    }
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

/// What a terminal shows that breaks lines again when its width changes, as most do: the window
/// has `first` columns until `at` bytes, then `then`. The text is taken to be ASCII.
pub fn reflowed(bytes: &str, at: usize, first: u16, then: u16) -> String {
    let mut lines: Vec<Vec<char>> = vec![Vec::new()];
    let (mut line, mut column) = (0, 0);
    let mut width = usize::from(first);
    let rows = |line: &[char], width: usize| line.len().div_ceil(width).max(1);
    let mut chars = bytes.char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        if offset >= at {
            width = usize::from(then);
        }
        match c {
            '\x1b' => {
                if chars.next_if(|(_, c)| *c == '[').is_none() {
                    continue;
                }
                let private = chars.next_if(|(_, c)| *c == '?').is_some();
                let mut count = String::new();
                while let Some((_, digit)) = chars.next_if(|(_, c)| c.is_ascii_digit()) {
                    count.push(digit);
                }
                let count: usize = count.parse().unwrap_or(1);
                let Some((_, command)) = chars.next() else {
                    break;
                };
                match command {
                    _ if private => {}
                    'D' => column -= count.min(column % width),
                    'C' => column += count,
                    'K' => {
                        let end = (column / width + 1) * width;
                        if lines[line].len() <= end {
                            lines[line].truncate(column);
                        } else {
                            lines[line][column..end].fill(' ');
                        }
                    }
                    'J' => {
                        lines[line].truncate(column);
                        lines.truncate(line + 1);
                    }
                    'A' => {
                        let above: usize = lines[..line].iter().map(|l| rows(l, width)).sum();
                        let target = (above + column / width).saturating_sub(count);
                        let mut start = 0;
                        line = 0;
                        while start + rows(&lines[line], width) <= target {
                            start += rows(&lines[line], width);
                            line += 1;
                        }
                        column = (target - start) * width + column % width;
                    }
                    _ => {}
                }
            }
            '\r' => column = column / width * width,
            '\n' => {
                if column + width < lines[line].len() {
                    column += width;
                } else {
                    line += 1;
                    column %= width;
                    lines.resize(lines.len().max(line + 1), Vec::new());
                }
            }
            c => {
                if lines[line].len() <= column {
                    lines[line].resize(column + 1, ' ');
                }
                lines[line][column] = c;
                column += 1;
            }
        }
    }
    let width = usize::from(then);
    let rows = lines.iter().flat_map(|line| {
        let rows = line.chunks(width).map(|row| row.iter().collect::<String>());
        match line.is_empty() {
            true => vec![String::new()],
            false => rows.collect(),
        }
    });
    rows.collect::<Vec<_>>().join("\n")
}
