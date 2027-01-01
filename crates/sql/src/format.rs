//! Formats SQL: only blanks, line breaks and, if asked for, the case of keywords change.
//!
//! A statement is cut into tokens, the tokens into clauses, lists and parentheses, and these are
//! printed so that whatever fits stays on one line. Nothing of this has to be right for the
//! result to be safe: afterwards the tokens of the old and the new text are compared, by the
//! rules of every setting of the database that can read them differently, and the split into
//! statements is compared too. A statement that fails either test, or that isn't understood,
//! stays as it is.

mod safety;

use std::{borrow::Cow, collections::HashSet, ops::Range};

use crate::{
    Dialect,
    marks::{check, is_command},
    split::{Piece, split, split_guessing},
    token::{Kind, Lexer, Token},
};
pub use safety::verbatim;
use safety::{DIALECTS, LONGEST_OPERATOR, copy_data, differences, is_operator};

/// What the user can choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    /// The most characters in a line, if the statement can be broken there.
    pub width: usize,
    pub tab_size: usize,
    /// Else tabs.
    pub spaces: bool,
    pub keywords: KeywordCase,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            width: 100,
            tab_size: 4,
            spaces: true,
            keywords: KeywordCase::Keep,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeywordCase {
    #[default]
    Keep,
    Upper,
    Lower,
}

/// New text for a part of the old one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Formatted {
    /// In the order of the text, and apart from each other.
    pub edits: Vec<Edit>,
    /// The statements that stay as they are, in the order of the text.
    pub left: Vec<Left>,
}

impl Formatted {
    /// How many statements should have been formatted and weren't. Kinds that have no layout
    /// don't count.
    pub fn unclear(&self) -> usize {
        let unclear = |left: &&Left| !matches!(left.why, Why::NoLayout(_));
        self.left.iter().filter(unclear).count()
    }
}

/// A statement that stays as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left {
    /// Where the reason is, or the statement begins.
    pub at: usize,
    /// It takes several lines or a long one, so somebody may expect it to change.
    pub long: bool,
    pub why: Why,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// With what is wrong.
    Mistake(String),
    /// Nothing says that a new layout would keep its meaning.
    Unsure,
    /// With a setting that changes how a server reads quotes, it might. Neovim has one line for
    /// the reason, so the fixed ones are short; the help says more.
    Setting,
    /// In Oracle, where SQL*Plus would read the next line as part of the first one.
    Continued,
    /// In MySQL, a `\` that may or may not take a quote with it: nobody knows where the strings
    /// are from there on.
    Backslash,
    /// A line with `use` that opens a quote and leaves it open, which `mysql` ends with the line.
    OpenUse,
    TooLong,
    /// What there is no layout for.
    NoLayout(String),
}

impl std::fmt::Display for Why {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Mistake(what) => write!(out, "{what}"),
            Self::Unsure => write!(out, "its meaning might change"),
            Self::Setting => write!(out, "a setting may change it"),
            Self::Continued => write!(out, "first line ends in `-`"),
            Self::Backslash => write!(out, "a `\\` outside of quotes"),
            Self::OpenUse => write!(out, "an open quote at `use`"),
            Self::TooLong => write!(out, "longer than 1 MB"),
            Self::NoLayout(what) => write!(out, "no layout for {what}"),
        }
    }
}

/// A longer statement is data that a program has written. It stays, because laying it out would
/// take hundreds of times its size in memory.
const LONGEST_STATEMENT: usize = 1 << 20;

/// Deeper nesting is written by programs, and would use up the stack.
const MAX_NEST: usize = 40;

/// An edit and the statement that it belongs to, so that it can be taken back with it.
struct Change {
    edit: Edit,
    statement: usize,
    /// In front of the statement, and not inside of it.
    gap: bool,
}

/// What has become of the statement before the one that is being looked at.
#[derive(Clone, Copy)]
enum Before {
    /// Its new layout ends here.
    Formatted(usize),
    /// It stays as it is, so nothing next to it changes.
    Left(usize),
    /// It is of a kind without a layout, such as `commit`. Only the line behind it may end.
    Plain(usize),
    /// It isn't a part of the range.
    Unselected,
}

/// More statements than this don't have to be taken back one by one: then something is wrong
/// with the whole text.
const MOST_TAKEN_BACK: usize = 8;

/// Formats the statements that have a line in `range`, or all.
///
/// Without `known` the dialect is a guess: then only what all databases cut into statements in
/// the same way is touched, and nothing that any of them would read differently afterwards.
pub fn format(
    text: &str,
    dialect: Dialect,
    known: bool,
    range: Option<Range<usize>>,
    style: &Style,
) -> Formatted {
    let pieces = match known {
        true => split(text, Some(dialect)),
        false => split_guessing(text),
    };
    let lines = range.map(|range| whole_lines(text, &range));
    let newline = line_end(text);
    let style = Style {
        width: style.width.clamp(20, 1000),
        tab_size: style.tab_size.clamp(1, 16),
        ..*style
    };
    let case = style.keywords != KeywordCase::Keep;
    // The statements, and for each whether it stands behind a `delimiter` of MySQL.
    let mut statements = Vec::new();
    let mut delimited = Vec::new();
    let mut delimiter = false;
    for piece in &pieces {
        if !piece.is_empty() {
            statements.push(piece);
            delimited.push(delimiter);
        } else if let Some(new) = delimiter_line(text, piece, dialect) {
            delimiter = new;
        }
    }
    let data = copy_data(text, &statements, dialect);
    let oracle = !known || dialect == Dialect::Oracle;
    let agreed = (!known).then(|| cut_by_all(text));
    let lost = lost(text, &statements, dialect, known);
    let mut result = Formatted::default();
    let mut changes = Vec::new();
    let mut before: Option<Before> = None;
    // Where the line that was last asked about ends. Places are asked about from front to back,
    // and looking for the end from each of many statements of one line would take for ever.
    let mut found = 0;
    let mut end_of_line = |at: usize| {
        if found < at || found == 0 {
            found = text[at..]
                .find('\n')
                .map_or(text.len(), |length| at + length);
        }
        found
    };
    for (number, piece) in statements.iter().enumerate() {
        let body = piece.body.clone();
        if data.holds(body.start) {
            continue;
        }
        if lines
            .as_ref()
            .is_some_and(|lines| body.start > lines.end || body.end <= lines.start)
        {
            before = Some(Before::Unselected);
            continue;
        }
        let mut gap_start = match before {
            Some(Before::Formatted(end) | Before::Left(end) | Before::Plain(end)) => end,
            _ if number == 0 => 0,
            _ => piece.start,
        };
        // Data isn't a gap: only what stands behind it is.
        let block = data
            .blocks
            .iter()
            .rev()
            .find(|block| block.end > gap_start && block.start < body.start);
        let behind_data = block.is_some();
        if let Some(block) = block {
            gap_start = block.end.min(body.start);
        }
        let gap = gap_start..body.start;
        let left_before = matches!(before, Some(Before::Left(_) | Before::Plain(_)));
        let between = !behind_data && (number == 0 || matches!(before, Some(Before::Formatted(_))));
        // Whether the statement begins a line, or will after the edits of the gap. Only what
        // stands in the gap is looked at: a line can be the whole file. This has to agree with
        // `gap_edits`, or the next run would measure the width from another column.
        let gap_text = &text[gap.clone()];
        let after_line = gap_text.trim_end_matches([' ', '\t', '\r']);
        // SQL*Plus joins the next line to one that ends in `-`. Such a line isn't broken, also
        // between statements that don't change, or the next run would find a shorter one.
        let joined = oracle
            && !gap_text.contains('\n')
            && text[gap_start..end_of_line(gap_start)]
                .trim_end()
                .ends_with('-');
        // `;` puts it on a line of its own.
        let behind_semicolon = !joined
            && !delimited[number]
            && after_line.ends_with(';')
            && !gap_text.contains('\n')
            && !gap_text.contains("/*");
        // Two statements of one line, of which at least one has no layout. Nothing but blanks
        // may stand between them, and not a line of data behind it.
        let parted = behind_semicolon
            && matches!(before, Some(Before::Formatted(_) | Before::Plain(_)))
            && gap_text.trim_matches([' ', '\t']) == ";"
            && !data.follows(gap_start, end_of_line(gap_start));
        let moves = behind_semicolon && (between || parted);
        let begins_line =
            after_line.ends_with('\n') || after_line.is_empty() && (gap_start == 0 || behind_data);
        let indented = (!left_before || parted) && (moves || begins_line);
        // Next to a statement that stays, the blanks in front stay too, and the further lines
        // are indented in the same way.
        let base = match left_before && begins_line {
            true => &gap_text[after_line.len()..],
            false => "",
        };
        let column = match gap_text.rfind('\n') {
            _ if indented => 0,
            _ if !base.is_empty() => columns(base, style.tab_size),
            Some(at) => gap_text[at + 1..].chars().count(),
            None => gap_text.trim_start().chars().count(),
        };
        let part = &text[body.clone()];
        let semicolon = text[body.end..]
            .trim_start_matches([' ', '\t'])
            .starts_with(';');
        let narrowed = Style {
            width: style.width - usize::from(semicolon),
            ..style
        };
        let place = Place {
            column,
            base,
            newline,
        };
        let cut_alike = agreed
            .as_ref()
            .is_none_or(|agreed| agreed.contains(&(body.start, body.end)));
        let lost = lost.as_ref().filter(|lost| body.start >= lost.0);
        let outcome = if delimited[number] {
            Outcome::no_layout("`delimiter`")
        } else if let Some((_, why)) = lost {
            Outcome::stays(0, why.clone())
        } else if piece.command {
            Outcome::no_layout(match part.starts_with('\\') {
                true => "`\\` command",
                false => "a command",
            })
        } else if part.len() > LONGEST_STATEMENT {
            Outcome::stays(0, Why::TooLong)
        } else {
            let outcome = statement(part, dialect, known, &narrowed, &place);
            match outcome.left {
                Some((_, Why::NoLayout(_))) if !cut_alike => Outcome {
                    new: None,
                    plain: false,
                    ..outcome
                },
                _ if !cut_alike => Outcome::stays(0, Why::Unsure),
                _ => outcome,
            }
        };
        let outcome = match &outcome.new {
            Some(new)
                if oracle && new != part && {
                    // One that ends in `-` already is joined to its next line, and must stay so.
                    let rest = &text[body.end..end_of_line(body.end)];
                    continued(new, rest) || continued(part, rest)
                } =>
            {
                Outcome::stays(0, Why::Continued)
            }
            Some(new) if !same_tokens(part, new, dialect) => Outcome::stays(0, Why::Unsure),
            _ => outcome,
        };
        let stays = outcome.left.is_some();
        let plain = outcome.plain;
        // Where either of the two is laid out, the gap has its edits already.
        if parted && (plain || !stays) && (stays || left_before) {
            let blanks = gap_start + after_line.len()..body.start;
            changes.push(Change {
                edit: Edit {
                    range: blanks,
                    text: newline.to_owned(),
                },
                statement: number,
                gap: true,
            });
        }
        if let Some((at, why)) = outcome.left {
            result.left.push(Left {
                at: body.start + at,
                long: part.len() > style.width || part.contains('\n'),
                why,
            });
        }
        if let Some(new) = &outcome.new {
            let edits = token_edits(text, body.clone(), new, dialect);
            changes.extend(edits.into_iter().map(|edit| Change {
                edit,
                statement: number,
                gap: false,
            }));
        }
        if !stays {
            // Blanks in front of the `;`.
            let rest = &text[body.end..];
            let blanks = rest.len() - rest.trim_start_matches([' ', '\t']).len();
            if blanks > 0 && semicolon {
                changes.push(Change {
                    edit: Edit {
                        range: body.end..body.end + blanks,
                        text: String::new(),
                    },
                    statement: number,
                    gap: false,
                });
            }
        }
        if !stays && !left_before && !delimited[number] {
            let style = GapStyle {
                between: between && !joined,
                at_start: gap_start == 0,
                indented,
                newline,
            };
            let edits = gap_edits(text, gap, dialect, &style);
            changes.extend(edits.into_iter().map(|edit| Change {
                edit,
                statement: number,
                gap: true,
            }));
        }
        before = Some(match stays {
            true if plain => Before::Plain(body.end),
            true => Before::Left(body.end),
            false => Before::Formatted(body.end),
        });
    }
    changes.sort_by_key(|change| (change.edit.range.start, change.edit.range.end));
    let bodies: Vec<Range<usize>> = statements.iter().map(|piece| piece.body.clone()).collect();
    for round in 0.. {
        let edits: Vec<Edit> = changes.iter().map(|change| change.edit.clone()).collect();
        if edits.is_empty() {
            break;
        }
        let (places, unusual) = differences(text, &edits, &bodies, &data, dialect, known, case);
        if places.is_empty() {
            result.edits = edits;
            break;
        }
        // Take back the statements whose edits are there or come next, and what stands around
        // them.
        let culprits: HashSet<usize> = places
            .iter()
            .filter_map(|&at| {
                let next = changes.partition_point(|change| change.edit.range.end < at);
                changes
                    .get(next)
                    .or(changes.last())
                    .map(|change| change.statement)
            })
            .collect();
        let taken = |change: &Change| {
            round >= MOST_TAKEN_BACK
                || culprits.contains(&change.statement)
                || change.gap
                    && change
                        .statement
                        .checked_sub(1)
                        .is_some_and(|before| culprits.contains(&before))
        };
        let mut gone: Vec<usize> = changes
            .iter()
            .filter(|change| !change.gap && taken(change))
            .map(|change| change.statement)
            .chain(culprits.iter().copied())
            .collect();
        gone.sort_unstable();
        gone.dedup();
        for number in gone {
            result.left.push(Left {
                at: statements[number].body.start,
                long: true,
                why: match unusual {
                    true => Why::Setting,
                    false => Why::Unsure,
                },
            });
        }
        changes.retain(|change| !taken(change));
    }
    result.left.sort_by_key(|left| left.at);
    merge_adjacent(&mut result.edits);
    result
}

