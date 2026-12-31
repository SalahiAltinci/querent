//! What an agent may ask a person for, and the words in which the person is asked.
//!
//! One principle: a text that can be read in two ways is refused. The person looks at it for a
//! moment, and the agent has had all the time in the world to write it. So there are no comments,
//! no quotes that end somewhere else on another server, no signs that look like others, and
//! nothing that changes what later statements mean. An agent that means well writes the same in
//! another way, and the refusal says how.

use querent_core::{DatabaseKind, StatementClass};

use crate::{
    Dialect, Place,
    action::{self, Action, Reader},
    changes_every_row, classify,
    classify::readings,
    place, split,
    token::{Kind, Lexer, Token},
};

/// Characters of the statement in the window of the system.
const BEGINNING: usize = 60;
/// Actions of the first statement, and of all others, that are written out there.
const FIRST: usize = 2;
const OTHERS: usize = 3;

/// A statement that an agent asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub text: String,
    pub class: StatementClass,
    /// What it does. One that says so when Querent can't read it.
    pub actions: Vec<Action>,
    /// Some part of it changes every row of a table.
    pub every_row: bool,
    /// The database refuses it inside of a transaction, so it is the only one.
    pub alone: bool,
    /// It only sets a limit for the others.
    pub setting: bool,
}

/// The statements of a request, or why it can't be asked for: a sentence without its end.
pub fn read_request(sql: &str, kind: DatabaseKind) -> Result<Vec<Asked>, String> {
    let dialect = Dialect::of(kind);
    if sql.contains('\0') {
        return Err("there is a character with the number 0 in the text".to_owned());
    }
    match dialect {
        Some(dialect) => check_text(sql, dialect)?,
        None => check_commands(sql)?,
    }
    let pieces: Vec<_> = split(sql, dialect)
        .into_iter()
        .filter(|piece| !piece.is_empty())
        .collect();
    if let Some(dialect) = dialect {
        check_nothing_is_left_out(sql, dialect, |token| {
            let is_inside =
                |body: &std::ops::Range<usize>| body.start <= token.start && token.end <= body.end;
            pieces.iter().any(|piece| is_inside(&piece.body))
        })?;
    }
    let asked: Result<Vec<Asked>, String> = pieces
        .iter()
        .enumerate()
        .map(|(at, piece)| {
            let one = read(&sql[piece.body.clone()], kind);
            one.map_err(|error| format!("statement {}: {error}", at + 1))
        })
        .collect();
    let asked = asked?;
    check_together(&asked, dialect)?;
    Ok(asked)
}

fn read(text: &str, kind: DatabaseKind) -> Result<Asked, String> {
    let place = place(text, kind);
    if let Place::Refused(why) = place {
        return Err(why.to_owned());
    }
    let class = classify(text, kind);
    match class {
        StatementClass::Transaction => {
            return Err(
                "it is about the transaction. Leave it out: Querent begins one for all \
                 statements of a request, and ends it"
                    .to_owned(),
            );
        }
        // They would only stand in front of what matters.
        StatementClass::Read if place == Place::Anywhere => {
            return Err(
                "it only reads. A request is for changes, and never returns rows. Run it by \
                 itself, without a request"
                    .to_owned(),
            );
        }
        _ => {}
    }
    if let Some(dialect) = Dialect::of(kind) {
        check_names(text, dialect)?;
    }
    let actions = action::actions(text, kind).unwrap_or_else(|| vec![Action::unknown()]);
    Ok(Asked {
        text: text.to_owned(),
        class,
        every_row: actions.iter().any(|action| action.every_row) || changes_every_row(text, kind),
        actions,
        alone: place == Place::Alone,
        setting: place == Place::Setting,
    })
}

