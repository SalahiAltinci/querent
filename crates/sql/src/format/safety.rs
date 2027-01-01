//! The safety net: whether a new text means what the old one did.
//!
//! It looks at the whole text and not at statements that somebody has cut, because another
//! setting of a server cuts elsewhere. Old and new text are cut into tokens by every setting
//! that can apply, and these have to be the same, strings and comments byte for byte.
//!
//! The usual setting of each database reads the whole text. Where a quote stays open or a `\`
//! stands outside of quotes, it can't read on, and the comparison begins again with the next
//! statement.
//!
//! A server with another setting, such as one with backslash escapes, gets the statements one
//! by one. So each is compared by itself, all of it, as far as that setting takes it: a quote
//! without end is a token to the end of the text, and where it stops behind the statement, it
//! begins the next one. What such a server refuses anyway doesn't count, before and after: a
//! statement with a quote left open, a stray `\` or a mistake that our parser is sure of. Nor
//! does the comparison go on behind such a statement.

use std::{collections::HashSet, ops::Range};

use super::{Edit, apply, phrase_word, takes_a_space};
use crate::{
    Dialect,
    marks::has_mistake,
    split::{Piece, split},
    token::{Kind, Lexer, Token},
};

pub(super) const DIALECTS: [Dialect; 4] = [
    Dialect::Postgres,
    Dialect::Oracle,
    Dialect::Mysql,
    Dialect::Sqlite,
];

/// A way of reading: the dialect, whether `\` escapes, whether `"` surrounds a name, and whether
/// `$$` is a quote.
type Reading = (Dialect, bool, bool, bool);

/// The settings and kinds of a server that change how text is cut into tokens. The first is the
/// usual one.
fn settings(dialect: Dialect) -> &'static [Reading] {
    match dialect {
        Dialect::Mysql => &[
            (Dialect::Mysql, true, false, true),
            (Dialect::Mysql, false, false, true),
            (Dialect::Mysql, true, true, true),
            (Dialect::Mysql, false, true, true),
            // MariaDB, where `$$` is a name.
            (Dialect::Mysql, true, false, false),
            (Dialect::Mysql, false, false, false),
            (Dialect::Mysql, true, true, false),
            (Dialect::Mysql, false, true, false),
        ],
        Dialect::Postgres => &[
            (Dialect::Postgres, false, true, true),
            (Dialect::Postgres, true, true, true),
        ],
        Dialect::Oracle => &[(Dialect::Oracle, false, true, true)],
        Dialect::Sqlite => &[(Dialect::Sqlite, false, true, true)],
    }
}

/// The ways in which a text can be read: all settings of its database, or of all when it isn't
/// known. Those that can't make a difference are left out.
fn readings(dialect: Dialect, known: bool, old: &str, new: &str) -> Vec<Reading> {
    let dialects: &[Dialect] = if known { &[dialect] } else { &DIALECTS };
    let backslash = old.contains('\\') || new.contains('\\');
    let quote = old.contains('"') || new.contains('"');
    let dollars = old.contains("$$") || new.contains("$$");
    let mut all = Vec::new();
    for &dialect in dialects {
        let settings = settings(dialect);
        let usual = settings[0];
        all.extend(settings.iter().filter(|reading| {
            (reading.1 == usual.1 || backslash)
                && (reading.2 == usual.2 || quote)
                && (reading.3 == usual.3 || dollars)
        }));
    }
    all
}

fn lexer(text: &str, start: usize, reading: Reading) -> Lexer<'_> {
    let mut lexer = Lexer::new(text, start, reading.0);
    lexer.backslash = reading.1;
    lexer.quoted_names = reading.2;
    lexer.dollar_quotes = reading.3;
    lexer
}

/// The strings, quoted names and comments of a text by the usual setting of each database, or
/// nothing where that one can't read all of it. For tests that check the formatter from outside.
pub fn verbatim(text: &str) -> [Option<Vec<String>>; 4] {
    DIALECTS.map(|dialect| {
        let usual = backslashes(text, dialect);
        let (tokens, broke) = run(text, 0, settings(dialect)[0], &usual);
        let kept = tokens.into_iter().filter(|token| {
            token.is_comment()
                || matches!(token.kind, Kind::String | Kind::Quoted | Kind::Executable)
        });
        broke.is_none().then(|| {
            kept.map(|token| text[token.start..token.end].trim_end().to_owned())
                .collect()
        })
    })
}