/// The first statement from which on `mysql` may take something else for a string than the lexer
/// does, and why: every statement from there on stays.
fn lost(text: &str, statements: &[&Piece], dialect: Dialect, known: bool) -> Option<(usize, Why)> {
    let mysql = dialect == Dialect::Mysql;
    if !mysql && known {
        return None;
    }
    let tokens = |part| {
        let mut lexer = Lexer::new(part, 0, Dialect::Mysql);
        std::iter::from_fn(move || lexer.next())
    };
    let mut statements = statements.iter().filter(|piece| !piece.command);
    statements.find_map(|piece| {
        let body = &text[piece.body.clone()];
        // `\N` is a value, and `\G` behind a statement isn't a part of it.
        let stray = mysql
            && tokens(body).any(|token| token.is(b'\\') && !body[token.end..].starts_with('N'));
        let is_use = body
            .get(..3)
            .is_some_and(|word| word.eq_ignore_ascii_case("use"))
            && !body
                .as_bytes()
                .get(3)
                .is_some_and(u8::is_ascii_alphanumeric);
        let open = || {
            let rest = &text[piece.body.start..];
            let line = rest.split('\n').next().unwrap_or_default();
            tokens(line).any(|token| !token.closed)
        };
        let why = match () {
            () if stray => Why::Backslash,
            () if is_use && open() => Why::OpenUse,
            () => return None,
        };
        Some((piece.body.start, why))
    })
}

/// How many columns blanks take.
fn columns(blanks: &str, tab_size: usize) -> usize {
    blanks
        .chars()
        .map(|char| if char == '\t' { tab_size } else { 1 })
        .sum()
}

/// Where the statements are that every database cuts out in the same way.
fn cut_by_all(text: &str) -> HashSet<(usize, usize)> {
    let cut = |dialect| -> HashSet<(usize, usize)> {
        let pieces = split(text, Some(dialect));
        let pieces = pieces.into_iter().filter(|piece| !piece.is_empty());
        pieces
            .map(|piece| (piece.body.start, piece.body.end))
            .collect()
    };
    DIALECTS
        .into_iter()
        .map(cut)
        .reduce(|all, one| all.intersection(&one).copied().collect())
        .unwrap_or_default()
}

/// The text with the edits of [`format`].
pub fn apply(text: &str, edits: &[Edit]) -> String {
    let mut new = String::with_capacity(text.len() + text.len() / 4);
    let mut at = 0;
    for edit in edits {
        new.push_str(&text[at..edit.range.start]);
        new.push_str(&edit.text);
        at = edit.range.end;
    }
    new.push_str(&text[at..]);
    new
}

fn merge_adjacent(edits: &mut Vec<Edit>) {
    let mut merged: Vec<Edit> = Vec::with_capacity(edits.len());
    for edit in edits.drain(..) {
        match merged.last_mut() {
            Some(last) if last.range.end >= edit.range.start => {
                last.range.end = edit.range.end;
                last.text.push_str(&edit.text);
            }
            _ => merged.push(edit),
        }
    }
    *edits = merged;
}

/// How the lines of a text end: as in Windows when all of them do. A simpler rule than what
/// stands between the tokens, so that it doesn't change with what formatting does.
fn line_end(text: &str) -> &'static str {
    let ends = text.matches('\n').count();
    match ends > 0 && ends == text.matches("\r\n").count() {
        true => "\r\n",
        false => "\n",
    }
}

/// From the start of the first line of a range to the end of its last one. A range that ends at
/// the start of a line doesn't have that line.
fn whole_lines(text: &str, range: &Range<usize>) -> Range<usize> {
    let bytes = text.as_bytes();
    let start = range.start.min(bytes.len());
    let mut end = range.end.clamp(start, bytes.len());
    if end > start && bytes[end - 1] == b'\n' {
        end -= 1;
    }
    let start = bytes[..start]
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |at| at + 1);
    let end = bytes[end..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(bytes.len(), |at| end + at);
    start..end
}

/// What a `delimiter` line of MySQL says: whether statements end differently from now on.
fn delimiter_line(text: &str, piece: &Piece, dialect: Dialect) -> Option<bool> {
    if dialect != Dialect::Mysql {
        return None;
    }
    let line = &text[piece.body.start..piece.end];
    let mut words = line.split_whitespace();
    words
        .next()?
        .eq_ignore_ascii_case("delimiter")
        .then(|| words.next().is_some_and(|delimiter| delimiter != ";"))
}

struct GapStyle<'a> {
    /// The statement before the gap belongs to what is formatted.
    between: bool,
    at_start: bool,
    /// The blanks in front of the statement go away.
    indented: bool,
    newline: &'a str,
}

/// What stands between two statements: at most two empty lines, and no blanks at the ends of
/// lines. Nothing happens when there is anything but comments and delimiters.
fn gap_edits(text: &str, gap: Range<usize>, dialect: Dialect, style: &GapStyle) -> Vec<Edit> {
    let mut edits = Vec::new();
    let part = &text[gap.clone()];
    let mut lexer = Lexer::new(part, 0, dialect);
    let mut tokens = Vec::new();
    while let Some(token) = lexer.next() {
        let harmless =
            token.is_comment() || token.is(b';') || (dialect == Dialect::Oracle && token.is(b'/'));
        if !harmless || !token.closed {
            return edits;
        }
        tokens.push(token);
    }
    let mut spaces = Vec::new();
    let mut at = 0;
    for token in &tokens {
        spaces.push(at..token.start);
        at = token.end;
        // In some databases the `\r` of Windows is part of a `--` comment. It belongs to the line
        // break behind it, or each run would write one more.
        if token.kind == Kind::LineComment {
            at = token.start + part[token.start..token.end].trim_end_matches('\r').len();
        }
    }
    let last = at..part.len();
    let mut newline_seen = false;
    if style.between {
        for space in &spaces {
            let old = &part[space.clone()];
            newline_seen |= old.contains('\n');
            if let Some(new) = blanks(old, style.newline)
                && new != old
            {
                edits.push(Edit {
                    range: gap.start + space.start..gap.start + space.end,
                    text: new,
                });
            }
        }
    }
    newline_seen |= tokens
        .iter()
        .any(|token| part[token.start..token.end].contains('\n'))
        || part[last.clone()].contains('\n');
    let old = &part[last.clone()];
    let range = gap.start + last.start..gap.start + last.end;
    let new = if old.contains('\n') {
        let mut new = if style.between {
            blanks(old, style.newline).unwrap_or_else(|| old.to_owned())
        } else {
            old.to_owned()
        };
        if style.indented {
            new.truncate(new.rfind('\n').map_or(0, |at| at + 1));
        }
        Some(new)
    } else if style.at_start && tokens.is_empty() {
        style.indented.then(String::new)
    } else if style.between
        && !newline_seen
        && tokens.last().is_some_and(|token| token.is(b';'))
        && !tokens.iter().any(Token::is_comment)
    {
        // Each statement begins a line.
        Some(style.newline.to_owned())
    } else {
        None
    };
    if let Some(new) = new
        && new != old
    {
        edits.push(Edit { range, text: new });
    }
    edits
}

/// Blanks with line breaks in them, without blanks at the ends of lines and with at most two
/// empty lines. `None` when there is no line break.
fn blanks(old: &str, newline: &str) -> Option<String> {
    let count = old.matches('\n').count();
    if count == 0 {
        return None;
    }
    let indent = &old[old.rfind('\n').map_or(0, |at| at + 1)..];
    Some(newline.repeat(count.min(3)) + indent)
}

/// The changes within one statement, each between two of its tokens or of one keyword.
fn token_edits(text: &str, body: Range<usize>, new: &str, dialect: Dialect) -> Vec<Edit> {
    let mut edits = Vec::new();
    let old = &text[body.clone()];
    let before = tokens(old, dialect);
    let after = tokens(new, dialect);
    let (mut old_at, mut new_at) = (0, 0);
    for (one, two) in before.iter().zip(&after) {
        let space = &old[old_at..one.start];
        let new_space = &new[new_at..two.start];
        if space != new_space {
            edits.push(Edit {
                range: body.start + old_at..body.start + one.start,
                text: new_space.to_owned(),
            });
        }
        if old[one.start..one.end] != new[two.start..two.end] {
            edits.push(Edit {
                range: body.start + one.start..body.start + one.end,
                text: new[two.start..two.end].to_owned(),
            });
        }
        (old_at, new_at) = (one.end, two.end);
    }
    edits
}

/// Whether only blanks differ, also within comments, and the case of letters. The layouts see to that
/// for what is SQL. In nonsense, a blank can make a parameter of a loose `:` or a comment of dashes:
/// `select:a`, `select----`.
fn same_tokens(old: &str, new: &str, dialect: Dialect) -> bool {
    let (before, after) = (tokens(old, dialect), tokens(new, dialect));
    before.len() == after.len()
        && before.iter().zip(&after).all(|(one, two)| {
            let (one_text, two_text) = (&old[one.start..one.end], &new[two.start..two.end]);
            one.kind == two.kind
                && match one.is_comment() {
                    true => one_text.split_whitespace().eq(two_text.split_whitespace()),
                    false => one_text.eq_ignore_ascii_case(two_text),
                }
        })
}

fn tokens(text: &str, dialect: Dialect) -> Vec<Token> {
    let mut lexer = Lexer::new(text, 0, dialect);
    std::iter::from_fn(|| lexer.next()).collect()
}

// One statement

/// A token that isn't a comment, with the comments around it.
struct Atom<'a> {
    token: Token,
    text: &'a str,
    /// In lower case for words without quotes, else empty.
    word: Cow<'a, str>,
    /// No blanks between it and the token before.
    glued: bool,
    /// A line ends between the token before and it.
    new_line: bool,
    /// An empty line stands before it and its comments.
    blank: bool,
    /// In the lines above.
    leading: Vec<Comment<'a>>,
    /// In the same line, behind.
    trailing: Vec<Comment<'a>>,
}

struct Comment<'a> {
    text: &'a str,
    /// From `--` or `#` to the end of the line.
    to_end: bool,
    /// The line ends behind it.
    ends_line: bool,
    blank: bool,
}

enum Node {
    Atom(usize),
    /// Parentheses or brackets.
    Paren {
        open: usize,
        close: usize,
        inner: Vec<Node>,
    },
    Case {
        open: usize,
        close: usize,
        inner: Vec<Node>,
    },
}

impl Node {
    fn first(&self) -> usize {
        match *self {
            Self::Atom(at) => at,
            Self::Paren { open, .. } | Self::Case { open, .. } => open,
        }
    }

    fn last(&self) -> usize {
        match *self {
            Self::Atom(at) => at,
            Self::Paren { close, .. } | Self::Case { close, .. } => close,
        }
    }
}

fn atoms(text: &str, dialect: Dialect) -> Option<Vec<Atom<'_>>> {
    let mut atoms: Vec<Atom> = Vec::new();
    let mut leading = Vec::new();
    let mut end = 0;
    let mut behind_comment = false;
    let mut new_line = false;
    let mut tokens = tokens(text, dialect).into_iter().peekable();
    while let Some(token) = tokens.next() {
        if !token.closed {
            return None;
        }
        let part = &text[token.start..token.end];
        let gap = &text[end..token.start];
        end = token.end;
        let newlines = gap.matches('\n').count();
        new_line |= newlines > 0;
        let after_comment = std::mem::replace(&mut behind_comment, token.is_comment());
        if token.is_comment() {
            let ends_line = token.kind == Kind::LineComment
                || tokens
                    .peek()
                    .is_some_and(|next| text[token.end..next.start].contains('\n'));
            let comment = Comment {
                to_end: token.kind == Kind::LineComment,
                text: part.trim_end(),
                ends_line,
                blank: newlines > 1,
            };
            match atoms.last_mut() {
                Some(last) if newlines == 0 && leading.is_empty() => last.trailing.push(comment),
                _ => leading.push(comment),
            }
            continue;
        }
        let blank = match leading.first() {
            Some(comment) => {
                let comment: &Comment = comment;
                comment.blank
            }
            None => newlines > 1,
        };
        atoms.push(Atom {
            token,
            text: part,
            word: match token.kind {
                Kind::Word if part.bytes().any(|byte| byte.is_ascii_uppercase()) => {
                    Cow::Owned(part.to_ascii_lowercase())
                }
                Kind::Word => Cow::Borrowed(part),
                _ => Cow::Borrowed(""),
            },
            glued: gap.is_empty() && !after_comment,
            new_line: std::mem::take(&mut new_line),
            blank,
            leading: std::mem::take(&mut leading),
            trailing: Vec::new(),
        });
    }
    // A statement ends with a token, so no comment is left.
    leading.is_empty().then_some(atoms)
}