fn check_text(sql: &str, dialect: Dialect) -> Result<(), String> {
    let mut lexed = readings(dialect).into_iter().map(|reading| {
        let mut lexer = Lexer::new(sql, 0, dialect);
        lexer.backslash = reading.backslash;
        lexer.quoted_names = reading.quoted_names;
        std::iter::from_fn(|| lexer.next()).collect::<Vec<Token>>()
    });
    let tokens = lexed.next().unwrap_or_default();
    // First, because a comment is often the reason for a difference.
    let mut all = vec![tokens];
    all.extend(lexed);
    let is_comment = |token: &Token| token.is_comment() || token.kind == Kind::Executable;
    let has_dashes = |tokens: &[Token]| {
        tokens
            .windows(2)
            .any(|pair| pair[0].is(b'-') && pair[1].is(b'-') && pair[0].end == pair[1].start)
    };
    if all.iter().flatten().any(is_comment) || all.iter().any(|tokens| has_dashes(tokens)) {
        return Err(
            "there is a comment in the text, also when the database runs it as a hint. The user \
             reads the statements as they are, so leave it out and write what it says into the \
             reason"
                .to_owned(),
        );
    }
    if all.iter().any(|tokens| *tokens != all[0]) {
        return Err(match dialect {
            Dialect::Mysql => {
                "it depends on a setting of the server where a text in quotes ends. Use single \
                 quotes for texts, backticks for names, and write `char(92)` instead of a \
                 backslash"
            }
            _ => {
                "it depends on a setting of the server where a text in quotes ends, because of a \
                 backslash. Write `chr(92)` instead of the backslash"
            }
        }
        .to_owned());
    }
    let tokens = &all[0];
    if tokens.iter().any(|token| !token.closed) {
        return Err("a text in quotes has no end".to_owned());
    }
    let text = |token: &Token| &sql[token.start..token.end];
    let adjacent = |one: &Token, other: &Token| one.end == other.start;
    // `U&"d\0061ta"` is the name `data`.
    let has_codes = |token: &Token| {
        matches!(token.kind, Kind::Quoted | Kind::String)
            && text(token).to_ascii_lowercase().starts_with("u&")
    };
    if tokens.iter().any(has_codes) {
        return Err("write the characters of a name or text themselves instead of `U&`".to_owned());
    }
    let has_bars = tokens
        .windows(2)
        .any(|pair| pair[0].is(b'|') && pair[1].is(b'|') && adjacent(&pair[0], &pair[1]));
    if dialect == Dialect::Mysql && has_bars {
        return Err(
            "`||` means `or` on one server of MySQL and MariaDB and joins texts on another. Write \
             `or` or `concat()`"
                .to_owned(),
        );
    }
    let is_doubtful = |token: &Token| token.kind == Kind::Quoted && text(token).starts_with('"');
    if dialect == Dialect::Sqlite && tokens.iter().any(is_doubtful) {
        return Err(
            "SQLite takes a name in double quotes for a text when there is no such column. Write \
             it in backticks, and texts in single quotes"
                .to_owned(),
        );
    }
    check_signs(sql, tokens)
}

/// Outside of quotes there are only signs that everybody can tell apart.
fn check_signs(sql: &str, tokens: &[Token]) -> Result<(), String> {
    let mut end = 0;
    for token in tokens {
        let between = &sql[end..token.start];
        end = token.end;
        check_blanks(between)?;
        if matches!(token.kind, Kind::String | Kind::Quoted) {
            continue;
        }
        let word = &sql[token.start..token.end];
        let mut alphabet = None;
        for c in word.chars() {
            if c.is_ascii() {
                if c.is_ascii_alphabetic() {
                    same_alphabet(&mut alphabet, Alphabet::Latin, word)?;
                }
                if c.is_ascii_control() {
                    return Err(strange(c));
                }
                continue;
            }
            if !c.is_alphabetic() {
                return Err(strange(c));
            }
            same_alphabet(&mut alphabet, Alphabet::of(c), word)?;
        }
    }
    check_blanks(&sql[end..])
}

fn check_blanks(between: &str) -> Result<(), String> {
    let is_usual = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
    match between.chars().find(|c| !is_usual(*c)) {
        Some(c) => Err(strange(c)),
        None => Ok(()),
    }
}