/// Where a `\` stands outside of quotes by the usual setting: a command of psql, say.
fn backslashes(text: &str, dialect: Dialect) -> HashSet<usize> {
    if !text.contains('\\') {
        return HashSet::new();
    }
    let mut lexer = lexer(text, 0, settings(dialect)[0]);
    std::iter::from_fn(|| lexer.next())
        .filter(|token| token.is(b'\\'))
        .map(|token| token.start)
        .collect()
}

/// The tokens from a place on, up to where the reading breaks down, and the token there.
fn run(
    text: &str,
    start: usize,
    reading: Reading,
    usual: &HashSet<usize>,
) -> (Vec<Token>, Option<Token>) {
    let mut lexer = lexer(text, start, reading);
    let mut tokens = Vec::new();
    while let Some(token) = lexer.next() {
        if !token.closed || token.is(b'\\') && !usual.contains(&token.start) {
            return (tokens, Some(token));
        }
        tokens.push(token);
    }
    (tokens, None)
}

/// Above this many bytes, the ways of reading are looked at side by side.
const LARGE: usize = 1 << 18;

/// Each of them holds all tokens of both texts, so this also bounds the memory.
const SIDE_BY_SIDE: usize = 4;

/// What the first of the jobs finds that finds something, in their order.
fn first<T: Sync, R: Send>(jobs: &[T], large: bool, find: impl Fn(&T) -> Vec<R> + Sync) -> Vec<R> {
    let found = |places: &Vec<R>| !places.is_empty();
    if !large {
        return jobs.iter().map(&find).find(found).unwrap_or_default();
    }
    let find = &find;
    let side_by_side = |jobs: &[T]| {
        std::thread::scope(|scope| {
            let running: Vec<_> = jobs
                .iter()
                .map(|job| scope.spawn(move || find(job)))
                .collect();
            let joined = running.into_iter().map(|job| job.join());
            joined
                .map(|places| places.unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
                .find(found)
        })
    };
    jobs.chunks(SIDE_BY_SIDE)
        .find_map(side_by_side)
        .unwrap_or_default()
}

/// A statement in the old text and in the new one.
pub(super) type Pair = (Range<usize>, Range<usize>);

/// Where, in the old text, the new one means something else by one of the readings: every place
/// that can be told apart, or nothing. And whether it takes a setting that isn't the usual one.
pub(super) fn difference(
    old: &str,
    new: &str,
    statements: &[Pair],
    edits: &[Edit],
    dialect: Dialect,
    known: bool,
    case: bool,
) -> (Vec<usize>, bool) {
    let readings = readings(dialect, known, old, new);
    let unusual = |reading: Reading| reading != settings(reading.0)[0];
    let found = first(&readings, old.len() > LARGE, |&reading| {
        let before = backslashes(old, reading.0);
        let after = backslashes(new, reading.0);
        // A server with a setting of its own gets the statements one by one, from the editor or
        // from a client that cuts them by that setting. How it would read a whole file that was
        // written without it says little.
        let places = match unusual(reading) {
            true => by_statement(
                old,
                new,
                statements,
                edits,
                reading,
                (&before, &after),
                case,
            ),
            false => whole(
                old,
                new,
                statements,
                edits,
                reading,
                (&before, &after),
                case,
            ),
        };
        match places.is_empty() {
            true => Vec::new(),
            false => vec![(places, unusual(reading))],
        }
    });
    found.into_iter().next().unwrap_or_default()
}

/// Where the next statement begins, when this token ends one: behind a `;`, and behind a command
/// of a client, such as `\G` of `mysql` and `\g` of psql.
fn ends_statement(text: &str, token: &Token, dialect: Dialect) -> Option<usize> {
    if token.is(b';') {
        return Some(token.end);
    }
    if !token.is(b'\\') {
        return None;
    }
    let command = |byte: &&u8| byte.is_ascii_alphabetic() || matches!(byte, b'!' | b'.');
    let rest = text.as_bytes()[token.end..].iter();
    let length = match dialect {
        // One letter, and the next statement can begin right behind it.
        Dialect::Mysql => rest.take(1).filter(command).count(),
        Dialect::Postgres => rest.take_while(command).count(),
        _ => 0,
    };
    (length > 0).then_some(token.end + length)
}

/// All tokens of the statement that begins at `start`, as this way of reading takes it: to `end`
/// when all of them end up to there, else on to where it ends a statement at or behind `end`. A
/// quote or comment without end is a token that reaches to the end of the text. Also says how far
/// it has read, and where the next statement begins when it has gone past `end`.
fn own_tokens(
    text: &str,
    start: usize,
    end: usize,
    reading: Reading,
) -> (Vec<Token>, usize, Option<usize>) {
    // Read as it stands in the whole text: cut off at `end`, a comment that hides the `;` and
    // what follows would look as if it ended there.
    let mut within = lexer(text, start, reading);
    let mut tokens = Vec::new();
    loop {
        within.skip_space();
        if within.pos >= end {
            return (tokens, 0, None);
        }
        match within.next() {
            Some(token) if token.closed && token.end <= end => tokens.push(token),
            _ => break,
        }
    }
    let mut lexer = lexer(text, start, reading);
    let mut next = None;
    let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
        .take_while(|token| {
            if token.start >= end {
                next = ends_statement(text, token, reading.0);
            }
            next.is_none()
        })
        .collect();
    let read = next.or(tokens.last().map(|token| token.end));
    (tokens, read.map_or(0, |read| read - start), next)
}

/// Each statement by itself, all of it. A difference counts unless the server refuses what it is
/// in, before and after: `'it\'s'` of MySQL is a mistake without backslash escapes, and would
/// else keep all that follows up to the next quote as it is. For the same reason it goes on
/// behind a statement only when the server runs that one.
fn by_statement(
    old: &str,
    new: &str,
    statements: &[Pair],
    edits: &[Edit],
    reading: Reading,
    usual: (&HashSet<usize>, &HashSet<usize>),
    case: bool,
) -> Vec<usize> {
    let mut places = Vec::new();
    // A quote out of step makes a statement as long as the text, and many of them would take
    // for ever. When this much has been read that way, the rest stays.
    let mut budget = 8 * old.len() + (1 << 22);
    // Where the server has begun a statement of its own.
    let mut begun = HashSet::new();
    for (one, two) in statements {
        if budget == 0 {
            if old[one.clone()] != new[two.clone()] {
                places.push(one.start);
            }
            continue;
        }
        let mut from = (one.start, two.start);
        let mut to = (one.end, two.end);
        loop {
            let (before, read, next_old) = own_tokens(old, from.0, to.0, reading);
            let (after, _, next_new) = own_tokens(new, from.1, to.1, reading);
            budget = budget.saturating_sub(match from.0 == one.start {
                true => read,
                false => read.max(to.0 - from.0),
            });
            let mut olds = (0..0, false);
            let mut news = (0..0, false);
            for at in compare(old, &before, new, &after, reading.0, case) {
                if before.len() == after.len()
                    && !runs(old, &before, at, reading.0, usual.0, &mut olds)
                    && !runs(new, &after, at, reading.0, usual.1, &mut news)
                {
                    continue;
                }
                match before.get(at) {
                    Some(token) => seen_by_token(token, edits, &mut places),
                    None => places.push(from.0),
                }
            }
            // A server that has read past the statement begins its next one where it stopped,
            // which can be in the middle of one as the usual setting has it.
            let (Some(next_old), Some(next_new)) = (next_old, next_new) else {
                break;
            };
            let refused = |text, tokens: &[Token], usual| {
                let last = tokens.len().checked_sub(1);
                last.is_some_and(|at| !runs(text, tokens, at, reading.0, usual, &mut (0..0, false)))
            };
            if refused(old, &before, usual.0) && refused(new, &after, usual.1) {
                break;
            }
            let later = statements.partition_point(|statement| statement.0.end <= next_old);
            let Some((old_one, new_one)) = statements.get(later) else {
                break;
            };
            // Behind the `;` of a statement, both are in step again.
            let in_step = later.checked_sub(1).is_some_and(|last| {
                let end = statements[last].0.end;
                end < next_old && old[end..next_old].trim() == ";"
            });
            if in_step || budget == 0 || !begun.insert(next_old) {
                break;
            }
            from = (next_old, next_new);
            to = (old_one.end, new_one.end.max(next_new));
        }
    }
    places
}

/// Whether the token at `at` is in a statement that a server could run, one that ends where
/// this reading ends statements. `last` keeps the answer for the other tokens of it.
fn runs(
    text: &str,
    tokens: &[Token],
    at: usize,
    dialect: Dialect,
    usual: &HashSet<usize>,
    last: &mut (Range<usize>, bool),
) -> bool {
    if !last.0.contains(&at) {
        let ends = |token: &Token| ends_statement(text, token, dialect).is_some();
        let start = tokens[..at].iter().rposition(ends).map_or(0, |at| at + 1);
        let end = tokens[at..]
            .iter()
            .position(ends)
            .map_or(tokens.len(), |length| at + length);
        let part = &tokens[start..end];
        let broken = part
            .iter()
            .any(|token| !token.closed || token.is(b'\\') && !usual.contains(&token.start));
        let code = part.iter().filter(|token| !token.is_comment()).copied();
        *last = (
            start..end + 1,
            !broken && !has_mistake(text, code.collect(), dialect),
        );
    }
    last.1
}

/// Where the edits are that change the token: all of those inside of it, as in a string that
/// stands over many lines, so that they are taken back at once. Else the token itself.
fn seen_by_token(token: &Token, edits: &[Edit], places: &mut Vec<usize>) {
    let first = edits.partition_point(|edit| edit.range.end <= token.start);
    let inside = edits[first..]
        .iter()
        .take_while(|edit| edit.range.start < token.end)
        .map(|edit| edit.range.end);
    let before = places.len();
    places.extend(inside);
    if places.len() == before {
        places.push(token.start);
    }
}

/// The whole text, from the start of the next statement again where it breaks down.
fn whole(
    old: &str,
    new: &str,
    statements: &[Pair],
    edits: &[Edit],
    reading: Reading,
    usual: (&HashSet<usize>, &HashSet<usize>),
    case: bool,
) -> Vec<usize> {
    let mut from = (0, 0);
    // The statements that begin no further on than `from`.
    let mut done = statements.partition_point(|statement| statement.0.start == 0);
    loop {
        let (before, broke) = run(old, from.0, reading, usual.0);
        let (after, broke_after) = run(new, from.1, reading, usual.1);
        let found = compare(old, &before, new, &after, reading.0, case);
        if !found.is_empty() {
            let end = broke.map_or(old.len(), |token| token.start);
            let mut places = Vec::new();
            for at in found {
                match before.get(at) {
                    Some(token) => seen_by_token(token, edits, &mut places),
                    None => places.push(end),
                }
            }
            return places;
        }
        match (broke, broke_after) {
            (None, None) => return Vec::new(),
            (Some(one), Some(two)) if one.kind == two.kind => {
                // A quote that has stayed open can have swallowed the beginnings of the next
                // statements. One that has begun with a token has been compared as it is read
                // from there.
                let compared = |start: usize| {
                    start <= one.start
                        && before
                            .binary_search_by_key(&start, |token| token.start)
                            .is_ok()
                };
                while statements.get(done).is_some_and(|statement| {
                    statement.0.start <= from.0 || compared(statement.0.start)
                }) {
                    done += 1;
                }
                let Some(statement) = statements.get(done) else {
                    return Vec::new();
                };
                from = (statement.0.start, statement.1.start);
            }
            (one, _) => return vec![one.map_or(old.len(), |token| token.start)],
        }
    }
}

/// The tokens that differ. Where there are more or fewer of them, only the first one counts,
/// and the one behind the last stands for a missing or additional one.
fn compare(
    old: &str,
    before: &[Token],
    new: &str,
    after: &[Token],
    dialect: Dialect,
    case: bool,
) -> Vec<usize> {
    let differs = |at: usize| {
        let (one, two) = (&before[at], &after[at]);
        let (mut a, mut b) = (&old[one.start..one.end], &new[two.start..two.end]);
        // Blanks at the end of a line comment, and the `\r` of Windows, mean nothing.
        if one.kind == Kind::LineComment {
            (a, b) = (a.trim_end(), b.trim_end());
        }
        // In MySQL the case of a name can count, so only words that can't be one may change.
        let word = case
            && one.kind == Kind::Word
            && (dialect != Dialect::Mysql
                || dialect.is_reserved(&a.to_ascii_lowercase())
                || is_phrase(old, before, at));
        let equal = one.kind == two.kind && (a == b || word && a.eq_ignore_ascii_case(b));
        if !equal {
            return true;
        }
        let Some(last) = at.checked_sub(1) else {
            return false;
        };
        let glued = before[last].end == one.start;
        glued != (after[last].end == two.start) && gap_matters(old, before, at, dialect)
    };
    let shorter = before.len().min(after.len());
    let mut all = (0..shorter).filter(|&at| differs(at));
    if before.len() == after.len() {
        all.collect()
    } else {
        vec![all.next().unwrap_or(shorter)]
    }
}

/// Whether the word at `at` belongs to words that are keywords together.
fn is_phrase(text: &str, tokens: &[Token], at: usize) -> bool {
    phrase_word(&|offset| {
        // The token `offset` places on, without comments, and within the statement.
        let mut found = at;
        for _ in 0..offset.unsigned_abs() {
            loop {
                found = match offset > 0 {
                    true => found + 1,
                    false => found.checked_sub(1)?,
                };
                if !tokens.get(found)?.is_comment() {
                    break;
                }
            }
            if tokens[found].is(b';') {
                return None;
            }
        }
        let token = tokens.get(found)?;
        Some(match token.kind {
            Kind::Word => text[token.start..token.end].to_ascii_lowercase(),
            Kind::Number | Kind::Param => "0".to_owned(),
            _ => String::new(),
        })
    })
}

/// Whether it makes a difference if there are blanks between the token at `at` and the one before,
/// which the tokens alone don't show.
fn gap_matters(text: &str, tokens: &[Token], at: usize, dialect: Dialect) -> bool {
    let (one, two) = (&tokens[at - 1], &tokens[at]);
    match (one.kind, two.kind) {
        // Two operators in one, such as `<=`, which the lexer gives as two.
        (Kind::Symbol(a), Kind::Symbol(b)) if is_operator(a) && is_operator(b) => {
            !(one.end == two.start && splits(text, tokens, at, dialect))
        }
        (_, Kind::Symbol(b'(')) if dialect == Dialect::Mysql => {
            // `count (*)` can call another function than `count(*)`.
            let word = text[one.start..one.end].to_ascii_lowercase();
            let named = at >= 2 && {
                let part = |token: &Token| text[token.start..token.end].to_ascii_lowercase();
                match part(&tokens[at - 2]).as_str() {
                    "into" | "table" | "exists" | "references" | "view" | ")" | "as" | "." => true,
                    "on" => part(&tokens[0]) == "create",
                    "by" => matches!(word.as_str(), "range" | "list" | "hash"),
                    _ => false,
                }
            };
            matches!(one.kind, Kind::Word | Kind::Quoted) && !named && !takes_a_space(&word)
        }
        _ => false,
    }
}

pub(super) fn is_operator(symbol: u8) -> bool {
    b"!#%&*+-/<=>?@^|~:".contains(&symbol)
}

/// No operator is longer, and looking no further keeps long runs of them cheap.
pub(super) const LONGEST_OPERATOR: usize = 8;

/// Whether `=-1` can be written as `= -1`. An operator of PostgreSQL ends in `+` or `-` only when
/// it has one of a few other characters, and no other database has one that ends in a sign, so
/// there `!=-1` is `!=` and `-1`.
fn splits(text: &str, tokens: &[Token], at: usize, dialect: Dialect) -> bool {
    let symbol = |at: usize| text.as_bytes()[tokens[at].start];
    let sign = |at: usize| matches!(symbol(at), b'+' | b'-');
    if !sign(at) {
        return false;
    }
    let mut start = at;
    while start > 0
        && at - start < LONGEST_OPERATOR
        && tokens[start - 1].end == tokens[start].start
        && matches!(tokens[start - 1].kind, Kind::Symbol(s) if is_operator(s))
    {
        start -= 1;
    }
    let mut end = at + 1;
    while end < tokens.len()
        && end - at < LONGEST_OPERATOR
        && tokens[end - 1].end == tokens[end].start
        && matches!(tokens[end].kind, Kind::Symbol(s) if is_operator(s))
    {
        end += 1;
    }
    // Only before the signs at the end.
    let one =
        dialect == Dialect::Postgres && (start..end).any(|at| b"~!@#^&|`?%".contains(&symbol(at)));
    (at..end).all(sign) && !one && start < at
}

// The whole text

/// The lines behind `copy ... from stdin`, also the one of psql, up to a line with `\.`. They are
/// data and not SQL, so nothing in them is read or changed.
#[derive(Debug, Default)]
pub(super) struct Data {
    /// Data without an end reaches to the end of the text.
    pub blocks: Vec<Range<usize>>,
    /// Where the `copy` of each block ends.
    commands: Vec<usize>,
}

impl Data {
    pub fn holds(&self, at: usize) -> bool {
        let next = self.blocks.partition_point(|block| block.end <= at);
        self.blocks.get(next).is_some_and(|block| block.start <= at)
    }

    /// Whether the data of a `copy` that stands before `at` begins below the line that ends at
    /// `line_end`. A new line from `at` on would then be a part of the data.
    pub fn follows(&self, at: usize, line_end: usize) -> bool {
        self.blocks
            .binary_search_by_key(&(line_end + 1), |block| block.start)
            .is_ok_and(|block| self.commands[block] <= at)
    }
}

/// Only PostgreSQL has these.
pub(super) fn copy_data(text: &str, statements: &[&Piece], dialect: Dialect) -> Data {
    let mut data = Data::default();
    if dialect != Dialect::Postgres {
        return data;
    }
    for piece in statements {
        if data.holds(piece.body.start) {
            continue;
        }
        let body = &text[piece.body.clone()];
        let command = body.strip_prefix('\\').unwrap_or(body);
        if !command
            .get(..4)
            .is_some_and(|word| word.eq_ignore_ascii_case("copy"))
        {
            continue;
        }
        let mut lexer = Lexer::new(body, 0, dialect);
        let words: Vec<String> = std::iter::from_fn(|| lexer.next())
            .filter(|token| !token.is_comment())
            .map(|token| body[token.start..token.end].to_ascii_lowercase())
            .collect();
        let reads = words
            .windows(2)
            .any(|pair| pair[0] == "from" && matches!(pair[1].as_str(), "stdin" | "pstdin"));
        if !reads {
            continue;
        }
        // Behind the line with the `;`, or with the command of psql.
        let mut at = piece.body.end;
        if !body.starts_with('\\') {
            let mut lexer = Lexer::new(text, at, dialect);
            at = std::iter::from_fn(|| lexer.next())
                .find(|token| !token.is_comment())
                .filter(|token| token.is(b';'))
                .map_or(at, |token| token.end);
        }
        let Some(start) = text[at..].find('\n').map(|end| at + end + 1) else {
            continue;
        };
        let mut end = start;
        let found = text[start..].split_inclusive('\n').any(|line| {
            end += line.len();
            line.trim_end_matches(['\n', '\r']) == "\\."
        });
        data.blocks
            .push(start..if found { end } else { text.len() });
        data.commands.push(piece.body.end);
        if !found {
            break;
        }
    }
    data
}

/// What stands for a block of data while texts are compared: its end.
const END_OF_DATA: &str = "\\.\n";

/// Where the statements begin and end.
fn cut(text: &str, dialect: Dialect) -> impl Iterator<Item = Range<usize>> {
    split(text, Some(dialect))
        .into_iter()
        .filter(|piece| !piece.is_empty())
        .map(|piece| piece.body)
}

/// Where, in the old text, the edits change what it means: by its tokens, or by where its
/// statements begin and end. `statements` are where the statements are, and `data` what isn't
/// SQL, which no edit may touch.
pub(super) fn differences(
    text: &str,
    edits: &[Edit],
    statements: &[Range<usize>],
    data: &Data,
    dialect: Dialect,
    known: bool,
    case: bool,
) -> (Vec<usize>, bool) {
    // The data is cut out of what gets compared below, so nothing else would see an edit in it.
    let touched = edits.iter().find(|edit| {
        let mut blocks = data.blocks.iter();
        blocks.any(|block| edit.range.start < block.end && edit.range.end > block.start)
    });
    if let Some(edit) = touched {
        return (vec![edit.range.start], false);
    }
    // The text without its data, so that an apostrophe there can't open a string.
    let mut old = String::with_capacity(text.len());
    // Where each cut ends in `old`, and how much is gone up to there.
    let mut cuts: Vec<(usize, usize)> = Vec::new();
    let (mut at, mut gone) = (0, 0);
    for block in &data.blocks {
        old.push_str(&text[at..block.start]);
        old.push_str(END_OF_DATA);
        at = block.end;
        gone += block.len().saturating_sub(END_OF_DATA.len());
        cuts.push((old.len(), gone));
    }
    old.push_str(&text[at..]);
    let moved = |place: usize| {
        let before = data.blocks.partition_point(|block| block.end <= place);
        match before.checked_sub(1) {
            Some(last) => (place + cuts[last].0) - data.blocks[last].end,
            None => place,
        }
    };
    let back = |place: usize| {
        let before = cuts.partition_point(|cut| cut.0 <= place);
        place + before.checked_sub(1).map_or(0, |last| cuts[last].1)
    };
    let edits: Vec<Edit> = edits
        .iter()
        .map(|edit| Edit {
            range: moved(edit.range.start)..moved(edit.range.end),
            text: edit.text.clone(),
        })
        .collect();
    let new = apply(&old, &edits);
    // How much longer the new text is up to the end of each edit.
    let mut longer = 0_isize;
    let shifts: Vec<(usize, isize)> = edits
        .iter()
        .map(|edit| {
            longer += edit.text.len() as isize - edit.range.len() as isize;
            (edit.range.end, longer)
        })
        .collect();
    // A place in the old text, in the new one.
    let follows = |place: usize| {
        let done = shifts.partition_point(|shift| shift.0 <= place);
        let shift = done.checked_sub(1).map_or(0, |last| shifts[last].1);
        place.saturating_add_signed(shift)
    };
    // Blanks in front of a statement belong to the gap, those behind its last token too.
    let pair = |one: Range<usize>| {
        let two = follows(one.start)..follows(one.end.saturating_sub(1)) + 1;
        (one, two)
    };
    let statements: Vec<Pair> = statements
        .iter()
        .filter(|statement| !data.holds(statement.start))
        .map(|statement| pair(moved(statement.start)..moved(statement.end)))
        .collect();
    let (places, unusual) = difference(&old, &new, &statements, &edits, dialect, known, case);
    if !places.is_empty() {
        return (places.into_iter().map(back).collect(), unusual);
    }
    let dialects: &[Dialect] = if known { &[dialect] } else { &DIALECTS };
    let moved = first(dialects, old.len() > LARGE, |&dialect| {
        // Each statement has to be where it was, as far as blanks have moved it.
        let mut two = cut(&new, dialect);
        for one in cut(&old, dialect) {
            let place = one.start;
            if two.next() != Some(pair(one).1) {
                return vec![back(place)];
            }
        }
        match two.next() {
            Some(_) => vec![back(old.len())],
            None => Vec::new(),
        }
    });
    (moved, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which readings see a difference.
    fn seen_by(old: &str, new: &str, dialect: Dialect) -> Vec<(bool, bool)> {
        settings(dialect)
            .iter()
            .filter(|reading| reading.3)
            .filter(|&&reading| {
                let usual = (backslashes(old, dialect), backslashes(new, dialect));
                let (before, one) = run(old, 0, reading, &usual.0);
                let (after, two) = run(new, 0, reading, &usual.1);
                !compare(old, &before, new, &after, dialect, false).is_empty()
                    || one.is_some() != two.is_some()
            })
            .map(|reading| (reading.1, reading.2))
            .collect()
    }

    fn differs(old: &str, new: &str, dialect: Dialect) -> bool {
        let all = [(0..old.len(), 0..new.len())];
        !difference(old, new, &all, &[], dialect, true, false)
            .0
            .is_empty()
    }

    #[test]
    fn every_setting_of_mysql_is_looked_at() {
        use Dialect::Mysql;
        // Only without backslash escapes is the `;` in a string.
        let old = r"select 'C:\' as a, ';  x' as b";
        let new = "select 'C:\\' as a, ';\nx' as b";
        assert_eq!(seen_by(old, new, Mysql), [(false, false), (false, true)]);
        assert!(differs(old, new, Mysql));
        // Only with names in `\"` does the backslash not escape one.
        let old = r#"select "a\" as x, ';  y' as z"#;
        let new = "select \"a\\\" as x, ';\ny' as z";
        assert!(seen_by(old, new, Mysql).contains(&(true, true)));
        assert!(differs(old, new, Mysql));
    }

    #[test]
    fn postgres_with_backslash_escapes_is_looked_at() {
        // A server with `standard_conforming_strings = off`.
        let old = r"select 'O\'Neil' as a, 'a\\b\'cd' as b,'x\\y' as c";
        let new = r"select 'O\' Neil' as a, ' a\\b\'cd' as b, 'x\\y' as c";
        assert_eq!(seen_by(old, new, Dialect::Postgres), [(true, true)]);
        assert!(differs(old, new, Dialect::Postgres));
    }

    #[test]
    fn blanks_count_where_tokens_dont_show_them() {
        for (old, new, dialect) in [
            ("select a < = b", "select a <= b", Dialect::Postgres),
            ("select a <= b", "select a < = b", Dialect::Oracle),
            ("select a - -1", "select a --1", Dialect::Sqlite),
            ("select count (*)", "select count(*)", Dialect::Mysql),
            ("select count(*)", "select count (*)", Dialect::Mysql),
        ] {
            assert!(differs(old, new, dialect), "{old} and {new}");
        }
        assert!(!differs(
            "select count (*)",
            "select count(*)",
            Dialect::Postgres
        ));
        assert!(!differs(
            "select  a ,b -- c  \nfrom t",
            "select a, b -- c\nfrom t",
            Dialect::Postgres
        ));
    }

    #[test]
    fn a_changed_string_name_or_comment_is_seen() {
        for dialect in DIALECTS {
            for (old, new) in [
                ("select 'a  b'", "select 'a b'"),
                ("select \"a  b\"", "select \"a b\""),
                ("select 1 /* a  b */", "select 1 /* a b */"),
                ("select 1 -- a  b\n", "select 1 -- a b\n"),
                ("select 1 -- a\n, 2", "select 1 -- a, 2"),
                ("select a from t", "select a from u"),
                ("select a from t", "select a from t t"),
                ("select a, b from t", "select a b from t"),
            ] {
                assert!(differs(old, new, dialect), "{dialect:?}: {old} and {new}");
                let all = [(0..old.len(), 0..new.len())];
                assert!(
                    !difference(old, new, &all, &[], dialect, false, false)
                        .0
                        .is_empty()
                );
            }
        }
    }

    #[test]
    fn a_reading_that_breaks_down_goes_on_with_the_next_statement() {
        // Without backslash escapes the first statement leaves a quote open. The second is
        // only right without them.
        let old = r"select 'it\'s'; select 'C:\' as a, ';  x' as b";
        let new = "select 'it\\'s'; select 'C:\\' as a, ';\nx' as b";
        // Where the usual reading cuts, the third statement begins inside of the string.
        let second = old.find("; ").map_or(0, |at| at + 2);
        let third = old.find("x'").unwrap_or(0);
        let statements = [
            (0..second - 2, 0..second - 2),
            (second..third - 3, second..third - 3),
            (third..old.len(), third..new.len()),
        ];
        assert!(
            !difference(old, new, &statements, &[], Dialect::Mysql, true, false)
                .0
                .is_empty()
        );
    }

    #[test]
    fn a_reading_that_cant_read_the_text_looks_at_each_statement() {
        // Without `standard_conforming_strings`, the `'\'` swallows what follows.
        let old = r"select 1 escape '\'; select  'a'; select 'b'";
        let new = r"select 1 escape '\'; select 'a'; select 'b'";
        let second = old.find("select  ").unwrap_or(0);
        let third = old.find("select 'b").unwrap_or(0);
        let statements = [
            (0..second - 2, 0..second - 2),
            (second..third - 2, second..third - 3),
            (third..old.len(), third - 1..new.len()),
        ];
        assert!(
            difference(old, new, &statements, &[], Dialect::Postgres, true, false)
                .0
                .is_empty()
        );
        // What a statement means by itself still counts.
        let new = r"select 1 escape '\'; select  'a '; select 'b'";
        let statements = [
            (0..second - 2, 0..second - 2),
            (second..third - 2, second..third - 1),
            (third..old.len(), third + 1..new.len()),
        ];
        assert!(
            !difference(old, new, &statements, &[], Dialect::Postgres, true, false)
                .0
                .is_empty()
        );
    }

    #[test]
    fn a_backslash_outside_of_quotes_ends_a_reading() {
        let text = r"select  'O\'Neil', 'O\'Hara'";
        let new = r"select 'O\'Neil', 'O\'Hara'";
        assert!(!differs(text, new, Dialect::Mysql));
    }

    #[test]
    fn a_large_text_is_read_in_all_ways_side_by_side() {
        let filler = "select 1;\n".repeat(LARGE / 10 + 1);
        // Only a reading with backslash escapes, not the first one, sees this difference.
        let old = format!("{filler}select 'O\\'Neil', 'a\\\\b\\'cd', 'x\\\\y'");
        let new = format!("{filler}select 'O\\' Neil', ' a\\\\b\\'cd', 'x\\\\y'");
        assert!(differs(&old, &new, Dialect::Postgres));
        assert!(!differs(&old, &old, Dialect::Postgres));
        for dialect in DIALECTS {
            let all = [(0..old.len(), 0..new.len())];
            assert!(
                !difference(&old, &new, &all, &[], dialect, false, false)
                    .0
                    .is_empty()
            );
        }
    }

    #[test]
    fn nothing_may_change_in_the_data_of_copy() {
        use crate::split::split;
        // With the data cut out, the place of the edit would be among the blanks of the `select`,
        // where one more of them is no difference.
        let text = "copy t from stdin;\naaaaaaaaaaaaaaaaaa b\n\\.\nselect                    1;\n";
        let pieces = split(text, Some(Dialect::Postgres));
        let statements: Vec<_> = pieces.iter().filter(|piece| !piece.is_empty()).collect();
        let data = copy_data(text, &statements, Dialect::Postgres);
        let bodies: Vec<_> = statements.iter().map(|piece| piece.body.clone()).collect();
        let at = text.find("a b").unwrap() + 1;
        let edit = Edit {
            range: at..at + 1,
            text: "  ".to_owned(),
        };
        let (places, _) = differences(
            text,
            &[edit],
            &bodies,
            &data,
            Dialect::Postgres,
            true,
            false,
        );
        assert_eq!(places, [at]);
    }
}