/// Puts what stands between parentheses, and between `case` and `end`, into nodes of their own.
fn tree(atoms: &[Atom]) -> Option<Vec<Node>> {
    let mut open: Vec<(usize, u8, Vec<Node>)> = Vec::new();
    let mut nodes = Vec::new();
    for (at, atom) in atoms.iter().enumerate() {
        let qualified = at > 0 && atoms[at - 1].token.is(b'.');
        let kind = match atom.token.kind {
            Kind::Symbol(b'(') => Some(b'('),
            Kind::Symbol(b'[') => Some(b'['),
            _ if atom.word == "case" && !qualified => Some(b'c'),
            _ => None,
        };
        if let Some(kind) = kind {
            if open.len() >= MAX_NEST {
                return None;
            }
            open.push((at, kind, std::mem::take(&mut nodes)));
            continue;
        }
        let closes = match atom.token.kind {
            Kind::Symbol(b')') => Some(b'('),
            Kind::Symbol(b']') => Some(b'['),
            _ if atom.word == "end"
                && !qualified
                && open.last().is_some_and(|last| last.1 == b'c') =>
            {
                Some(b'c')
            }
            _ => None,
        };
        let Some(closes) = closes else {
            nodes.push(Node::Atom(at));
            continue;
        };
        let (start, kind, outer) = open.pop()?;
        if kind != closes {
            return None;
        }
        let inner = std::mem::replace(&mut nodes, outer);
        nodes.push(match kind {
            b'c' => Node::Case {
                open: start,
                close: at,
                inner,
            },
            _ => Node::Paren {
                open: start,
                close: at,
                inner,
            },
        });
    }
    open.is_empty().then_some(nodes)
}

/// Whether the first line of the statement ends in `-`, also in a comment: SQL*Plus then
/// reads the next line with it, and a `--` comment takes that line away. `rest` is what follows
/// the statement on its line, which is on the first line when the statement has only one.
fn continued(new: &str, rest: &str) -> bool {
    let (first, more) = match new.split_once('\n') {
        Some((first, _)) => (first, ""),
        None => (new, rest),
    };
    match more.trim_end() {
        "" => first.trim_end().ends_with('-'),
        more => more.ends_with('-'),
    }
}

/// What becomes of one statement.
struct Outcome {
    /// Its new text.
    new: Option<String>,
    /// Why it isn't laid out, with the place of the reason in it. There can be both: a kind
    /// without a layout whose keywords have changed their case.
    left: Option<(usize, Why)>,
    /// Its kind has no layout, and nothing else is the matter with it.
    plain: bool,
}

impl Outcome {
    fn stays(at: usize, why: Why) -> Self {
        Self {
            new: None,
            left: Some((at, why)),
            plain: false,
        }
    }

    fn no_layout(what: &str) -> Self {
        Self::stays(0, Why::NoLayout(what.to_owned()))
    }
}

/// Where a statement stands.
struct Place<'a> {
    /// Of its first character.
    column: usize,
    /// What its further lines begin with.
    base: &'a str,
    newline: &'a str,
}

fn statement(body: &str, dialect: Dialect, known: bool, style: &Style, place: &Place) -> Outcome {
    let all = tokens(body, dialect);
    if let Some(mark) = check(body, dialect, None).into_iter().next() {
        return Outcome::stays(mark.at.start, Why::Mistake(mark.message));
    }
    if all.iter().any(|token| !token.closed) {
        let what = "A quote or comment has no end".to_owned();
        return Outcome::stays(0, Why::Mistake(what));
    }
    for token in &all {
        match token.kind {
            Kind::Symbol(b'{' | b'}') => return Outcome::no_layout("templates"),
            Kind::Symbol(b'\\') => return Outcome::no_layout("`\\` command"),
            Kind::Symbol(b';') => return Outcome::no_layout("code blocks"),
            Kind::Symbol(b'&') if dialect == Dialect::Oracle => {
                return Outcome::no_layout("`&`");
            }
            _ => {}
        }
    }
    let code: Vec<Token> = all.into_iter().filter(|t| !t.is_comment()).collect();
    let pattern = code.iter().any(|token| {
        // Its patterns have rules of their own.
        body[token.start..token.end].eq_ignore_ascii_case("match_recognize")
    });
    if pattern {
        return Outcome::no_layout("patterns");
    }
    if is_command(body, &code, dialect) {
        return Outcome::no_layout("a command");
    }
    let unsure = || Outcome::stays(0, Why::Unsure);
    let Some(atoms) = atoms(body, dialect) else {
        return unsure();
    };
    let Some(nodes) = tree(&atoms) else {
        return unsure();
    };
    let layout = Layout {
        source: body,
        atoms: &atoms,
        dialect,
        known,
        case: style.keywords,
    };
    let Some(doc) = layout.statement(&nodes) else {
        // The words that are keywords where they stand still get their case.
        let new = (style.keywords != KeywordCase::Keep).then(|| layout.recased());
        return Outcome {
            new,
            left: Some((0, Why::NoLayout(kind_of(&atoms)))),
            plain: true,
        };
    };
    // Whether it still means the same is checked at the end, on the whole text.
    Outcome {
        new: Some(print(&doc, style, place)),
        left: None,
        plain: false,
    }
}

/// What to call a kind of statement: `grant`, `create function`.
fn kind_of(atoms: &[Atom]) -> String {
    let mut words = atoms.iter().map(|atom| &*atom.word);
    let first = words.next().unwrap_or_default();
    let second = match first {
        "create" | "alter" | "drop" => words.find(|word| {
            !matches!(
                *word,
                "or" | "replace" | "temp" | "temporary" | "if" | "not" | "exists" | "editionable"
            )
        }),
        _ => None,
    };
    match second {
        _ if first.is_empty() => "this".to_owned(),
        Some(second) if !second.is_empty() => format!("`{first} {second}`"),
        _ => format!("`{first}`"),
    }
}

// Layout

/// Words that are followed by a blank and a parenthesis. The others may be functions.
fn takes_a_space(word: &str) -> bool {
    matches!(
        word,
        "add"
            | "all"
            | "and"
            | "any"
            | "apply"
            | "as"
            | "between"
            | "by"
            | "case"
            | "check"
            | "columns"
            | "conflict"
            | "else"
            | "except"
            | "exists"
            | "explain"
            | "filter"
            | "from"
            | "group"
            | "having"
            | "in"
            | "include"
            | "intersect"
            | "into"
            | "is"
            | "join"
            | "limit"
            | "offset"
            | "keep"
            | "key"
            | "lateral"
            | "like"
            | "materialized"
            | "minus"
            | "not"
            | "nulls"
            | "on"
            | "or"
            | "over"
            | "partition"
            | "pivot"
            | "references"
            | "returning"
            | "select"
            | "set"
            | "sets"
            | "some"
            | "then"
            | "to"
            | "union"
            | "unique"
            | "unpivot"
            | "update"
            | "using"
            | "values"
            | "when"
            | "where"
            | "with"
            | "within"
    )
}

/// The words of the grammar that are written in the case that the user asks for. In MySQL names
/// can depend on the case, so only its reserved words change there.
const KEYWORDS: &str = " add all alter analyze and any apply array as asc between both by cascade \
    case cast check collate column connect constraint create cross current default delete desc \
    distinct do drop duplicate else end except exists explain false fetch filter first following \
    for foreign from full generated group groups having identity if ignore ilike in index inner \
    insert intersect interval into is join key last lateral leading left like limit locked \
    matched materialized merge minus natural next not nothing nowait null nulls offset on only \
    or order outer over partition pivot preceding primary prior range recursive references \
    rename replace restrict returning right row rows select set share siblings skip some start \
    straight_join table temp temporary then ties to trailing true truncate unbounded union unique \
    unknown unpivot update using values verbose view when where window with within ";

/// Words that are keywords where they stand together, whatever each of them is on its own. `0`
/// stands for a number or a parameter.
const PHRASES: [&[&str]; 14] = [
    &["on", "conflict"],
    &["on", "duplicate", "key", "update"],
    &["do", "update", "set"],
    &["do", "nothing"],
    &["at", "time", "zone"],
    &["generated", "always", "as", "identity"],
    &["generated", "by", "default", "as", "identity"],
    &["generated", "always", "as"],
    &["grouping", "sets"],
    &["initially", "deferred"],
    &["initially", "immediate"],
    &["group", "by"],
    &["order", "by"],
    &["offset", "0"],
];

/// The same, at the beginning of a statement only.
const BEGINNINGS: [&[&str]; 19] = [
    &["begin"],
    &["commit"],
    &["rollback"],
    &["start", "transaction"],
    &["savepoint"],
    &["grant"],
    &["revoke"],
    &["truncate"],
    &["truncate", "table"],
    &["drop", "table"],
    &["drop", "view"],
    &["drop", "materialized", "view"],
    &["drop", "index"],
    &["drop", "schema"],
    &["drop", "sequence"],
    &["drop", "function"],
    &["drop", "procedure"],
    &["drop", "trigger"],
    &["drop", "type"],
];

/// Whether `word(0)` is a part of such words. `word(n)` is the one `n` places on, in lower case,
/// or nothing outside of the statement.
fn phrase_word(word: &dyn Fn(isize) -> Option<String>) -> bool {
    let Some(here) = word(0) else {
        return false;
    };
    let found = |phrases: &[&[&str]], beginning: bool| {
        phrases.iter().any(|phrase| {
            (0..phrase.len()).any(|at| {
                let first = -(at as isize);
                phrase[at] == here
                    && here != "0"
                    && (0..phrase.len())
                        .all(|i| word(first + i as isize).as_deref() == Some(phrase[i]))
                    && (!beginning || word(first - 1).is_none())
            })
        })
    };
    found(&PHRASES, false) || found(&BEGINNINGS, true)
}

/// Keywords that a string can follow directly, as in `like'a%'`. Behind other words the two can
/// be one value, as in `date'2024-01-01'`.
const BEFORE_STRINGS: &str = " all and any between by case else escape from ilike in like not \
    on or return select similar then to values when where ";

struct Layout<'a> {
    /// The statement.
    source: &'a str,
    atoms: &'a [Atom<'a>],
    dialect: Dialect,
    /// Whether the dialect is the one of the database, and not a guess.
    known: bool,
    case: KeywordCase,
}

/// A part of a statement that begins with its own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clause {
    /// What a query begins with, and everything without a rule of its own.
    Plain,
    With,
    /// Items with commas: `select`, `group by`, `order by`, `set` and so on.
    List,
    /// A condition: `where`, `having`, `connect by`.
    Condition,
    Join,
    SetOperator,
    Values,
}

struct Part {
    clause: Clause,
    /// Where it begins, in the nodes.
    start: usize,
    /// How many of them are its words.
    words: usize,
}

impl<'a> Layout<'a> {
    fn word(&self, node: Option<&Node>) -> &str {
        match node {
            Some(&Node::Atom(at)) => &self.atoms[at].word,
            _ => "",
        }
    }

    fn symbol(&self, node: Option<&Node>, symbol: u8) -> bool {
        matches!(node, Some(&Node::Atom(at)) if self.atoms[at].token.is(symbol))
    }

