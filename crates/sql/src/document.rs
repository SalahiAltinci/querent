//! The text of an editor buffer, with its statements. A change splits again only what it
//! touches, and the other statements keep their numbers, so that what is known about them
//! stays valid.

use std::ops::Range;

use crate::{
    Dialect,
    split::{Piece, first_piece, next_piece, piece_at},
};

/// How columns are counted, see `positionEncoding` in the Language Server Protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16,
}

/// A piece of the text and its number, which changes together with its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbered {
    pub id: u64,
    pub piece: Piece,
}

#[derive(Debug)]
pub struct Document {
    text: String,
    dialect: Option<Dialect>,
    /// Where each line begins.
    lines: Vec<usize>,
    pieces: Vec<Numbered>,
    next_id: u64,
}

impl Document {
    pub fn new(text: String, dialect: Option<Dialect>) -> Self {
        let mut document = Self {
            text: String::new(),
            dialect,
            lines: vec![0],
            pieces: Vec::new(),
            next_id: 0,
        };
        document.replace(0..0, &text);
        document
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn dialect(&self) -> Option<Dialect> {
        self.dialect
    }

    pub fn set_dialect(&mut self, dialect: Option<Dialect>) {
        if self.dialect != dialect {
            self.dialect = dialect;
            self.pieces.clear();
            self.split(0..0, 0);
        }
    }

    /// Together they are the whole text.
    pub fn pieces(&self) -> &[Numbered] {
        &self.pieces
    }

    /// Everything around the statement at a position, see [`piece_at`].
    pub fn statement_at(&self, offset: usize) -> Option<&Piece> {
        let offset = floor(&self.text, offset);
        // Only the neighbors matter.
        let index = self.pieces.partition_point(|p| p.piece.end < offset);
        let first = index.saturating_sub(1);
        let last = self.pieces.len().min(index + 2);
        let near: Vec<Piece> = self.pieces[first..last]
            .iter()
            .map(|numbered| numbered.piece.clone())
            .collect();
        let found = piece_at(&self.text, &near, offset)?;
        Some(&self.pieces[first + found].piece)
    }

    /// The piece in which somebody who types at this position writes.
    pub fn piece_around(&self, offset: usize) -> Option<&Piece> {
        let index = self.pieces.partition_point(|p| p.piece.end < offset);
        let piece = &self.pieces.get(index)?.piece;
        // Behind a semicolon begins something new.
        if piece.end == offset
            && (piece.body.end < piece.end || piece.is_empty())
            && let Some(next) = self.pieces.get(index + 1)
        {
            return Some(&next.piece);
        }
        Some(piece)
    }

    pub fn replace(&mut self, range: Range<usize>, new: &str) {
        let start = floor(&self.text, range.start);
        let end = floor(&self.text, range.end.max(start));
        self.text.replace_range(start..end, new);
        let shift = new.len() as isize - (end - start) as isize;

        let first = self.lines.partition_point(|&line| line <= start);
        let last = self.lines.partition_point(|&line| line <= end);
        for line in &mut self.lines[last..] {
            *line = line.saturating_add_signed(shift);
        }
        let added = new.bytes().enumerate();
        let added = added.filter(|(_, byte)| *byte == b'\n');
        self.lines
            .splice(first..last, added.map(|(at, _)| start + at + 1));
        self.split(start..end, shift);
    }

    /// Splits what a change of the old `range` has touched.
    fn split(&mut self, range: Range<usize>, shift: isize) {
        let first = self
            .pieces
            .iter()
            .position(|numbered| numbered.piece.reach > range.start)
            .unwrap_or(self.pieces.len());
        // One byte in between stays, because the end of the line before can matter.
        let same = self
            .pieces
            .partition_point(|numbered| numbered.piece.start <= range.end)
            .max(first);
        for numbered in &mut self.pieces[same..] {
            numbered.piece.shift(shift);
        }
        let mut old = same;
        let mut new: Vec<Numbered> = Vec::new();
        loop {
            let last = new
                .last()
                .or(first.checked_sub(1).map(|at| &self.pieces[at]));
            let next = match last {
                Some(last) => next_piece(&self.text, self.dialect, &last.piece),
                None => first_piece(&self.text, self.dialect),
            };
            let Some(piece) = next else {
                old = self.pieces.len();
                break;
            };
            while old < self.pieces.len() && self.pieces[old].piece.start < piece.start {
                old += 1;
            }
            if let Some(numbered) = self.pieces.get(old)
                && numbered.piece.begins_like(&piece)
            {
                break;
            }
            self.next_id += 1;
            new.push(Numbered {
                id: self.next_id,
                piece,
            });
        }
        self.pieces.splice(first..old, new);
    }

    /// Positions outside of the text mean the nearest one inside.
    pub fn offset(&self, line: usize, column: usize, encoding: Encoding) -> usize {
        let Some(&start) = self.lines.get(line) else {
            return self.text.len();
        };
        let end = match self.lines.get(line + 1) {
            Some(next) => next - 1,
            None => self.text.len(),
        };
        match encoding {
            Encoding::Utf8 => floor(&self.text, end.min(start.saturating_add(column))),
            Encoding::Utf16 => {
                let mut units = 0;
                for (at, char) in self.text[start..end].char_indices() {
                    units += char.len_utf16();
                    if units > column {
                        return start + at;
                    }
                }
                end
            }
        }
    }

    /// The line and column of a place in the text.
    pub fn position(&self, offset: usize, encoding: Encoding) -> (usize, usize) {
        let offset = floor(&self.text, offset);
        let line = self.lines.partition_point(|&start| start <= offset) - 1;
        let before = &self.text[self.lines[line]..offset];
        let column = match encoding {
            Encoding::Utf8 => before.len(),
            Encoding::Utf16 => before.encode_utf16().count(),
        };
        (line, column)
    }
}

/// The nearest place at or before an offset where a character begins.
pub(crate) fn floor(text: &str, offset: usize) -> usize {
    text.floor_char_boundary(offset)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::split::{
        split,
        tests::{any_dialect, config, sql_like},
    };

    fn pieces(document: &Document) -> Vec<Piece> {
        let pieces = document.pieces.iter();
        pieces.map(|numbered| numbered.piece.clone()).collect()
    }

    #[test]
    fn a_change_leaves_the_other_statements_alone() {
        let mut document = Document::new(
            "select 1;\nselect 2;\nselect 3;\nselect 4;".to_owned(),
            Some(Dialect::Postgres),
        );
        let ids = |document: &Document| -> Vec<u64> {
            document.pieces.iter().map(|numbered| numbered.id).collect()
        };
        let before = ids(&document);
        document.replace(17..18, "20 + 2");
        let after = ids(&document);
        assert_eq!(after.len(), 4);
        assert_eq!(
            (after[0], after[2], after[3]),
            (before[0], before[2], before[3])
        );
        assert_ne!(after[1], before[1]);
        document.replace(23..24, "");
        assert_eq!(ids(&document).len(), 3);
        assert_eq!(ids(&document)[2], before[3]);
    }

    #[test]
    fn positions_count_in_both_encodings() {
        let document = Document::new("a\né😀x\r\n".to_owned(), None);
        for (offset, utf8, utf16) in [
            (0, (0, 0), (0, 0)),
            (1, (0, 1), (0, 1)),
            (2, (1, 0), (1, 0)),
            (4, (1, 2), (1, 1)),
            (8, (1, 6), (1, 3)),
            (11, (2, 0), (2, 0)),
        ] {
            assert_eq!(document.position(offset, Encoding::Utf8), utf8);
            assert_eq!(document.position(offset, Encoding::Utf16), utf16);
            assert_eq!(document.offset(utf8.0, utf8.1, Encoding::Utf8), offset);
            assert_eq!(document.offset(utf16.0, utf16.1, Encoding::Utf16), offset);
        }
        // Between the halves of a character, behind the line, and behind the text.
        assert_eq!(document.offset(1, 1, Encoding::Utf8), 2);
        assert_eq!(document.offset(1, 2, Encoding::Utf16), 4);
        assert_eq!(document.offset(0, 99, Encoding::Utf16), 1);
        assert_eq!(document.offset(9, 0, Encoding::Utf8), 11);
    }

    proptest! {
        #![proptest_config(config())]

        #[test]
        fn changes_give_the_same_as_splitting_the_whole_text(
            text in sql_like(),
            dialect in any_dialect(),
            changes in prop::collection::vec((any::<u16>(), 0..12usize, sql_like()), 1..5),
        ) {
            let mut document = Document::new(text, dialect);
            for (at, length, new) in changes {
                let at = usize::from(at) % (document.text.len() + 1);
                document.replace(at..(at + length).min(document.text.len()), &new);
                prop_assert_eq!(pieces(&document), split(&document.text, dialect));
                let lines = document.text.match_indices('\n').map(|(at, _)| at + 1);
                let lines: Vec<usize> = std::iter::once(0).chain(lines).collect();
                prop_assert_eq!(&document.lines, &lines);
                for offset in 0..=document.text.len() {
                    let whole = piece_at(&document.text, &pieces(&document), offset);
                    let whole = whole.map(|index| &document.pieces[index].piece);
                    prop_assert_eq!(document.statement_at(offset), whole);
                }
            }
        }
    }
}