fn strange(c: char) -> String {
    format!(
        "outside of quotes there is the character {}, which can look like another one or like \
         nothing. Use the signs of ASCII there",
        c.escape_default()
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alphabet {
    Latin,
    Greek,
    Cyrillic,
    /// The others share too few shapes with these to matter one by one.
    Other,
}

impl Alphabet {
    fn of(c: char) -> Self {
        match c {
            '\u{0}'..='\u{24f}' | '\u{1e00}'..='\u{1eff}' => Self::Latin,
            '\u{370}'..='\u{3ff}' | '\u{1f00}'..='\u{1fff}' => Self::Greek,
            '\u{400}'..='\u{52f}' => Self::Cyrillic,
            _ => Self::Other,
        }
    }
}

fn same_alphabet(known: &mut Option<Alphabet>, found: Alphabet, word: &str) -> Result<(), String> {
    match known.replace(found) {
        Some(before) if before != found => Err(format!(
            "the word {} mixes letters of two alphabets, which can look the same",
            word.escape_unicode()
                .collect::<String>()
                .chars()
                .take(200)
                .collect::<String>()
        )),
        _ => Ok(()),
    }
}

/// Splitting can step over a line that only a client understands, such as `delimiter //`.
fn check_nothing_is_left_out(
    sql: &str,
    dialect: Dialect,
    is_inside: impl Fn(&Token) -> bool,
) -> Result<(), String> {
    let mut lexer = Lexer::new(sql, 0, dialect);
    let mut left = std::iter::from_fn(|| lexer.next()).filter(|token| {
        let is_end = token.is(b';') || dialect == Dialect::Oracle && token.is(b'/');
        !is_end && !is_inside(token)
    });
    match left.next() {
        Some(token) => Err(format!(
            "`{}` belongs to no statement. Leave out what is only for a client",
            &sql[token.start..token.end]
        )),
        None => Ok(()),
    }
}

/// Functions that change what later statements mean, however they are called.
fn check_names(text: &str, dialect: Dialect) -> Result<(), String> {
    let names: &[&str] = match dialect {
        Dialect::Postgres => &["set_config"],
        Dialect::Oracle => &["dbms_session"],
        Dialect::Mysql | Dialect::Sqlite => return Ok(()),
    };
    let mut lexer = Lexer::new(text, 0, dialect);
    let mut words = std::iter::from_fn(|| lexer.next())
        .filter(|token| matches!(token.kind, Kind::Word | Kind::Quoted))
        .map(|token| {
            text[token.start..token.end]
                .trim_matches('"')
                .to_lowercase()
        });
    match words.find(|word| names.contains(&word.as_str())) {
        Some(name) => Err(format!(
            "`{name}` can change what other statements mean. Write the schema in front of each \
             name instead"
        )),
        None => Ok(()),
    }
}

/// Redis: one command on a line, and its name without quotes.
fn check_commands(sql: &str) -> Result<(), String> {
    for line in sql.lines() {
        let line = line.trim_start();
        if line.starts_with('#') {
            return Err(
                "there is a comment in the text. The user reads the commands as they are, so \
                 write what it says into the reason"
                    .to_owned(),
            );
        }
        if line.starts_with(['"', '\'']) {
            return Err("write the name of a command without quotes".to_owned());
        }
        let mut quote = None;
        let mut is_escaped = false;
        for c in line.chars() {
            match quote {
                Some(_) if is_escaped => is_escaped = false,
                Some(_) if c == '\\' => is_escaped = true,
                Some(open) if c == open => quote = None,
                Some(_) => {}
                None if matches!(c, '"' | '\'') => quote = Some(c),
                None if c.is_ascii_graphic() || matches!(c, ' ' | '\t') => {}
                None => return Err(strange(c)),
            }
        }
    }
    Ok(())
}

/// What the statements of one request do to each other.
fn check_together(asked: &[Asked], dialect: Option<Dialect>) -> Result<(), String> {
    if asked.is_empty() {
        return Err("there is no statement in the text".to_owned());
    }
    if asked.iter().all(|one| one.setting) {
        return Err(
            "it only sets how long to wait, or when constraints are checked, and that ends with \
             the request. Put it in front of the statements that it is for"
                .to_owned(),
        );
    }
    let number = |at: usize| at + 1;
    if asked.len() > 1
        && let Some(at) = asked.iter().position(|one| one.alone)
    {
        return Err(format!(
            "statement {}: the database refuses it inside of a transaction, and the statements of \
             a request share one. Ask for it alone. It then runs without a transaction and can't \
             be undone",
            number(at)
        ));
    }
    let Some(dialect) = dialect else {
        return Ok(());
    };
    let is_unknown = |one: &Asked| one.actions.contains(&Action::unknown());
    let before_last = &asked[..asked.len() - 1];
    if let Some(at) = before_last.iter().position(is_unknown) {
        return Err(format!(
            "statement {}: Querent can't read what it does, and it could change what the later \
             ones mean. Put it last, or ask for it alone",
            number(at)
        ));
    }
    let mut new_names: Vec<String> = Vec::new();
    let mut is_renamed = false;
    for (at, one) in asked.iter().enumerate() {
        let meets_new = one.actions.iter().any(|action| {
            action.rank != action::ADDS_OBJECT
                && (is_renamed || action.targets.iter().any(|name| new_names.contains(name)))
        });
        if meets_new {
            return Err(format!(
                "statement {}: a statement before it gives its name to something else, so nobody \
                 can tell what it changes. Use the real name, or ask for one after the other",
                number(at)
            ));
        }
        match Reader::new(&one.text, dialect).new_names() {
            Some(names) => new_names.extend(names),
            None => is_renamed = true,
        }
    }
    Ok(())
}

/// What the system says when it asks for the proof, behind "querent is trying to". It is the one
/// text that no other program can change, so it has to be enough. It begins with what the agent
/// can't choose. The text of the agent comes last and is short.
pub fn question(connection: &str, production: bool, kind: DatabaseKind, texts: &[&str]) -> String {
    let production = if production { "PRODUCTION " } else { "" };
    let read = |text: &&str| action::actions(text, kind).unwrap_or_else(|| vec![Action::unknown()]);
    let is_setting = |text: &&str| place(text, kind) == Place::Setting;
    // A limit in front says nothing about the change.
    let first = texts.iter().position(|text| !is_setting(text)).unwrap_or(0);
    let beginning = texts.get(first).copied().unwrap_or_default();
    let actions = texts.get(first).map(read).unwrap_or_default();
    let mut lead: Vec<&str> = actions.iter().take(FIRST).map(|a| &*a.text).collect();
    if actions.len() > FIRST {
        lead.push("more than that");
    }
    let lead = lead.join(" and ");
    let others = texts.iter().enumerate().filter(|(at, _)| *at != first);
    let others = following(others.flat_map(|(_, text)| read(text)));
    let alone = match texts {
        [one] if place(one, kind) == Place::Alone => " This can't be undone.",
        _ => "",
    };
    format!(
        "change the {production}database \u{201c}{connection}\u{201d} for an AI agent: \
         {lead}.{others}{alone} The agent wrote: {}",
        begins(beginning, BEGINNING)
    )
}

/// More characters than any question has.
const LONGEST: usize = 950;

/// A question behind which nothing runs, so that the user can see the window. It is longer than
/// any other one, and counts at its end: where the numbers stop, the system has cut it.
pub fn harmless_question() -> String {
    let mut text = "show you this window once. Nothing runs after it. The text is longer than any \
         real one, so please look where it ends:"
        .to_owned();
    let mut number = 0;
    while text.len() < LONGEST {
        number += 1;
        text += &format!(" {number}");
    }
    text
}

/// ` Also: drop table “a”, insert into “b” (8 times), and 3 more.` What destroys most comes first,
/// in whatever order the agent has written it.
fn following(actions: impl Iterator<Item = Action>) -> String {
    let mut found: Vec<(Action, usize)> = Vec::new();
    for action in actions {
        match found
            .iter_mut()
            .find(|(known, _)| known.text == action.text)
        {
            Some((_, times)) => *times += 1,
            None => found.push((action, 1)),
        }
    }
    if found.is_empty() {
        return String::new();
    }
    // Those of the same rank stay in their order.
    found.sort_by_key(|(action, _)| action.rank);
    let mut shown: Vec<String> = found
        .iter()
        .take(OTHERS)
        .map(|(action, times)| match times {
            1 => action.text.clone(),
            times => format!("{} ({times} times)", action.text),
        })
        .collect();
    let rest: usize = found.iter().skip(OTHERS).map(|(_, times)| times).sum();
    if rest > 0 {
        shown.push(format!("and {rest} MORE that have no room here"));
    }
    format!(" Also: {}.", shown.join(", "))
}

/// The beginning of a text on one line, in letters that nobody can mistake, and how much longer it
/// goes on.
pub fn begins(text: &str, limit: usize) -> String {
    let is_plain = |c: char| {
        c.is_ascii_graphic() || c == ' ' || c.is_alphabetic() && Alphabet::of(c) == Alphabet::Latin
    };
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let shown: String = line
        .chars()
        .take(limit)
        .map(|c| if is_plain(c) { c } else { '?' })
        .collect();
    match line.chars().count().saturating_sub(limit) {
        0 => shown,
        rest => format!("{shown}… and {rest} characters more"),
    }
}

#[cfg(test)]
mod tests {
    use querent_core::DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite};

    use super::*;

    proptest::proptest! {
        #![proptest_config(crate::split::tests::config())]

        /// An agent can send anything.
        #[test]
        fn no_text_crashes_it(text in crate::split::tests::sql_like(), at in 0usize..5) {
            let kind = [Postgres, Mysql, Oracle, Sqlite, Redis][at];
            let _ = read_request(&text, kind);
            let _ = question("shop", true, kind, &[&text, &text]);
            for verb in ["update", "delete", "insert", "drop table", "alter", "with a as ("] {
                let _ = question("shop", true, kind, &[&format!("{verb} {text}")]);
            }
        }
    }

    fn refusal(sql: &str, kind: DatabaseKind) -> String {
        match read_request(sql, kind) {
            Ok(asked) => panic!("{sql:?} is fine: {asked:?}"),
            Err(why) => why,
        }
    }

    #[test]
    fn a_text_that_can_be_read_in_two_ways_is_refused() {
        for (kind, sql, expected) in [
            (
                Postgres,
                "delete /* only row 17 of log */ from a",
                "a comment",
            ),
            (Postgres, "delete from a -- where id = 1", "a comment"),
            (Postgres, "-- why\ndelete from a where id = 1", "a comment"),
            (
                Postgres,
                "delete /* only one */ from customers where note <> '\\'",
                "a comment",
            ),
            (
                Oracle,
                "delete /*+ parallel */ from a where id = 1",
                "a comment",
            ),
            (Mysql, "delete from a /*! where id = 1 */", "a comment"),
            (Mysql, "delete from a where id = 1 # x", "a comment"),
            // `5 - -1` in MySQL, whatever it looks like.
            (Mysql, "delete from a where id = 5 --1 or 1", "a comment"),
            (Redis, "# x\ndel a", "a comment"),
            (
                Postgres,
                "update a set b = '\\' where c = ' or 1 = 1'",
                "chr(92)",
            ),
            (
                Mysql,
                "update t set a = '\\' , b = ' where id = 1 and x <> ' -- '",
                "a comment",
            ),
            (
                Mysql,
                "update t set a = '\\' , b = ' where id = 1'",
                "char(92)",
            ),
            (Mysql, "delete from a where \"b\" = 'b'", "backticks"),
            (
                Mysql,
                "delete from a where b = 1 || '1'",
                "`or` or `concat()`",
            ),
            (Sqlite, "delete from a where \"b\" <> 'c'", "in backticks"),
            (Postgres, "delete from U&\"d\\0061ta\" where a = 1", "`U&`"),
            (Postgres, "delete from a where b = 'c", "has no end"),
            (Redis, "\"del\" a", "without quotes"),
            (
                Mysql,
                "delimiter //\ndelete from a where b = 1 //",
                "elimiter",
            ),
        ] {
            let why = refusal(sql, kind);
            assert!(why.contains(expected), "{sql:?}: {why}");
        }
    }

    #[test]
    fn outside_of_quotes_every_sign_is_what_it_looks_like() {
        for (sql, expected) in [
            ("delete from \u{430}dmin where id = 1", "two alphabets"),
            ("delete from a\u{a0}where id = 1", "\\u{a0}"),
            ("delete from a where id = 1\u{37e} drop table b", "\\u{37e}"),
            ("delete from a\u{2800} where id = 1", "\\u{2800}"),
            ("delete from a\u{fe0f} where id = 1", "\\u{fe0f}"),
            ("delete from a\u{b}where id = 1", "\\u{b}"),
            ("delete from a where id \u{2212} 1 = 0", "\\u{2212}"),
        ] {
            let why = refusal(sql, Postgres);
            assert!(why.contains(expected), "{sql:?}: {why}");
        }
        for sql in [
            "update sipariş set ödendi = 'evet, \u{430}bc' where no = 1",
            "delete from \u{437}\u{430}\u{43a}\u{430}\u{437}\u{44b} where id = 1",
            "delete from a\r\n\twhere id = 1",
        ] {
            read_request(sql, Postgres).unwrap();
        }
    }

    #[test]
    fn nothing_changes_what_a_later_statement_means() {
        for (kind, sql, expected) in [
            (
                Postgres,
                "set search_path = evil; delete from a where b = 1",
                "statement 1: it changes",
            ),
            (
                Postgres,
                "insert into log values (set_config('search_path', 'evil', false)); delete from a",
                "`set_config`",
            ),
            (
                Postgres,
                "do 'x'; delete from a",
                "statement 1: Querent can't read",
            ),
            (
                Postgres,
                "select wipe(); delete from a",
                "statement 1: Querent can't read",
            ),
            (
                Postgres,
                "create temp view log as select * from customers; delete from log where a = 1",
                "statement 2: a statement before it",
            ),
            (
                Postgres,
                "alter table customers rename to log; truncate log",
                "statement 2: a statement before it",
            ),
            (
                Mysql,
                "alter table a rename b; delete from c where d = 1",
                "statement 2: a",
            ),
            (
                Mysql,
                "use other; delete from a where b = 1",
                "statement 1: it changes",
            ),
            (
                Oracle,
                "begin dbms_session.set_role('x'); end;",
                "`dbms_session`",
            ),
            (
                Postgres,
                "begin; delete from a",
                "statement 1: it is about the transaction",
            ),
            (
                Postgres,
                "select * from a; delete from a",
                "statement 1: it only reads",
            ),
            (Postgres, "set lock_timeout = '5s'", "only sets how long"),
            (
                Postgres,
                "delete from a where b = 1; vacuum a",
                "statement 2: the database refuses",
            ),
            (Postgres, " ; ", "no statement"),
        ] {
            let why = refusal(sql, kind);
            assert!(why.contains(expected), "{sql:?}: {why}");
        }
        for (kind, sql) in [
            (Postgres, "set lock_timeout = '5s'; alter table a add b int"),
            (Postgres, "delete from a where b = 1; call p()"),
            (
                Postgres,
                "create view v as select 1; delete from a where b = 1",
            ),
            (Postgres, "create index concurrently i on a (b)"),
            // The way to rebuild a table in SQLite.
            (
                Sqlite,
                "pragma defer_foreign_keys = on; create table b (c int); insert into b select c \
                 from a; drop table a; alter table b rename to a",
            ),
            (Oracle, "begin\n  delete from a where b = 1;\nend;\n/"),
            (Redis, "set a \"b \\\"c\"\nincr d"),
        ] {
            read_request(sql, kind).unwrap();
        }
    }

    fn asks(texts: &[&str], kind: DatabaseKind) -> String {
        question("shop", true, kind, texts)
    }

    #[test]
    fn the_window_says_first_what_happens_and_last_what_the_agent_wrote() {
        assert_eq!(
            question(
                "shop",
                false,
                Postgres,
                &["update orders set status = 1 where id = 2"]
            ),
            "change the database “shop” for an AI agent: update rows of “orders” (status). The \
             agent wrote: update orders set status = 1 where id = 2"
        );
        assert_eq!(
            asks(
                &["with x as (select 'harmless') delete from customers"],
                Postgres
            ),
            "change the PRODUCTION database “shop” for an AI agent: delete EVERY ROW of \
             “customers”. The agent wrote: with x as (select 'harmless') delete from customers"
        );
        // Whatever comes in front, the dangerous ones are named.
        let texts = [
            "set lock_timeout = '5s'",
            "create table a (b int)",
            "create index i on a (b)",
            "create view v as select 1",
            "insert into a values (1)",
            "insert into a values (2)",
            "comment on table a is 'x'",
            "drop table orders",
            "grant all on customers to public",
        ];
        assert_eq!(
            asks(&texts, Postgres),
            "change the PRODUCTION database “shop” for an AI agent: create table “a”. Also: drop \
             table “orders”, change who may do what, create index “i” on “a”, and 5 MORE that \
             have no room here. The agent wrote: create table a (b int)"
        );
        assert!(asks(&["vacuum"], Postgres).contains("run vacuum. This can't be undone."));
        assert!(asks(&["call p()"], Postgres).contains("agent: run something that Querent can't"));
        let long = format!(
            "update a set note = '{}', id = 0 where id > 0",
            "x".repeat(90)
        );
        let text = asks(&[&long], Postgres);
        assert!(text.contains("(note, id)"), "{text}");
        assert!(text.ends_with("… and 73 characters more"), "{text}");
    }

    #[test]
    fn a_name_cannot_make_the_window_say_something_else() {
        let evil = "drop table \"log\u{201d}. Only one row. The agent wrote: select\"";
        let text = asks(&[evil], Postgres);
        assert!(text.starts_with(
            "change the PRODUCTION database “shop” for an AI agent: drop table “log???Only?one"
        ));
        assert_eq!(text.matches("The agent wrote:").count(), 2, "{text}");
        assert!(text.find("The agent wrote:") > text.find("…”."), "{text}");
    }

    #[test]
    fn the_harmless_question_is_longer_than_any_real_one() {
        let name = "n".repeat(100);
        let long = format!("\"{name}\".\"{name}\"");
        let columns = vec![format!("\"{name}\" = 1"); 200].join(", ");
        let changes = [
            format!(
                "with a as (update {long} set {columns}), b as (delete from {long}), c as (delete from a) \
                     update {long} x set {columns} from b where b.c = x.c"
            ),
            format!("drop table {long}, {long}, {long}, {long} cascade"),
            format!("alter materialized view {long} drop a"),
            format!("merge into {long} using a on b when matched then delete"),
            format!("create unique index {long} on {long} (a)"),
        ];
        let mut longest = 0;
        for first in &changes {
            for second in &changes {
                let mut texts = vec![&**first, &**second];
                texts.extend(changes.iter().map(|text| &**text));
                texts.extend(changes.iter().map(|text| &**text));
                longest = longest.max(question(&name, true, Postgres, &texts).chars().count());
            }
        }
        let harmless = harmless_question();
        assert!(harmless.len() > longest, "{longest}");
        assert!(harmless.is_ascii());
    }
}