    /// The word as it will be written.
    fn text(&self, at: usize) -> Cow<'a, str> {
        let atom: &'a Atom<'a> = &self.atoms[at];
        let text = atom.text;
        if self.case == KeywordCase::Keep || atom.word.is_empty() {
            return Cow::Borrowed(text);
        }
        let before = at.checked_sub(1).map(|at| &self.atoms[at]);
        let after = self.atoms.get(at + 1);
        let dotted = before.is_some_and(|before| before.token.is(b'.'))
            || after.is_some_and(|after| after.token.is(b'.'));
        let phrase = !dotted && self.is_phrase(at);
        // A name can follow `as`, and also the query of a view.
        let named = dotted
            || before.is_some_and(|before| before.word == "as")
                && !self.dialect.is_reserved(&atom.word)
                && !matches!(&*atom.word, "select" | "with" | "values")
                && !(atom.word == "materialized" && after.is_some_and(|a| a.token.is(b'(')));
        let strict = Dialect::Mysql.is_reserved(&atom.word);
        let keyword = match self.dialect {
            Dialect::Mysql => strict,
            _ => {
                (KEYWORDS.contains(&format!(" {} ", atom.word))
                    || self.dialect.is_reserved(&atom.word))
                    // It may be MySQL.
                    && (self.known || strict)
            }
        };
        let name = !self.dialect.is_reserved(&atom.word) && self.stands_as_name(at);
        if !phrase && (named || !keyword || name) {
            return Cow::Borrowed(text);
        }
        Cow::Owned(match self.case {
            KeywordCase::Upper => text.to_ascii_uppercase(),
            _ => text.to_ascii_lowercase(),
        })
    }

    fn is_phrase(&self, at: usize) -> bool {
        phrase_word(&|offset| {
            let atom = self.atoms.get(at.checked_add_signed(offset)?)?;
            Some(match atom.token.kind {
                Kind::Number | Kind::Param => "0".to_owned(),
                _ => atom.word.clone().into_owned(),
            })
        })
    }

    /// The statement as it is, with keywords in the case that is asked for. For the kinds without
    /// a layout.
    fn recased(&self) -> String {
        let mut new = String::with_capacity(self.source.len());
        let mut at = 0;
        for (number, atom) in self.atoms.iter().enumerate() {
            new.push_str(&self.source[at..atom.token.start]);
            new.push_str(&self.text(number));
            at = atom.token.end;
        }
        new.push_str(&self.source[at..]);
        new
    }

    /// Whether a word that can also be a name stands where one does, as in `where key = 1`.
    fn stands_as_name(&self, at: usize) -> bool {
        let symbol = |at: usize| matches!(self.atoms[at].token.kind, Kind::Symbol(_));
        let begins = at.checked_sub(1).is_some_and(|before| {
            symbol(before)
                || matches!(
                    &*self.atoms[before].word,
                    "select" | "distinct" | "where" | "and" | "or" | "by" | "on" | "not"
                )
        });
        let ends = self.atoms.get(at + 1).is_none_or(|after| {
            matches!(after.token.kind, Kind::Symbol(symbol) if symbol != b'(')
                || matches!(
                    &*after.word,
                    "from"
                        | "where"
                        | "and"
                        | "or"
                        | "order"
                        | "group"
                        | "as"
                        | "asc"
                        | "desc"
                        | "is"
                        | "in"
                        | "like"
                        | "nulls"
                        | "limit"
                )
        });
        begins && ends
    }

    /// Whether the operator at `at` belongs to what follows, as the minus in `-1`.
    fn is_sign(&self, at: usize) -> bool {
        let Some(before) = at.checked_sub(1).map(|at| &self.atoms[at]) else {
            return true;
        };
        match before.token.kind {
            Kind::Symbol(b')' | b']') => false,
            // A star that stands for the columns is no operator.
            Kind::Symbol(b'*') => !self.is_star(at - 1),
            Kind::Symbol(_) => true,
            Kind::Word => {
                matches!(
                    &*before.word,
                    "select"
                        | "where"
                        | "and"
                        | "or"
                        | "not"
                        | "then"
                        | "else"
                        | "when"
                        | "return"
                        | "by"
                        | "in"
                        | "between"
                        | "like"
                        | "values"
                        | "set"
                        | "on"
                        | "case"
                        | "distinct"
                        | "all"
                        | "returning"
                        | "limit"
                        | "offset"
                        | "interval"
                ) || self.dialect == Dialect::Mysql
                    && matches!(&*before.word, "div" | "mod" | "xor")
            }
            _ => false,
        }
    }

    fn is_star(&self, at: usize) -> bool {
        if !self.atoms[at].token.is(b'*') {
            return false;
        }
        at.checked_sub(1).is_none_or(|before| {
            let before = &self.atoms[before];
            before.token.is(b'(')
                || before.token.is(b',')
                || before.token.is(b'.')
                || matches!(&*before.word, "select" | "distinct" | "all")
        })
    }

    /// Whether there is a blank between the atom before `at` and this one.
    fn space(&self, at: usize) -> bool {
        let (before, atom) = (&self.atoms[at - 1], &self.atoms[at]);
        let (a, b) = (before.token.kind, atom.token.kind);
        let kept = !atom.glued;
        match (a, b) {
            (_, Kind::Symbol(b',' | b')' | b']')) => false,
            (Kind::Symbol(b'(' | b'['), _) => false,
            (Kind::Symbol(b'.'), Kind::Symbol(b'.')) => kept,
            (Kind::Symbol(b'.'), Kind::Number) | (Kind::Number, Kind::Symbol(b'.')) => kept,
            // `@ .a` of MySQL and SQLite would become one parameter.
            (Kind::Param, Kind::Symbol(b'.')) => kept,
            (Kind::Symbol(b'.'), _) | (_, Kind::Symbol(b'.')) => false,
            // `x::int`
            (_, Kind::Symbol(b':')) if self.is_cast(at) => false,
            (Kind::Symbol(b':'), _) if at >= 2 && self.is_cast(at - 2) => false,
            (Kind::Symbol(x), Kind::Symbol(y)) if is_operator(x) && is_operator(y) => {
                // `a != -1`, but `~-1`, where both are signs.
                !atom.glued || self.is_split(at) && !self.is_sign(self.operator_start(at))
            }
            (Kind::Symbol(b':' | b'$'), _) | (_, Kind::Symbol(b':' | b'$')) => kept,
            (Kind::Symbol(b'&'), _) | (_, Kind::Symbol(b'&'))
                if self.dialect == Dialect::Oracle =>
            {
                kept
            }
            // `%s` and `%(name)s` belong to a program that fills them in.
            (Kind::Symbol(b'%'), Kind::Word | Kind::Symbol(b'('))
                if !before.glued || self.is_sign(at - 1) =>
            {
                kept
            }
            (Kind::Symbol(b')'), Kind::Word)
                if atom.glued
                    && at >= 4
                    && self.atoms[at - 3].token.is(b'(')
                    && self.atoms[at - 4].token.is(b'%') =>
            {
                false
            }
            (Kind::Symbol(b'@'), _) | (_, Kind::Symbol(b'@'))
                if self.dialect == Dialect::Oracle =>
            {
                kept
            }
            // Only a sign in front of a value sticks to it, not the end of an operator: `<@ b`.
            (Kind::Symbol(b'%' | b'?' | b'@'), _)
                if self.is_sign(at - 1) && !self.is_tail(at - 1) =>
            {
                kept
            }
            (Kind::Symbol(b'-' | b'+' | b'~' | b'!'), _)
                if self.is_sign(at - 1) && !self.is_tail(at - 1) =>
            {
                false
            }
            (_, Kind::Symbol(b'(')) => self.space_before_paren(at),
            (Kind::Word | Kind::Quoted | Kind::Param, Kind::Symbol(b'['))
            | (Kind::Symbol(b')' | b']'), Kind::Symbol(b'[')) => kept,
            (Kind::Word, Kind::String) => {
                kept || BEFORE_STRINGS.contains(&format!(" {} ", before.word))
            }
            _ => true,
        }
    }

    /// Whether the symbol at `at` is a later part of an operator.
    fn is_tail(&self, at: usize) -> bool {
        let operator = |token: &Token| matches!(token.kind, Kind::Symbol(s) if is_operator(s));
        at > 0 && self.atoms[at].glued && operator(&self.atoms[at - 1].token) && !self.is_split(at)
    }

    /// Whether the atom at `at` is the first of the two colons of a cast.
    fn is_cast(&self, at: usize) -> bool {
        let colon = |at: usize| self.atoms.get(at).is_some_and(|a| a.token.is(b':'));
        colon(at) && colon(at + 1) && self.atoms[at + 1].glued
    }

    /// Where the operator begins that the symbol at `at` is written together with.
    fn operator_start(&self, at: usize) -> usize {
        let mut start = at;
        while start > 0
            && at - start < LONGEST_OPERATOR
            && self.atoms[start].glued
            && matches!(self.atoms[start - 1].token.kind, Kind::Symbol(s) if is_operator(s))
        {
            start -= 1;
        }
        start
    }

    /// Whether `=-1` can be written as `= -1`, see [`splits`].
    fn is_split(&self, at: usize) -> bool {
        let operator =
            |at: usize| matches!(self.atoms[at].token.kind, Kind::Symbol(s) if is_operator(s));
        let sign = |at: usize| {
            let token = &self.atoms[at].token;
            token.is(b'+') || token.is(b'-')
        };
        if !sign(at) {
            return false;
        }
        let start = self.operator_start(at);
        let mut end = at + 1;
        while end < self.atoms.len()
            && end - at < LONGEST_OPERATOR
            && self.atoms[end].glued
            && operator(end)
        {
            end += 1;
        }
        let special = (start..end).any(|at| {
            let token = &self.atoms[at].token;
            matches!(token.kind, Kind::Symbol(s) if b"~!@#^&|`?%".contains(&s))
        });
        let apart = self.dialect != Dialect::Postgres || !special;
        start < at && apart && (at..end).all(sign)
    }

    fn space_before_paren(&self, at: usize) -> bool {
        let before = &self.atoms[at - 1];
        let kept = !self.atoms[at].glued;
        match before.token.kind {
            Kind::Word | Kind::Quoted => {
                let owner = at.checked_sub(2).map_or("", |at| &self.atoms[at].word);
                // `insert into t (a)`, `create table s.t (`.
                let mut first = at - 1;
                while first >= 2 && self.atoms[first - 1].token.is(b'.') {
                    first -= 2;
                }
                let owner = match first.checked_sub(1) {
                    Some(at) if first + 1 != at => &self.atoms[at].word,
                    _ => owner,
                };
                let owned = match owner {
                    "into" | "table" | "references" | "exists" | "view" => true,
                    // `create index i on t (a)`
                    "on" => self.atoms[0].word == "create",
                    // `using btree (a)`
                    "using" => self.atoms[0].word == "create",
                    _ => false,
                };
                // Names for the columns of a subquery: `(...) as t (a, b)`.
                let closes = |back: usize| {
                    at.checked_sub(back)
                        .is_some_and(|at| self.atoms[at].token.is(b')'))
                };
                // Names follow, so that `cast(sum(a) as decimal(10, 2))` stays.
                let names = self
                    .atoms
                    .get(at + 1)
                    .is_some_and(|next| matches!(next.token.kind, Kind::Word | Kind::Quoted));
                let sampling = matches!(&*before.word, "seed" | "repeatable");
                let alias = names && !sampling && (closes(2) || owner == "as" && closes(3));
                // `partition by range (at)`
                let way = owner == "by" && matches!(&*before.word, "range" | "list" | "hash");
                let target = (owned || alias || way) && !takes_a_space(&before.word);
                // `values(a)` as a function in MySQL.
                let function = before.word == "values"
                    && at >= 2
                    && matches!(self.atoms[at - 2].token.kind, Kind::Symbol(s) if s != b')');
                if function {
                    return kept;
                }
                // `when not matched then insert (a)`, which in MySQL is a function.
                let merge = before.word == "insert" && self.dialect != Dialect::Mysql;
                if target || merge || takes_a_space(&before.word) {
                    true
                } else if self.dialect == Dialect::Mysql || !self.known {
                    // It can matter to MySQL.
                    kept
                } else {
                    false
                }
            }
            Kind::Symbol(b')' | b']') => kept,
            _ => true,
        }
    }

    // Atoms

    fn comment(comment: &Comment<'a>, docs: &mut Vec<Doc<'a>>) {
        if comment.blank {
            docs.push(Doc::Blank);
        }
        docs.push(Doc::Fresh);
        docs.push(Doc::Text(Cow::Borrowed(comment.text)));
        docs.push(if comment.ends_line {
            Doc::Hard
        } else {
            Doc::Space
        });
    }

    /// The comments above an atom.
    fn above(&self, at: usize) -> Doc<'a> {
        let atom: &'a Atom<'a> = &self.atoms[at];
        let mut docs = Vec::new();
        for comment in &atom.leading {
            Self::comment(comment, &mut docs);
        }
        // An empty line that groups the items of a list.
        if atom.blank && atom.leading.is_empty() && at > 0 && self.atoms[at - 1].token.is(b',') {
            docs.push(Doc::Blank);
        }
        match (docs.is_empty(), atom.leading.is_empty()) {
            (true, _) => Doc::Nil,
            (_, true) => Doc::Concat(docs),
            _ => Doc::Above(Box::new(Doc::Concat(docs))),
        }
    }

    /// What stands between an item and the next: a comma that a comment has pushed to the next
    /// line stays in front of its item.
    fn between(&self, comma: Option<usize>) -> Doc<'a> {
        let pushed = comma.is_some_and(|at| {
            let before = &self.atoms[at - 1];
            before.trailing.iter().any(|comment| comment.to_end)
        });
        match pushed {
            true => Doc::Space,
            false => Doc::Line,
        }
    }

    /// An atom with the comments behind it.
    fn bare(&self, at: usize) -> Doc<'a> {
        let atom: &'a Atom<'a> = &self.atoms[at];
        if atom.trailing.is_empty() {
            return Doc::Text(self.text(at));
        }
        let mut docs = vec![Doc::Text(self.text(at))];
        Self::behind(atom, &mut docs);
        Doc::Concat(docs)
    }

    /// The comments behind an atom, in its line.
    fn behind(atom: &'a Atom<'a>, docs: &mut Vec<Doc<'a>>) {
        for comment in &atom.trailing {
            docs.push(Doc::Space);
            docs.push(Doc::Text(Cow::Borrowed(comment.text)));
            // A block comment that happens to be last in its line forces nothing: after
            // formatting it can be, or not.
            docs.push(if comment.to_end {
                Doc::LineEnd
            } else {
                Doc::Space
            });
        }
    }

    fn atom(&self, at: usize) -> Doc<'a> {
        match self.above(at) {
            Doc::Nil => self.bare(at),
            above => Doc::Concat(vec![above, self.bare(at)]),
        }
    }

    /// The blank, or none, before the atom at `at`.
    fn gap(&self, at: usize) -> Doc<'a> {
        if at > 0 && self.space(at) {
            Doc::Space
        } else {
            Doc::Nil
        }
    }

    // Expressions

    fn node(&self, node: &Node) -> Doc<'a> {
        match node {
            &Node::Atom(at) => self.atom(at),
            Node::Paren { open, close, inner } => self.paren(*open, *close, inner),
            Node::Case { open, close, inner } => self.case(*open, *close, inner),
        }
    }

    /// Nodes one after the other. A long calculation breaks before its operators: before `+`,
    /// `-` and `||`, or before `*` and `/` if there are none of these.
    fn sequence(&self, nodes: &[Node]) -> Doc<'a> {
        let weak = nodes.iter().any(|node| self.operator(node, b"+-|"));
        let operators: &[u8] = match self.dialect {
            _ if weak => b"+-|",
            // SQL*Plus runs what it has at a line that begins with `/`.
            Dialect::Oracle => b"*",
            _ => b"*/",
        };
        let mut parts = Vec::new();
        let mut docs = Vec::with_capacity(2 * nodes.len());
        for (index, node) in nodes.iter().enumerate() {
            if index > 0 {
                if self.operator(node, operators) {
                    parts.push(Doc::Concat(std::mem::take(&mut docs)));
                } else {
                    docs.push(self.gap(node.first()));
                }
            }
            docs.push(self.node(node));
        }
        if parts.is_empty() {
            return match docs.len() {
                1 => docs.pop().unwrap_or(Doc::Nil),
                _ => Doc::Concat(docs),
            };
        }
        parts.push(Doc::Concat(docs));
        group(vec![indent(Doc::Fill(parts))])
    }

    /// Whether this is one of these operators, with something on both sides.
    fn operator(&self, node: &Node, operators: &[u8]) -> bool {
        let &Node::Atom(at) = node else { return false };
        let atom = &self.atoms[at];
        let operand = self
            .atoms
            .get(at + 1)
            .is_some_and(|next| !next.token.is(b')') && !next.token.is(b','));
        if at == 0 || !operand || self.is_sign(at) || !self.space(at) {
            return false;
        }
        let next = &self.atoms[at + 1];
        match atom.token.kind {
            Kind::Symbol(b'|') => operators.contains(&b'|') && next.token.is(b'|') && next.glued,
            // Not `->` and its like.
            Kind::Symbol(symbol) => {
                let part = matches!(next.token.kind, Kind::Symbol(s) if is_operator(s));
                // Only what stays together counts, or the next run would decide otherwise.
                operators.contains(&symbol) && !(next.glued && part && !self.is_split(at + 1))
            }
            _ => false,
        }
    }

    /// The parts of a condition that are joined by `word`, each with the atom of the word
    /// before it.
    fn chain<'n>(&self, nodes: &'n [Node], word: &str) -> Vec<(Option<usize>, &'n [Node])> {
        let mut parts = Vec::new();
        let mut between = 0;
        let mut start = 0;
        let mut before = None;
        for (index, node) in nodes.iter().enumerate() {
            let &Node::Atom(at) = node else { continue };
            let here = &*self.atoms[at].word;
            if here == "between" {
                between += 1;
            } else if here == "and" && between > 0 {
                between -= 1;
            } else if here == word && index > start && index + 1 < nodes.len() {
                parts.push((before, &nodes[start..index]));
                before = Some(at);
                start = index + 1;
            }
        }
        parts.push((before, &nodes[start..]));
        parts
    }

    /// A condition, with a line for each `or` and `and` when it doesn't fit. With `hang` these
    /// lines stand a step further in than the first one, as behind `where`.
    fn expression(&self, nodes: &[Node], hang: bool) -> Doc<'a> {
        if nodes.is_empty() {
            return Doc::Nil;
        }
        let ors = self.chain(nodes, "or");
        if ors.len() == 1 {
            return self.ands(nodes, hang);
        }
        let mut docs = Vec::new();
        let mut broken = false;
        for (before, part) in ors {
            // Where `and` binds more, its lines stand further in than those of `or`.
            let binds = self.chain(part, "and").len() > 1;
            match before {
                None => docs.push(match binds {
                    true => indent(self.ands(part, hang)),
                    false => self.ands(part, hang),
                }),
                Some(at) => {
                    broken |= self.broken_at(at);
                    let mut tail = self.joined_by(at);
                    tail.push(self.ands(part, true));
                    docs.push(match hang {
                        true => indent(Doc::Concat(tail)),
                        false => Doc::Concat(tail),
                    });
                }
            }
        }
        group_if(broken, docs)
    }

    /// Whether somebody has ended a line before or behind the `and` or `or` at `at`.
    fn broken_at(&self, at: usize) -> bool {
        self.atoms[at].new_line || self.atoms.get(at + 1).is_some_and(|next| next.new_line)
    }

    /// `and` or `or` between two parts of a condition: at the start of a line, unless a comment
    /// behind it would leave it there alone.
    fn joined_by(&self, at: usize) -> Vec<Doc<'a>> {
        match self.atoms[at].trailing.iter().any(|comment| comment.to_end) {
            true => vec![Doc::Space, self.atom(at), Doc::Line],
            false => vec![Doc::Line, self.atom(at), Doc::Space],
        }
    }

    fn ands(&self, nodes: &[Node], hang: bool) -> Doc<'a> {
        let parts = self.chain(nodes, "and");
        if parts.len() == 1 {
            return self.sequence(nodes);
        }
        let mut docs = Vec::new();
        let mut tail = Vec::new();
        let mut broken = false;
        for (before, part) in parts {
            match before {
                None => docs.push(self.sequence(part)),
                Some(at) => {
                    broken |= self.broken_at(at);
                    tail.extend(self.joined_by(at));
                    tail.push(self.sequence(part));
                }
            }
        }
        docs.push(match hang {
            true => indent(Doc::Concat(tail)),
            false => Doc::Concat(tail),
        });
        group_if(broken, docs)
    }

    fn is_condition(&self, nodes: &[Node]) -> bool {
        nodes
            .iter()
            .any(|node| matches!(self.word(Some(node)), "and" | "or"))
    }

    /// The items of a list, each with the comma behind it.
    fn items<'n>(&self, nodes: &'n [Node]) -> Vec<(&'n [Node], Option<usize>)> {
        let mut items = Vec::new();
        let mut start = 0;
        for (index, node) in nodes.iter().enumerate() {
            if let &Node::Atom(at) = node
                && self.atoms[at].token.is(b',')
            {
                items.push((&nodes[start..index], Some(at)));
                start = index + 1;
            }
        }
        items.push((&nodes[start..], None));
        items
    }

    /// Whether a line ends before the node, in the text as somebody has written it.
    fn new_line(&self, node: Option<&Node>) -> bool {
        node.is_some_and(|node| self.atoms[node.first()].new_line)
    }

    /// Whether the database names the column of this item after its text: then not even a blank
    /// may change, nor the case of `null`, because a query or a view outside can ask for the
    /// column. That is so for whatever has no alias, also `(a+b)`, `case` and a query as a value.
    fn needs_blanks(&self, nodes: &[Node]) -> bool {
        let named = !self.known || matches!(self.dialect, Dialect::Mysql | Dialect::Sqlite);
        let word = |node: &Node| {
            matches!(node, &Node::Atom(at)
                if matches!(self.atoms[at].token.kind, Kind::Word | Kind::Quoted | Kind::String))
        };
        let alias = match nodes {
            [.., before, last] if word(last) => {
                self.word(Some(before)) == "as"
                    || matches!(before, Node::Paren { .. } | Node::Case { .. })
                        && !self.dialect.is_reserved(self.word(Some(last)))
            }
            _ => false,
        };
        named && !alias
    }

    /// An expression with its blanks as they are.
    fn verbatim(&self, nodes: &[Node]) -> Doc<'a> {
        let source: &'a str = self.source;
        let (Some(first), Some(last)) = (nodes.first(), nodes.last()) else {
            return Doc::Nil;
        };
        let first = first.first();
        let last = last.last();
        let atom: &'a Atom<'a> = &self.atoms[last];
        let text = &source[self.atoms[first].token.start..atom.token.end];
        let mut docs = vec![self.above(first), Doc::Text(Cow::Borrowed(text))];
        Self::behind(atom, &mut docs);
        Doc::Concat(docs)
    }

    fn item(&self, nodes: &[Node], comma: Option<usize>) -> Doc<'a> {
        self.named_item(nodes, comma, false)
    }

    /// An item of a list, `named` when its text is the name of a column.
    fn named_item(&self, nodes: &[Node], comma: Option<usize>, named: bool) -> Doc<'a> {
        let doc = match named && self.needs_blanks(nodes) {
            true => self.verbatim(nodes),
            false => self.expression(nodes, true),
        };
        match comma {
            Some(at) => Doc::Concat(vec![group(vec![doc]), self.atom(at)]),
            None => group(vec![doc]),
        }
    }

    /// The items, each on a line of its own when they don't fit.
    fn list(&self, nodes: &[Node], named: bool) -> Vec<Doc<'a>> {
        let mut docs = Vec::new();
        let mut before = None;
        for (index, (item, comma)) in self.items(nodes).into_iter().enumerate() {
            if index > 0 {
                docs.push(self.between(before));
            }
            docs.push(self.named_item(item, comma, named));
            before = comma;
        }
        docs
    }

    fn is_literal(&self, nodes: &[Node]) -> bool {
        let literal = |at: usize| {
            let atom = &self.atoms[at];
            matches!(atom.token.kind, Kind::Number | Kind::String | Kind::Param)
                || matches!(&*atom.word, "null" | "true" | "false" | "default")
        };
        // `'x'::text` is a value like `'x'`.
        let end = (1..nodes.len())
            .find(|&at| self.symbol(nodes.get(at), b':') && self.symbol(nodes.get(at + 1), b':'))
            .unwrap_or(nodes.len());
        match &nodes[..end] {
            [Node::Atom(at)] => literal(*at),
            [Node::Atom(sign), Node::Atom(at)] => self.atoms[*sign].token.is(b'-') && literal(*at),
            _ => false,
        }
    }

    fn is_query(&self, nodes: &[Node]) -> bool {
        match nodes.first() {
            Some(Node::Paren { inner, open, .. }) => {
                self.atoms[*open].token.is(b'(') && self.is_query(inner)
            }
            first => matches!(
                self.word(first),
                "select" | "with" | "values" | "insert" | "update" | "delete" | "merge"
            ),
        }
    }

    /// What stands in `over (...)`, `filter (...)` and `within group (...)`.
    fn is_window(&self, open: usize, nodes: &[Node]) -> bool {
        let before = open.checked_sub(1).map_or("", |at| &self.atoms[at].word);
        matches!(before, "over" | "filter" | "group")
            || matches!(
                (self.word(nodes.first()), self.word(nodes.get(1))),
                ("partition" | "order", "by")
            )
    }

    fn paren(&self, open: usize, close: usize, inner: &[Node]) -> Doc<'a> {
        // A line that somebody has ended behind the opening one.
        let broken = self.new_line(inner.first());
        let around = |content: Doc<'a>, broken: bool| {
            // Comments above the closing one belong inside.
            group_if(
                broken,
                vec![
                    self.atom(open),
                    indent(Doc::Concat(vec![Doc::Soft, content, self.above(close)])),
                    Doc::Soft,
                    self.bare(close),
                ],
            )
        };
        let tight = |content: Doc<'a>| {
            Doc::Concat(vec![
                self.atom(open),
                content,
                self.above(close),
                self.bare(close),
            ])
        };
        if inner.is_empty() {
            return tight(Doc::Nil);
        }
        let round = self.atoms[open].token.is(b'(');
        // To SQLite `[a b]` is a name.
        if !round && !self.known {
            let source: &'a str = self.source;
            let atom: &'a Atom<'a> = &self.atoms[close];
            let text = &source[self.atoms[open].token.start..atom.token.end];
            let mut docs = vec![self.above(open), Doc::Text(Cow::Borrowed(text))];
            Self::behind(atom, &mut docs);
            return Doc::Concat(docs);
        }
        if round && self.is_query(inner) {
            return around(self.query(inner, true), broken);
        }
        if round && self.is_window(open, inner) {
            return around(self.window(inner), broken);
        }
        let items = self.items(inner);
        if let [(item, None)] = items[..] {
            let long = self.is_condition(item)
                || item.iter().any(|node| matches!(node, Node::Case { .. }));
            return match long {
                true => around(self.expression(item, false), false),
                false => tight(self.sequence(item)),
            };
        }
        if items.iter().all(|(item, _)| self.is_literal(item)) {
            let items = items.into_iter();
            let items = items.map(|(item, comma)| self.item(item, comma)).collect();
            return around(Doc::Fill(items), false);
        }
        if let Some((front, back)) = self.pairs(open, &items).filter(|_| round) {
            return around(Doc::Concat(self.paired(&items, front, back)), false);
        }
        around(Doc::Concat(self.list(inner, false)), false)
    }

    /// Arguments that are keys and values, as in `json_object` and `decode`: how many stand
    /// before the pairs, and how many behind them.
    fn pairs(&self, open: usize, items: &[(&[Node], Option<usize>)]) -> Option<(usize, usize)> {
        let name = open.checked_sub(1).map(|at| &self.atoms[at])?;
        if name.token.kind != Kind::Word {
            return None;
        }
        // `decode(value, 1, 'a', 2, 'b', 'else')`
        let decode = name.word == "decode";
        let front = usize::from(decode);
        let rest = items.len().checked_sub(front)?;
        let back = usize::from(decode && rest % 2 == 1);
        let middle = rest - back;
        let key = |item: &[Node]| match item {
            [Node::Atom(at)] => self.atoms[*at].token.kind == Kind::String,
            _ => false,
        };
        let keys = items.iter().skip(front).take(middle).step_by(2);
        let are_keys = keys
            .into_iter()
            .all(|(item, _)| key(item) || decode && self.is_literal(item));
        (middle >= 4 && middle % 2 == 0 && are_keys).then_some((front, back))
    }

    /// Each key with its value on a line.
    fn paired(
        &self,
        items: &[(&[Node], Option<usize>)],
        front: usize,
        back: usize,
    ) -> Vec<Doc<'a>> {
        let mut docs = Vec::new();
        let mut at = 0;
        let mut comma_before = None;
        while at < items.len() {
            if at > 0 {
                docs.push(self.between(comma_before));
            }
            let (first, comma) = items[at];
            let pair = at >= front && at + back < items.len();
            if pair && let Some(&(second, last)) = items.get(at + 1) {
                docs.push(group(vec![
                    self.item(first, comma),
                    indent(Doc::Concat(vec![
                        self.between(comma),
                        self.item(second, last),
                    ])),
                ]));
                comma_before = last;
                at += 2;
            } else {
                docs.push(self.item(first, comma));
                comma_before = comma;
                at += 1;
            }
        }
        docs
    }

    /// `partition by`, `order by` and the frame, a line each when they don't fit.
    fn window(&self, nodes: &[Node]) -> Doc<'a> {
        let mut docs = Vec::new();
        let mut start = 0;
        let mut broken = false;
        let begins = |index: usize| {
            let word = self.word(nodes.get(index));
            let next = self.word(nodes.get(index + 1));
            let before = index
                .checked_sub(1)
                .map_or("", |at| self.word(nodes.get(at)));
            matches!(word, "partition" | "order") && next == "by" && before != "by"
                || matches!(word, "rows" | "range" | "groups") && index > 0 && before != "by"
                || word == "where" && index == 0
        };
        for index in 1..=nodes.len() {
            if index < nodes.len() && !begins(index) {
                continue;
            }
            if start > 0 {
                docs.push(Doc::Line);
                broken |= self.new_line(nodes.get(start));
            }
            let part = &nodes[start..index];
            let words = match self.word(part.first()) {
                "partition" | "order" => 2.min(part.len()),
                "where" => 1,
                _ => 0,
            };
            let (head, rest) = part.split_at(words);
            docs.push(if head.is_empty() || rest.is_empty() {
                self.sequence(part)
            } else if self.word(head.first()) == "where" {
                self.condition(head, rest)
            } else {
                self.headed(head, rest, false)
            });
            start = index;
        }
        // Three parts and more get their lines together with the parentheses around them.
        match broken {
            false if docs.len() >= 5 => Doc::Concat(docs),
            _ => group_if(broken, docs),
        }
    }

    /// The words of a clause and its list: on one line, or each item below. A list that somebody
    /// has broken stays broken. `named` when the items name the columns of a query.
    fn headed(&self, words: &[Node], rest: &[Node], named: bool) -> Doc<'a> {
        let head = self.sequence(words);
        let items = self.items(rest);
        let mut broken = items.iter().any(|(item, _)| self.new_line(item.first()));
        if items.len() == 1 {
            let item = self.named_item(rest, None, named);
            broken &= matches!(self.word(words.first()), "select" | "set");
            if broken || matches!(rest.first(), Some(Node::Case { .. })) {
                let below = indent(Doc::Concat(vec![Doc::Line, item]));
                return group_if(broken, vec![head, below]);
            }
            let gap = self.gap(rest[0].first());
            return Doc::Concat(vec![head, gap, item]);
        }
        let mut docs = vec![Doc::Line];
        docs.extend(self.list(rest, named));
        group_if(broken, vec![head, indent(Doc::Concat(docs))])
    }

    fn condition(&self, words: &[Node], rest: &[Node]) -> Doc<'a> {
        let gap = self.gap(rest[0].first());
        group(vec![self.sequence(words), gap, self.expression(rest, true)])
    }

    fn case(&self, open: usize, close: usize, inner: &[Node]) -> Doc<'a> {
        let branches: Vec<usize> = (0..inner.len())
            .filter(|&index| matches!(self.word(inner.get(index)), "when" | "else"))
            .collect();
        let whens = branches
            .iter()
            .filter(|&&index| self.word(inner.get(index)) == "when")
            .count();
        let first = branches.first().copied().unwrap_or(inner.len());
        let mut head = vec![self.atom(open)];
        if first > 0 {
            head.push(self.gap(inner[0].first()));
            head.push(self.sequence(&inner[..first]));
        }
        let mut body = Vec::new();
        for (number, &start) in branches.iter().enumerate() {
            let end = branches.get(number + 1).copied().unwrap_or(inner.len());
            let branch = &inner[start..end];
            body.push(Doc::Line);
            let word = self.node(&branch[0]);
            let then = branch
                .iter()
                .position(|node| self.word(Some(node)) == "then");
            let rest = &branch[1..];
            body.push(match then {
                Some(then) if then > 1 && then + 1 < branch.len() => group(vec![
                    word,
                    Doc::Space,
                    indent(self.expression(&branch[1..then], true)),
                    indent(Doc::Concat(vec![
                        Doc::Line,
                        self.node(&branch[then]),
                        Doc::Space,
                        group(vec![self.expression(&branch[then + 1..], true)]),
                    ])),
                ]),
                _ => match rest.first() {
                    Some(next) => {
                        let gap = self.gap(next.first());
                        group(vec![word, gap, self.expression(rest, true)])
                    }
                    None => word,
                },
            });
        }
        head.push(indent(Doc::Concat(vec![
            Doc::Concat(body),
            self.above(close),
        ])));
        head.push(Doc::Line);
        head.push(self.bare(close));
        let broken = branches
            .iter()
            .any(|&index| self.new_line(inner.get(index)));
        group_if(whens >= 3 || broken, head)
    }

    // Queries

    fn statement(&self, nodes: &[Node]) -> Option<Doc<'a>> {
        match self.word(nodes.first()) {
            "select" | "values" | "insert" | "update" | "delete" => Some(self.query(nodes, false)),
            "replace" if matches!(self.dialect, Dialect::Mysql | Dialect::Sqlite) => {
                Some(self.query(nodes, false))
            }
            "with" => {
                let merge = nodes.iter().any(|node| self.word(Some(node)) == "merge");
                (!merge).then(|| self.query(nodes, false))
            }
            "merge" => Some(self.merge(nodes)),
            "create" => self.create(nodes),
            "alter" => self.alter(nodes),
            "explain" => self.explain(nodes),
            _ => match nodes.first() {
                Some(Node::Paren { inner, .. }) if self.is_query(inner) => {
                    Some(self.query(nodes, false))
                }
                _ => None,
            },
        }
    }

    fn explain(&self, nodes: &[Node]) -> Option<Doc<'a>> {
        let start = (1..nodes.len()).find(|&index| {
            matches!(
                self.word(nodes.get(index)),
                "select" | "with" | "values" | "insert" | "update" | "delete" | "merge"
            )
        })?;
        let rest = self.statement(&nodes[start..])?;
        Some(group(vec![self.sequence(&nodes[..start]), Doc::Line, rest]))
    }

    fn alter(&self, nodes: &[Node]) -> Option<Doc<'a>> {
        if self.word(nodes.get(1)) != "table" {
            return None;
        }
        let mut name = 2;
        while matches!(self.word(nodes.get(name)), "if" | "exists" | "only") {
            name += 1;
        }
        while self.symbol(nodes.get(name + 1), b'.') {
            name += 2;
        }
        // Without a name this is no statement, and a line could take two colons apart: `: :int`.
        if let Some(&Node::Atom(at)) = nodes.get(name)
            && matches!(self.atoms[at].token.kind, Kind::Symbol(_))
        {
            return None;
        }
        let actions = nodes.get(name + 1..).filter(|rest| !rest.is_empty())?;
        let head = self.sequence(&nodes[..=name]);
        let mut docs = Vec::new();
        for (index, (item, comma)) in self.items(actions).into_iter().enumerate() {
            docs.push(if index == 0 { Doc::Line } else { Doc::Hard });
            docs.push(self.definition(item, comma));
        }
        Some(group(vec![head, indent(Doc::Concat(docs))]))
    }

    fn create(&self, nodes: &[Node]) -> Option<Doc<'a>> {
        let mut at = 1;
        while matches!(
            self.word(nodes.get(at)),
            "or" | "replace"
                | "temp"
                | "temporary"
                | "global"
                | "local"
                | "unlogged"
                | "materialized"
                | "unique"
                | "force"
                | "editionable"
                | "private"
        ) {
            at += 1;
        }
        match self.word(nodes.get(at)) {
            "table" => Some(self.create_table(nodes)),
            "view" => self.create_view(nodes),
            "index" => Some(self.create_index(nodes)),
            _ => None,
        }
    }

    fn create_view(&self, nodes: &[Node]) -> Option<Doc<'a>> {
        let as_at = (0..nodes.len()).find(|&index| self.word(nodes.get(index)) == "as")?;
        let query = &nodes[as_at + 1..];
        if !self.is_query(query) {
            return None;
        }
        // `with check option` behind the query.
        let end = (1..query.len())
            .rfind(|&index| self.word(query.get(index)) == "with")
            .filter(|&index| {
                query[index..]
                    .iter()
                    .any(|node| matches!(self.word(Some(node)), "option" | "only" | "data"))
            })
            .unwrap_or(query.len());
        let mut docs = vec![
            self.sequence(&nodes[..=as_at]),
            Doc::Line,
            self.query(&query[..end], true),
        ];
        if end < query.len() {
            docs.push(Doc::Line);
            docs.push(self.sequence(&query[end..]));
        }
        Some(group_if(self.new_line(query.first()), docs))
    }

    fn create_index(&self, nodes: &[Node]) -> Doc<'a> {
        let breaks: Vec<usize> = (1..nodes.len())
            .filter(|&index| matches!(self.word(nodes.get(index)), "on" | "where" | "include"))
            .collect();
        let mut docs = Vec::new();
        let mut start = 0;
        for end in breaks.into_iter().chain([nodes.len()]) {
            if start > 0 {
                docs.push(Doc::Line);
            }
            let part = &nodes[start..end];
            docs.push(match self.word(part.first()) {
                "where" if part.len() > 1 => self.condition(&part[..1], &part[1..]),
                _ => self.sequence(part),
            });
            start = end;
        }
        group(vec![indent(Doc::Concat(docs))])
    }

    /// A column or a constraint of a table, or what `alter table` does. A long one breaks before
    /// `references`, and then before `on delete`.
    fn definition(&self, nodes: &[Node], comma: Option<usize>) -> Doc<'a> {
        let references = (1..nodes.len()).find(|&at| self.word(nodes.get(at)) == "references");
        let doc = match references {
            None => group(vec![self.sequence(nodes)]),
            Some(references) => {
                let on = (references..nodes.len()).find(|&at| {
                    self.word(nodes.get(at)) == "on"
                        && matches!(self.word(nodes.get(at + 1)), "delete" | "update")
                });
                let tail = match on {
                    Some(on) => group_if(
                        self.new_line(nodes.get(on)),
                        vec![
                            self.sequence(&nodes[references..on]),
                            indent(Doc::Concat(vec![Doc::Line, self.sequence(&nodes[on..])])),
                        ],
                    ),
                    None => self.sequence(&nodes[references..]),
                };
                group_if(
                    self.new_line(nodes.get(references)),
                    vec![
                        self.sequence(&nodes[..references]),
                        indent(Doc::Concat(vec![Doc::Line, tail])),
                    ],
                )
            }
        };
        match comma {
            Some(comma) => Doc::Concat(vec![doc, self.atom(comma)]),
            None => doc,
        }
    }

    fn create_table(&self, nodes: &[Node]) -> Doc<'a> {
        let definitions = nodes
            .iter()
            .position(|node| matches!(node, Node::Paren { .. }));
        // `create table t as select ...`
        let query = (1..nodes.len()).find(|&index| {
            self.word(nodes.get(index - 1)) == "as" && self.is_query(&nodes[index..])
        });
        if let Some(query) = query
            && definitions.is_none_or(|definitions| definitions >= query - 1)
        {
            let broken = self.new_line(nodes.get(query));
            return group_if(
                broken,
                vec![
                    self.sequence(&nodes[..query]),
                    Doc::Line,
                    self.query(&nodes[query..], true),
                ],
            );
        }
        let Some(at) = definitions else {
            return self.sequence(nodes);
        };
        let Node::Paren { open, close, inner } = &nodes[at] else {
            return self.sequence(nodes);
        };
        let items = self.items(inner).len();
        let mut body = vec![Doc::Soft];
        let mut before = None;
        for (index, (item, comma)) in self.items(inner).into_iter().enumerate() {
            if index > 0 {
                body.push(self.between(before));
            }
            before = comma;
            body.push(self.definition(item, comma));
        }
        body.push(self.above(*close));
        let list = vec![
            self.atom(*open),
            indent(Doc::Concat(body)),
            Doc::Soft,
            self.bare(*close),
        ];
        let list = group_if(items > 1, list);
        let mut docs = vec![self.sequence(&nodes[..at]), self.gap(*open), list];
        if let Some(next) = nodes.get(at + 1) {
            docs.push(self.gap(next.first()));
            docs.push(self.sequence(&nodes[at + 1..]));
        }
        group(docs)
    }

    fn merge(&self, nodes: &[Node]) -> Doc<'a> {
        let is_branch = |index: usize| {
            self.word(nodes.get(index)) == "when"
                && matches!(self.word(nodes.get(index + 1)), "matched" | "not")
        };
        let branches: Vec<usize> = (0..nodes.len()).filter(|&index| is_branch(index)).collect();
        let first = branches.first().copied().unwrap_or(nodes.len());
        let returning = (first..nodes.len())
            .find(|&index| self.word(nodes.get(index)) == "returning")
            .unwrap_or(nodes.len());
        let using = (1..first)
            .find(|&index| self.word(nodes.get(index)) == "using")
            .unwrap_or(first);
        let mut docs = vec![self.sequence(&nodes[..using])];
        if using < first {
            let part = &nodes[using..first];
            let on = (1..part.len()).find(|&index| self.word(part.get(index)) == "on");
            docs.push(Doc::Hard);
            docs.push(match on {
                Some(on) if on + 1 < part.len() => {
                    let mut tail = vec![Doc::Line, self.node(&part[on])];
                    tail.push(self.gap(part[on + 1].first()));
                    tail.push(self.expression(&part[on + 1..], false));
                    group(vec![self.sequence(&part[..on]), indent(Doc::Concat(tail))])
                }
                _ => self.sequence(part),
            });
        }
        for (number, &start) in branches.iter().enumerate() {
            let end = branches.get(number + 1).copied().unwrap_or(returning);
            let branch = &nodes[start..end.max(start)];
            docs.push(Doc::Hard);
            let then = branch
                .iter()
                .position(|node| self.word(Some(node)) == "then");
            match then {
                Some(then) if then + 1 < branch.len() => {
                    docs.push(self.ands(&branch[..=then], true));
                    let action = &branch[then + 1..];
                    let action = self.query(action, false);
                    docs.push(indent(Doc::Concat(vec![Doc::Hard, action])));
                }
                _ => docs.push(self.sequence(branch)),
            }
        }
        if returning < nodes.len() {
            docs.push(Doc::Hard);
            docs.push(self.query(&nodes[returning..], false));
        }
        Doc::Group(Box::new(Doc::Concat(docs)), true)
    }

    /// Where the clauses of a query begin.
    fn parts(&self, nodes: &[Node]) -> Vec<Part> {
        let mut parts = vec![Part {
            clause: Clause::Plain,
            start: 0,
            words: 0,
        }];
        let mut head = self.word(nodes.first()).to_owned();
        let mut updates = matches!(head.as_str(), "update" | "insert" | "replace");
        let mut join = false;
        let mut index = 0;
        while index < nodes.len() {
            updates |= matches!(self.word(nodes.get(index)), "update" | "insert");
            if head == "with" && self.word(nodes.get(index)) == "delete" {
                head = "delete".to_owned();
            }
            let found = self.clause_at(nodes, index, &head, updates, join);
            let Some((clause, words)) = found else {
                index += 1;
                continue;
            };
            join = clause == Clause::Join;
            if index == 0 {
                parts.clear();
            }
            parts.push(Part {
                clause,
                start: index,
                words,
            });
            index += words.max(1);
        }
        parts
    }

    /// The kind of clause that begins at `index`, and how many words it has.
    fn clause_at(
        &self,
        nodes: &[Node],
        index: usize,
        head: &str,
        updates: bool,
        join: bool,
    ) -> Option<(Clause, usize)> {
        let word = self.word(nodes.get(index));
        if word.is_empty() {
            return None;
        }
        let next = self.word(nodes.get(index + 1));
        let before = index.checked_sub(1).and_then(|at| nodes.get(at));
        let prev = self.word(before);
        // As a name, or behind an operator.
        if let Some(&Node::Atom(at)) = before {
            let token = self.atoms[at].token;
            let operator = matches!(token.kind, Kind::Symbol(s) if is_operator(s));
            if token.is(b'.') || token.is(b',') || prev == "as" || operator && !self.is_star(at) {
                return None;
            }
        }
        let after = nodes.get(index + 1);
        if self.symbol(after, b'.') || self.symbol(after, b',') {
            return None;
        }
        if self.symbol(after, b'=') && word != "set" {
            return None;
        }
        let number = |at: usize| {
            matches!(nodes.get(at), Some(Node::Paren { .. }))
                || matches!(nodes.get(at), Some(&Node::Atom(at))
                    if matches!(self.atoms[at].token.kind, Kind::Number | Kind::Param | Kind::Word))
        };
        let joins = |mut at: usize| {
            while matches!(
                self.word(nodes.get(at)),
                "natural" | "inner" | "left" | "right" | "full" | "cross" | "outer"
            ) {
                at += 1;
            }
            matches!(self.word(nodes.get(at)), "join" | "apply").then_some(at + 1)
        };
        let count = |words: &[&str]| {
            (index + 1..)
                .take_while(|&at| words.contains(&self.word(nodes.get(at))))
                .count()
        };
        Some(match word {
            "select" => {
                let mut words = 1 + count(&[
                    "all",
                    "distinct",
                    "distinctrow",
                    "unique",
                    "high_priority",
                    "straight_join",
                    "sql_small_result",
                    "sql_big_result",
                    "sql_buffer_result",
                    "sql_no_cache",
                    "sql_calc_found_rows",
                ]);
                // `distinct on (a)`, and hints in comments stay with the words.
                if self.word(nodes.get(index + words)) == "on" {
                    words += 1;
                    if matches!(nodes.get(index + words), Some(Node::Paren { .. })) {
                        words += 1;
                    }
                }
                (Clause::List, words)
            }
            "with" if index == 0 => (Clause::With, 1 + count(&["recursive"])),
            // `insert into t with x as (...) select`
            "with" if head == "insert" && self.word(nodes.get(index + 2)) == "as" => {
                (Clause::With, 1 + count(&["recursive"]))
            }
            "from" => {
                let two = index.checked_sub(2).and_then(|at| nodes.get(at));
                if prev == "distinct" && matches!(self.word(two), "is" | "not") || prev == "delete"
                {
                    return None;
                }
                (Clause::List, 1)
            }
            "where" => (Clause::Condition, 1),
            "having" | "qualify" => (Clause::Condition, 1),
            "group" if next == "by" && prev != "for" => (Clause::List, 2),
            "order" if next == "by" && prev != "for" => (Clause::List, 2),
            "order" if next == "siblings" => (Clause::List, 3),
            "window" if self.word(nodes.get(index + 2)) == "as" => (Clause::List, 1),
            "limit" | "offset" if number(index + 1) && prev != "reject" => (Clause::Plain, 1),
            "fetch" if matches!(next, "first" | "next") => (Clause::Plain, 1),
            "for"
                if matches!(next, "update" | "share" | "no" | "key" | "read")
                    && prev != "index" =>
            {
                (Clause::Plain, 1)
            }
            "lock" if next == "in" => (Clause::Plain, 1),
            "union" | "intersect" | "except" => {
                (Clause::SetOperator, 1 + count(&["all", "distinct"]))
            }
            "minus" if self.dialect == Dialect::Oracle => (Clause::SetOperator, 1),
            "values" | "value"
                if index == 0
                    || matches!(head, "insert" | "replace" | "with" | "when" | "values") =>
            {
                if word == "value" && !matches!(head, "insert" | "replace") {
                    return None;
                }
                (Clause::Values, 1)
            }
            "default" if next == "values" => (Clause::Plain, 2),
            "returning" => (Clause::List, 1),
            "set" if updates && !matches!(prev, "character" | "delete") => (Clause::List, 1),
            "on" if matches!(next, "conflict" | "duplicate") => {
                // `on conflict (a) where b do update` and `on duplicate key update`.
                let mut words = 2;
                if next == "duplicate" {
                    words += 2;
                    (Clause::List, words)
                } else {
                    while index + words < nodes.len()
                        && !matches!(self.word(nodes.get(index + words)), "update" | "nothing")
                    {
                        words += 1;
                    }
                    (Clause::Plain, words + 1)
                }
            }
            "natural" | "inner" | "left" | "right" | "full" | "cross" | "outer"
                if !matches!(
                    prev,
                    "natural" | "inner" | "left" | "right" | "full" | "cross" | "outer"
                ) =>
            {
                (Clause::Join, joins(index)? - index)
            }
            "join" | "straight_join"
                if !matches!(
                    prev,
                    "natural" | "inner" | "left" | "right" | "full" | "cross" | "outer" | "select"
                ) =>
            {
                (Clause::Join, 1)
            }
            "using" if !join && head == "delete" => (Clause::List, 1),
            "connect" if next == "by" => (
                Clause::Condition,
                2 + usize::from(self.word(nodes.get(index + 2)) == "nocycle"),
            ),
            "start" if next == "with" => (Clause::Condition, 2),
            "into" if matches!(head, "select" | "with") && !matches!(prev, "insert" | "merge") => {
                (Clause::List, 1)
            }
            // Each table of `insert all` and `insert first` in Oracle, with its condition.
            "when" | "else"
                if head == "insert" && matches!(self.word(nodes.get(1)), "all" | "first") =>
            {
                (Clause::Plain, 1)
            }
            "into"
                if head == "insert"
                    && matches!(self.word(nodes.get(1)), "all" | "first")
                    && !matches!(prev, "insert" | "errors") =>
            {
                (Clause::Plain, 1)
            }
            "insert" | "replace"
                if index == 0 || matches!(nodes.get(index - 1), Some(Node::Paren { .. })) =>
            {
                let mut words = 1 + count(&[
                    "or",
                    "replace",
                    "ignore",
                    "low_priority",
                    "delayed",
                    "high_priority",
                    "abort",
                    "fail",
                    "rollback",
                ]);
                if self.word(nodes.get(index + words)) == "into" {
                    words += 1;
                }
                (Clause::Plain, words)
            }
            // In `merge`, where no table follows.
            "update" if index == 0 && next == "set" => (Clause::List, 2),
            "update" if index == 0 || matches!(nodes.get(index - 1), Some(Node::Paren { .. })) => {
                (Clause::Plain, 1)
            }
            "delete" if head == "update" && next == "where" => (Clause::Condition, 2),
            "delete" if index == 0 || matches!(nodes.get(index - 1), Some(Node::Paren { .. })) => {
                (Clause::Plain, 1 + count(&["from"]))
            }
            _ => return None,
        })
    }

    /// `inner` for a query that another one reads from: in parentheses or behind `as`.
    fn query(&self, nodes: &[Node], inner: bool) -> Doc<'a> {
        let parts = self.parts(nodes);
        let writes = matches!(self.word(nodes.first()), "insert" | "replace");
        // With `union` and the like, each query is a block of its own, which can take one line.
        let set_operator = parts.iter().rposition(|p| p.clause == Clause::SetOperator);
        // What orders or cuts the whole, behind the last one.
        let tail = set_operator.and_then(|last| {
            (last + 1..parts.len()).find(|&at| {
                matches!(
                    self.word(nodes.get(parts[at].start)),
                    "order" | "limit" | "offset" | "fetch" | "for"
                )
            })
        });
        let mut docs: Vec<Doc<'a>> = Vec::new();
        let mut block: Vec<Doc<'a>> = Vec::new();
        let mut joins = 0;
        // What somebody has broken stays broken.
        let mut force = parts
            .iter()
            .skip(1)
            .any(|part| self.new_line(nodes.get(part.start)));
        // More than `select`, `from` and `where` opens with the parentheses around it.
        let complex = inner
            && parts.iter().any(|part| {
                let first = self.word(nodes.get(part.start));
                !matches!(first, "" | "select" | "from" | "where")
            });
        for (number, part) in parts.iter().enumerate() {
            let end = parts.get(number + 1).map_or(nodes.len(), |next| next.start);
            let part_nodes = &nodes[part.start..end];
            let words = part.words.min(part_nodes.len());
            let (head, rest) = part_nodes.split_at(words);
            let set = part.clause == Clause::SetOperator;
            if set || tail == Some(number) {
                close_block(&mut docs, &mut block, std::mem::take(&mut joins) >= 2);
            }
            force |= set;
            joins += usize::from(part.clause == Clause::Join);
            // `insert into t` has a line of its own above the sides of a `union`.
            let alone = set_operator.is_none()
                || set
                || writes && number == 0
                || tail.is_some_and(|tail| number >= tail);
            let gap = rest.first().map_or(Doc::Nil, |node| self.gap(node.first()));
            let doc = match part.clause {
                _ if rest.is_empty() => self.sequence(head),
                _ if head.is_empty() => self.sequence(rest),
                Clause::List => {
                    let named = inner && self.word(head.first()) == "select";
                    self.headed(head, rest, named)
                }
                Clause::Condition => self.condition(head, rest),
                Clause::With => {
                    let items = self.items(rest);
                    let several = items.len() > 1;
                    force |= several;
                    let mut ctes = vec![self.sequence(head), gap];
                    for (index, (item, comma)) in items.into_iter().enumerate() {
                        if index > 0 {
                            ctes.push(Doc::Hard);
                        }
                        let item = self.item(item, comma);
                        ctes.push(match several {
                            true => opened(item),
                            false => item,
                        });
                    }
                    group(ctes)
                }
                Clause::Join => self.join(head, rest),
                // A query in parentheses behind it goes on a line of its own.
                Clause::SetOperator => {
                    Doc::Concat(vec![self.sequence(head), Doc::Line, self.sequence(rest)])
                }
                Clause::Values => {
                    let rows = self.items(rest);
                    // No break is written in front of the first row. So it only counts where
                    // another clause shows it, or the next run would find nothing broken.
                    force |=
                        parts.len() > 1 && rows.iter().any(|(row, _)| self.new_line(row.first()));
                    if rows.len() > 1 {
                        force |= writes;
                        let mut body = Vec::new();
                        let mut before = None;
                        for (item, comma) in rows {
                            body.push(self.between(before));
                            body.push(self.item(item, comma));
                            before = comma;
                        }
                        let rows = vec![self.sequence(head), indent(Doc::Concat(body))];
                        match writes {
                            true => Doc::Group(Box::new(Doc::Concat(rows)), true),
                            false => group(rows),
                        }
                    } else {
                        Doc::Concat(vec![self.sequence(head), gap, self.item(rest, None)])
                    }
                }
                Clause::Plain => group(vec![self.sequence(head), gap, self.sequence(rest)]),
            };
            let out = if alone { &mut docs } else { &mut block };
            if !out.is_empty() {
                out.push(Doc::Line);
            }
            out.push(doc);
        }
        // Without `union`, two joins open the whole query.
        force |= set_operator.is_none() && joins >= 2;
        close_block(&mut docs, &mut block, joins >= 2);
        match force {
            false if complex => Doc::Concat(docs),
            _ => group_if(force, docs),
        }
    }

    /// A joined table, with its condition on the same line or below.
    fn join(&self, words: &[Node], rest: &[Node]) -> Doc<'a> {
        let condition =
            (1..rest.len()).find(|&index| matches!(self.word(rest.get(index)), "on" | "using"));
        let head = self.sequence(words);
        let gap = self.gap(rest[0].first());
        let Some(at) = condition else {
            return group(vec![head, gap, self.sequence(rest)]);
        };
        let mut tail = vec![Doc::Line, self.node(&rest[at])];
        if let Some(next) = rest.get(at + 1) {
            tail.push(self.gap(next.first()));
            tail.push(self.expression(&rest[at + 1..], false));
        }
        group_if(
            self.new_line(rest.get(at)),
            vec![
                head,
                gap,
                self.sequence(&rest[..at]),
                indent(Doc::Concat(tail)),
            ],
        )
    }
}

// Printing

enum Doc<'a> {
    Nil,
    Text(Cow<'a, str>),
    /// A blank, unless the line ends here.
    Space,
    /// A blank, or the end of the line when the group is broken.
    Line,
    /// Nothing, or the end of the line.
    Soft,
    Hard,
    /// An empty line.
    Blank,
    /// The end of the line, unless nothing stands on it.
    Fresh,
    /// Nothing more may stand on this line, because of a comment.
    LineEnd,
    Concat(Vec<Doc<'a>>),
    Indent(Box<Doc<'a>>),
    /// On one line if it fits, and it isn't marked as broken.
    Group(Box<Doc<'a>>, bool),
    /// Items with blanks between them, as many on each line as fit.
    Fill(Vec<Doc<'a>>),
    /// Comments in the lines above. They break what is around the group that they begin, but
    /// not that group itself.
    Above(Box<Doc<'a>>),
}

/// Whether there is something in `doc` that ends a line whatever happens, so that the group
/// around it has to be broken. `first` when nothing of that group stands before it. Groups know
/// it of their contents.
fn forced(doc: &Doc, first: bool) -> bool {
    match doc {
        Doc::Hard | Doc::Blank | Doc::Fresh | Doc::LineEnd => true,
        Doc::Text(text) => text.contains('\n'),
        Doc::Concat(docs) | Doc::Fill(docs) => forced_any(docs, first),
        Doc::Indent(doc) => forced(doc, first),
        Doc::Group(doc, broken) => *broken || !first && begins_above(doc),
        Doc::Above(_) => !first,
        Doc::Nil | Doc::Space | Doc::Line | Doc::Soft => false,
    }
}

fn forced_any(docs: &[Doc], mut first: bool) -> bool {
    docs.iter().any(|doc| {
        let forced = forced(doc, first);
        first &= is_nothing(doc) || matches!(doc, Doc::Above(_)) || begins_above(doc);
        forced
    })
}

fn is_nothing(doc: &Doc) -> bool {
    match doc {
        Doc::Nil => true,
        Doc::Concat(docs) => docs.iter().all(is_nothing),
        Doc::Indent(doc) => is_nothing(doc),
        _ => false,
    }
}

fn begins_above(doc: &Doc) -> bool {
    match doc {
        Doc::Above(_) => true,
        Doc::Concat(docs) => docs
            .iter()
            .find(|doc| !is_nothing(doc))
            .is_some_and(begins_above),
        Doc::Indent(doc) | Doc::Group(doc, _) => begins_above(doc),
        _ => false,
    }
}

/// A group that is broken when `broken`, and else when it doesn't fit.
fn group_if(broken: bool, docs: Vec<Doc>) -> Doc {
    let broken = broken || forced_any(&docs, true);
    Doc::Group(Box::new(Doc::Concat(docs)), broken)
}

fn group(docs: Vec<Doc>) -> Doc {
    let broken = forced_any(&docs, true);
    Doc::Group(Box::new(Doc::Concat(docs)), broken)
}

/// Puts one side of a `union` into a group of its own.
fn close_block<'a>(docs: &mut Vec<Doc<'a>>, block: &mut Vec<Doc<'a>>, open: bool) {
    if block.is_empty() {
        return;
    }
    if !docs.is_empty() {
        docs.push(Doc::Line);
    }
    let block = std::mem::take(block);
    docs.push(match open {
        true => Doc::Group(Box::new(Doc::Concat(block)), true),
        false => group(block),
    });
}

/// Breaks the outer parentheses in `doc`, but not what stands in them.
fn opened(doc: Doc) -> Doc {
    match doc {
        Doc::Concat(docs) => Doc::Concat(docs.into_iter().map(opened).collect()),
        Doc::Group(doc, _) if matches!(*doc, Doc::Concat(ref docs) if is_around(docs)) => {
            Doc::Group(doc, true)
        }
        Doc::Group(doc, broken) => {
            let doc = opened(*doc);
            let broken = broken || forced(&doc, true);
            Doc::Group(Box::new(doc), broken)
        }
        other => other,
    }
}

/// The parts of parentheses with their contents on lines of their own.
fn is_around(docs: &[Doc]) -> bool {
    matches!(docs, [_, Doc::Indent(_), Doc::Soft, _])
}

fn indent(doc: Doc) -> Doc {
    Doc::Indent(Box::new(doc))
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Flat,
    Broken,
}

#[derive(Clone, Copy)]
enum Job<'d, 'a> {
    One(&'d Doc<'a>),
    Many(&'d [Doc<'a>]),
    /// The items that still have to be filled in.
    Fill(&'d [Doc<'a>]),
}

struct Printer<'s> {
    out: String,
    style: &'s Style,
    newline: &'s str,
    base: &'s str,
    column: usize,
    /// Nothing stands on the line yet.
    empty: bool,
    space: bool,
    /// A comment ends the line.
    end_line: bool,
}

impl Printer<'_> {
    fn line(&mut self, level: usize) {
        while self.out.ends_with([' ', '\t']) {
            self.out.pop();
        }
        if !self.empty {
            self.out.push_str(self.newline);
        }
        self.out.push_str(self.base);
        for _ in 0..level {
            if self.style.spaces {
                self.out
                    .extend(std::iter::repeat_n(' ', self.style.tab_size));
            } else {
                self.out.push('\t');
            }
        }
        self.column = columns(self.base, self.style.tab_size) + level * self.style.tab_size;
        self.empty = true;
        self.space = false;
        self.end_line = false;
    }

    fn blank(&mut self, level: usize) {
        if self.out.is_empty() {
            return;
        }
        self.line(level);
        while self.out.ends_with([' ', '\t']) {
            self.out.pop();
        }
        let twice = self.newline.repeat(2);
        if !self.out.ends_with(&twice) {
            self.out.push_str(self.newline);
        }
        self.empty = true;
        self.line(level);
    }

    fn text(&mut self, text: &str, level: usize) {
        if self.end_line {
            // What goes on after a comment stands a step further in.
            let further = !matches!(text, "," | ")" | "]" | ";");
            self.line(level + usize::from(further));
        } else if self.space && !self.empty {
            self.out.push(' ');
            self.column += 1;
        }
        self.space = false;
        self.empty = false;
        self.out.push_str(text);
        match text.rfind('\n') {
            Some(at) => self.column = text[at + 1..].chars().count(),
            None => self.column += text.chars().count(),
        }
    }

    /// Whether `job` and what follows it up to the next place where the line may break still
    /// fit.
    fn fits<'d, 'a>(
        &self,
        job: &'d Doc<'a>,
        rest: &[(usize, Mode, Job<'d, 'a>)],
        mut left: isize,
        stack: &mut Vec<(Mode, Job<'d, 'a>)>,
        // All of `job` on the line, also the groups that are marked as broken.
        whole: bool,
    ) -> bool {
        // Kept from one look to the next, so that it isn't made anew each time.
        stack.clear();
        stack.push((Mode::Flat, Job::One(job)));
        let mut outside = rest.len();
        loop {
            if left < 0 {
                return false;
            }
            let Some((mode, job)) = stack.pop() else {
                if outside == 0 {
                    return true;
                }
                outside -= 1;
                let (_, mode, job) = rest[outside];
                stack.push((mode, job));
                continue;
            };
            let doc = match job {
                Job::One(doc) => doc,
                Job::Many(docs) => {
                    let Some((first, others)) = docs.split_first() else {
                        continue;
                    };
                    stack.push((mode, Job::Many(others)));
                    first
                }
                Job::Fill(docs) => {
                    let Some((first, others)) = docs.split_first() else {
                        continue;
                    };
                    // A filled line may end before any of its items.
                    if mode == Mode::Broken {
                        return true;
                    }
                    left -= 1;
                    stack.push((mode, Job::Fill(others)));
                    first
                }
            };
            match doc {
                Doc::Nil => {}
                // Comments above don't count: they have lines of their own.
                Doc::Above(_) if mode == Mode::Flat => {}
                Doc::Above(doc) => stack.push((mode, Job::One(doc))),
                Doc::Text(text) => match text.find('\n') {
                    Some(at) => return mode == Mode::Broken && text[..at].len() as isize <= left,
                    None => left -= text.chars().count() as isize,
                },
                Doc::Space => left -= 1,
                Doc::Line if mode == Mode::Flat => left -= 1,
                Doc::Soft if mode == Mode::Flat => {}
                Doc::Line | Doc::Soft | Doc::Hard | Doc::Blank | Doc::Fresh | Doc::LineEnd => {
                    return mode == Mode::Broken || matches!(doc, Doc::LineEnd);
                }
                Doc::Concat(docs) => stack.push((mode, Job::Many(docs))),
                Doc::Fill(docs) => {
                    if let Some((first, others)) = docs.split_first() {
                        stack.push((mode, Job::Fill(others)));
                        stack.push((mode, Job::One(first)));
                    }
                }
                Doc::Indent(doc) => stack.push((mode, Job::One(doc))),
                Doc::Group(doc, broken) => {
                    let mode = if *broken && !(whole && mode == Mode::Flat) {
                        Mode::Broken
                    } else {
                        mode
                    };
                    stack.push((mode, Job::One(doc)));
                }
            }
        }
    }
}

fn print(doc: &Doc, style: &Style, place: &Place) -> String {
    let column = place.column;
    let mut printer = Printer {
        out: String::new(),
        style,
        newline: place.newline,
        base: place.base,
        column,
        empty: column == columns(place.base, style.tab_size),
        space: false,
        end_line: false,
    };
    let mut stack = vec![(0, Mode::Broken, Job::One(doc))];
    let width = style.width as isize;
    let mut ahead = Vec::new();
    while let Some((level, mode, job)) = stack.pop() {
        let doc = match job {
            Job::One(doc) => doc,
            Job::Many(docs) => {
                let Some((first, others)) = docs.split_first() else {
                    continue;
                };
                stack.push((level, mode, Job::Many(others)));
                first
            }
            Job::Fill(docs) => {
                let Some((first, others)) = docs.split_first() else {
                    continue;
                };
                stack.push((level, mode, Job::Fill(others)));
                // The blank before it, or a new line.
                let left = width - printer.column as isize - 1;
                if printer.end_line
                    || (!printer.empty && !printer.fits(first, &[], left, &mut ahead, true))
                {
                    printer.line(level);
                } else {
                    printer.space = true;
                }
                stack.push((level, mode, Job::One(first)));
                continue;
            }
        };
        match doc {
            Doc::Nil => {}
            Doc::Text(text) => printer.text(text, level),
            Doc::Space => printer.space = true,
            Doc::Line if mode == Mode::Flat && !printer.end_line => printer.space = true,
            Doc::Soft if mode == Mode::Flat && !printer.end_line => {}
            Doc::Line | Doc::Soft | Doc::Hard => printer.line(level),
            Doc::Blank => printer.blank(level),
            Doc::Fresh => {
                if !printer.empty {
                    printer.line(level);
                }
            }
            Doc::LineEnd => printer.end_line = true,
            Doc::Concat(docs) => stack.push((level, mode, Job::Many(docs))),
            Doc::Fill(docs) => {
                // The first one stands where the parenthesis has left off.
                if let Some((first, others)) = docs.split_first() {
                    stack.push((level, mode, Job::Fill(others)));
                    stack.push((level, mode, Job::One(first)));
                }
            }
            Doc::Indent(doc) => stack.push((level + 1, mode, Job::One(doc))),
            Doc::Above(doc) => stack.push((level, mode, Job::One(doc))),
            Doc::Group(doc, broken) => {
                // Behind comments the group starts a line of its own.
                let column = match begins_above(doc) {
                    true => level * style.tab_size,
                    false => printer.column,
                };
                let left = width - column as isize - isize::from(printer.space);
                let mode = if !broken && printer.fits(doc, &stack, left, &mut ahead, false) {
                    Mode::Flat
                } else {
                    Mode::Broken
                };
                stack.push((level, mode, Job::One(doc)));
            }
        }
    }
    // A comment can't be the last, so nothing is pending.
    printer.out
}
