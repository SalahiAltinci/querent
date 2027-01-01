//! What an agent may ask a person for, and the words in which the person is asked.
//!
//! One principle: a text that can be read in two ways is refused. The person looks at it for a
//! moment, and the agent has had all the time in the world to write it. So there are no comments,
//! no quotes that end somewhere else on another server, no signs that look like others, and
//! nothing that changes what later statements mean. An agent that means well writes the same in
//! another way, and the refusal says how.

use querent_core::{ChangedRows, DatabaseKind, Effect, StatementClass};

use crate::{
    Dialect, StatementPlace, World,
    action::{self, Action, Count, Reader, needs_room},
    changes_every_row, classify,
    classify::readings,
    place, split,
    strict::{self, Part, What},
    token::{Kind, Lexer, Token},
};

/// Characters of the statement in the window of the system.
const BEGINNING: usize = 60;
/// Effects of the first statement, and of all others, that are written out there.
const FIRST: usize = 2;
const OTHERS: usize = 3;
/// Reasons for one refusal. An agent that hears them one after the other asks as many times.
const REASONS: usize = 5;

/// A statement that an agent asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub text: String,
    pub class: StatementClass,
    /// What it does, the worst first.
    pub effects: Vec<Effect>,
    /// Some part of it changes every row of a table.
    pub every_row: bool,
    /// The database refuses it inside of a transaction, so it is the only one.
    pub alone: bool,
    /// It only sets a limit for the others.
    pub setting: bool,
    /// How to find the number of rows, if that is safe.
    pub count: Option<Count>,
    /// A rollback may leave something of it, because a table has no transactions.
    pub may_stay: bool,
}

/// The statements of a request, or why it can't be asked for: a sentence without its end, or a few
/// of them. It has no effects yet: `Lookup` says what to ask the database, and then `explain` finds
/// them.
pub fn read_request(sql: &str, kind: DatabaseKind) -> Result<Vec<Asked>, String> {
    let dialect = Dialect::of(kind);
    if sql.contains('\0') {
        return Err("there is a character with the number 0 in the text".to_owned());
    }
    let mut problems = Problems::default();
    match dialect {
        Some(dialect) => check_text(sql, dialect, &mut problems),
        None => check_commands(sql, &mut problems),
    }
    if problems.is_final {
        // Nobody knows where a statement ends.
        return Err(problems.text());
    }
    let pieces: Vec<_> = split(sql, dialect)
        .into_iter()
        .filter(|piece| !piece.is_empty())
        .collect();
    if let Some(dialect) = dialect {
        let left = check_nothing_is_left_out(sql, dialect, |token| {
            let is_inside =
                |body: &std::ops::Range<usize>| body.start <= token.start && token.end <= body.end;
            pieces.iter().any(|piece| is_inside(&piece.body))
        });
        problems.note(left);
    }
    let mut asked = Vec::new();
    for (at, piece) in pieces.iter().enumerate() {
        match read(&sql[piece.body.clone()], kind) {
            Ok(one) => asked.push(one),
            Err(why) => problems.add(format!("statement {}: {why}", at + 1)),
        }
    }
    // The numbers of the statements would be wrong without the others.
    if asked.len() == pieces.len() {
        problems.note(check_together(&asked, dialect));
    }
    match problems.found.is_empty() {
        true => Ok(asked),
        false => Err(problems.text()),
    }
}

#[derive(Default)]
struct Problems {
    found: Vec<String>,
    /// What comes after this would only be a guess.
    is_final: bool,
}

impl Problems {
    fn add(&mut self, why: String) {
        if !self.found.contains(&why) {
            self.found.push(why);
        }
    }

    fn note(&mut self, checked: Result<(), String>) {
        if let Err(why) = checked {
            self.add(why);
        }
    }

    fn text(&self) -> String {
        if let [only] = &self.found[..] {
            return only.clone();
        }
        let shown = self.found.iter().take(REASONS).enumerate();
        let mut lines: Vec<String> = shown
            .map(|(at, why)| format!("({}) {why}", at + 1))
            .collect();
        if self.found.len() > REASONS {
            lines.push(format!("and {} more", self.found.len() - REASONS));
        }
        format!(
            "there are {} reasons. {}",
            self.found.len(),
            lines.join(". ")
        )
    }
}

/// Finds out what the statements do, now that the names can be looked up, or why the user can't be
/// asked: the window has no room for something that they have to see.
pub fn explain(asked: &mut [Asked], kind: DatabaseKind, mut world: World) -> Result<(), String> {
    for (at, one) in asked.iter_mut().enumerate() {
        let described = action::describe(&one.text, kind, &mut world);
        if let Some(cut) = described
            .actions
            .iter()
            .find(|one| one.is_cut && (needs_room(&one.effect) || kind == DatabaseKind::Redis))
        {
            return Err(format!(
                "statement {}: the user has to see each name before they agree, and the window has \
                 room for 3 of them in one change: {}. Split it",
                at + 1,
                cut.effect
            ));
        }
        one.may_stay = described.may_stay;
        one.set(described.actions, described.count);
    }
    let statements: Vec<Statement> = asked.iter().map(Asked::shown).collect();
    let (first, others) = in_window(kind, &statements);
    let hidden = |effects: &[Repeated], room: usize| {
        let hidden = effects.iter().skip(room);
        hidden.filter(|(effect, _)| needs_room(effect)).count()
    };
    let count = hidden(&first, FIRST) + hidden(&others, OTHERS);
    if count > 0 {
        return Err(format!(
            "the user has to see every change that deletes, changes or drops something, or that \
             Querent can't read, and the window has room for {FIRST} of them in the first \
             statement and for {OTHERS} in all others. {count} more have no room. Split it into \
             several requests"
        ));
    }
    Ok(())
}

/// What the user has seen of a statement.
#[derive(Debug, Clone, Copy)]
pub struct Statement<'a> {
    pub text: &'a str,
    pub effects: &'a [Effect],
}

impl Asked {
    pub fn shown(&self) -> Statement<'_> {
        Statement {
            text: &self.text,
            effects: &self.effects,
        }
    }

    fn set(&mut self, actions: Vec<Action>, count: Option<Count>) {
        self.effects = actions.into_iter().map(|action| action.effect).collect();
        self.count = count;
        self.look_for_every_row();
    }

    fn look_for_every_row(&mut self) {
        let mut effects = self.effects.iter();
        self.every_row = effects.any(|effect| effect.rows == Some(ChangedRows::Every));
    }

    /// What `count` has found. `rows` is `None` when there was no answer in time, and `others` says
    /// whether some row of the table stays as it is.
    pub fn counted(&mut self, rows: Option<u64>, others: Option<bool>) {
        if let Some(count) = &self.count {
            count.tell(&mut self.effects, rows, others);
            self.look_for_every_row();
        }
    }
}

fn read(text: &str, kind: DatabaseKind) -> Result<Asked, String> {
    let place = place(text, kind);
    if let StatementPlace::Refused(why) = place {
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
        StatementClass::Read if place == StatementPlace::Anywhere => {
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
    let every_row = changes_every_row(text, kind);
    Ok(Asked {
        text: text.to_owned(),
        class,
        effects: Vec::new(),
        every_row,
        alone: place == StatementPlace::Alone,
        setting: place == StatementPlace::Setting,
        count: None,
        may_stay: false,
    })
}

fn check_text(sql: &str, dialect: Dialect, problems: &mut Problems) {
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
        problems.add(
            "there is a comment in the text, also when the database runs it as a hint. The user \
             reads the statements as they are, so leave it out and write what it says into the \
             reason"
                .to_owned(),
        );
    }
    if all.iter().any(|tokens| *tokens != all[0]) {
        problems.is_final = true;
        problems.add(match dialect {
            Dialect::Mysql => {
                "it depends on a setting of the server where a text in quotes ends. Use single \
                 quotes for texts and backticks for names. Write `''` for a quote inside of a \
                 text, and for a backslash close the text and join it with `char(92)`, as in \
                 `concat('C:', char(92), 'data')`"
            }
            _ => {
                "it depends on a setting of the server where a text in quotes ends, because of a \
                 backslash. Write `''` for a quote inside of a text, and `chr(92)` for a backslash, \
                 as in `'C:' || chr(92) || 'data'`"
            }
        }
        .to_owned());
        return;
    }
    let tokens = &all[0];
    if tokens.iter().any(|token| !token.closed) {
        problems.is_final = true;
        problems.add("a text in quotes has no end".to_owned());
        return;
    }
    let text = |token: &Token| &sql[token.start..token.end];
    let adjacent = |one: &Token, other: &Token| one.end == other.start;
    // `U&"d\0061ta"` is the name `data`.
    let has_codes = |token: &Token| {
        matches!(token.kind, Kind::Quoted | Kind::String)
            && text(token).to_ascii_lowercase().starts_with("u&")
    };
    if tokens.iter().any(has_codes) {
        problems
            .add("write the characters of a name or text themselves instead of `U&`".to_owned());
    }
    let has_bars = tokens
        .windows(2)
        .any(|pair| pair[0].is(b'|') && pair[1].is(b'|') && adjacent(&pair[0], &pair[1]));
    if dialect == Dialect::Mysql && has_bars {
        problems.add(
            "`||` means `or` on one server of MySQL and MariaDB and joins texts on another. Write \
             `or` or `concat()`"
                .to_owned(),
        );
    }
    let is_doubtful = |token: &Token| token.kind == Kind::Quoted && text(token).starts_with('"');
    if dialect == Dialect::Sqlite && tokens.iter().any(is_doubtful) {
        problems.add(
            "SQLite takes a name in double quotes for a text when there is no such column. Write \
             it in backticks, and texts in single quotes"
                .to_owned(),
        );
    }
    problems.note(check_signs(sql, tokens));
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
        // A comment is refused by itself.
        !is_end && !token.is_comment() && !is_inside(token)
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
fn check_commands(sql: &str, problems: &mut Problems) {
    for line in sql.lines() {
        problems.note(check_command(line));
    }
}

fn check_command(line: &str) -> Result<(), String> {
    {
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
    let mut reasons = Vec::new();
    let is_unknown = |one: &Asked| {
        strict::read(&one.text, dialect).is_none()
            && Reader::new(&one.text, dialect)
                .statement()
                .is_none_or(|all| all.is_empty())
    };
    let before_last = &asked[..asked.len() - 1];
    if let Some(at) = before_last.iter().position(is_unknown) {
        reasons.push(format!(
            "statement {}: Querent can't read what it does, and it could change what the later \
             ones mean. Put it last, or ask for it alone",
            number(at)
        ));
    }
    let mut new_names: Vec<String> = Vec::new();
    let mut is_renamed = false;
    let mut code: Option<usize> = None;
    for (at, one) in asked.iter().enumerate() {
        let reader = Reader::new(&one.text, dialect);
        let strict = strict::read(&one.text, dialect).map(|strict| strict.what);
        let first = reader.word(0);
        if let Some(code) = code.filter(|_| !one.setting && may_change_rows(&reader)) {
            reasons.push(format!(
                "statement {}: statement {} creates or changes something that the database runs by \
                 itself, such as a function or a trigger, so nobody can tell from this text what it \
                 changes. Ask for it in another request, when this one has run",
                number(at),
                number(code)
            ));
            break;
        }
        let targets = reader.statement().unwrap_or_default();
        let mut targets = targets.iter().flat_map(|action| &action.targets);
        let meets_new = !matches!(first, "create" | "comment" | "grant" | "revoke")
            && (is_renamed || targets.any(|name| new_names.contains(name)));
        if meets_new && !one.setting {
            reasons.push(format!(
                "statement {}: a statement before it gives its name to something else, so nobody \
                 can tell what it changes. Put the one that renames or creates that name last, or \
                 ask for one after the other",
                number(at)
            ));
            break;
        }
        if makes_code(&reader, strict.as_ref()) {
            code = code.or(Some(at));
        }
        match &strict {
            // A new name of a column is none for a table.
            Some(What::Alter(parts)) => {
                new_names.extend(parts.iter().filter_map(|part| match part {
                    Part::Rename(name) => name.last().map(|name| name.key.to_lowercase()),
                    _ => None,
                }));
            }
            _ => match reader.new_names() {
                Some(names) => new_names.extend(names),
                None => is_renamed = true,
            },
        }
    }
    match reasons.is_empty() {
        true => Ok(()),
        false => Err(reasons.join(". Also, ")),
    }
}

/// Whether the database runs something by itself after this that it didn't run before.
fn makes_code(reader: &Reader, strict: Option<&What>) -> bool {
    const RUNS: [&str; 17] = [
        "function",
        "procedure",
        "trigger",
        "rule",
        "policy",
        "type",
        "domain",
        "operator",
        "cast",
        "aggregate",
        "package",
        "event",
        "extension",
        "language",
        "conversion",
        "transform",
        "library",
    ];
    match strict {
        // An `enum` or a sequence.
        Some(What::Named(_) | What::Comment | What::Plain) => return false,
        Some(What::Alter(parts)) => {
            return parts.iter().any(|part| matches!(part, Part::Triggers(_)));
        }
        _ => {}
    }
    if !matches!(reader.word(0), "create" | "alter") {
        return false;
    }
    let mut first = (1..12).map(|at| reader.word(at));
    let is_table = matches!(reader.word(1), "table" | "index" | "view");
    // `alter table a enable always trigger b`
    !is_table && first.any(|word| RUNS.contains(&word))
        || is_table && first.any(|word| matches!(word, "trigger" | "rule" | "policy"))
}

/// Everything but what only creates, changes and drops objects.
fn may_change_rows(reader: &Reader) -> bool {
    let has_query = (1..200).any(|at| reader.word(at) == "select");
    match reader.word(0) {
        "comment" | "grant" | "revoke" | "drop" | "alter" => false,
        // From a query, which can call what is new.
        "create" => {
            has_query && (1..5).any(|at| matches!(reader.word(at), "table" | "materialized"))
        }
        _ => true,
    }
}

/// What the system says when it asks for the proof, behind "querent is trying to". It is the one
/// text that no other program can change, so it has to be enough. It begins with what the agent
/// can't choose. The text of the agent comes last and is short.
pub fn question(
    connection: &str,
    production: bool,
    kind: DatabaseKind,
    statements: &[Statement],
) -> String {
    let production = if production { "PRODUCTION " } else { "" };
    let (lead, others) = in_window(kind, statements);
    let mut first: Vec<String> = lead.iter().take(FIRST).map(told).collect();
    if lead.len() > FIRST {
        first.push("more than that".to_owned());
    }
    let first = first.join(" and ");
    let mut shown: Vec<String> = others.iter().take(OTHERS).map(told).collect();
    let rest: usize = others.iter().skip(OTHERS).map(|(_, times)| times).sum();
    if rest > 0 {
        shown.push(format!("and {rest} more that only add or set something"));
    }
    let others = match shown.is_empty() {
        true => String::new(),
        false => format!(" Also: {}.", shown.join(", ")),
    };
    let alone = match statements {
        [one] if place(one.text, kind) == StatementPlace::Alone => " This can't be undone.",
        _ => "",
    };
    let beginning = statements.get(leading(kind, statements));
    let beginning = beginning.map_or("", |one| one.text);
    format!(
        "change the {production}database \u{201c}{connection}\u{201d} for an AI agent: \
         {first}.{others}{alone} The agent wrote: {}",
        begins(beginning, BEGINNING)
    )
}

/// The first statement that is more than a limit for the others.
fn leading(kind: DatabaseKind, statements: &[Statement]) -> usize {
    let is_setting = |one: &Statement| place(one.text, kind) == StatementPlace::Setting;
    statements
        .iter()
        .position(|one| !is_setting(one))
        .unwrap_or(0)
}

/// An effect, and how often it is there.
type Repeated = (Effect, usize);

/// The effects of the leading statement, and those of all others, each with how often it is there.
/// What destroys most comes first, in whatever order the agent has written it.
fn in_window(kind: DatabaseKind, statements: &[Statement]) -> (Vec<Repeated>, Vec<Repeated>) {
    let leading = leading(kind, statements);
    let of = |is_first: bool| {
        let all = statements.iter().enumerate();
        let some = all.filter(move |(at, _)| (*at == leading) == is_first);
        added_up(some.flat_map(|(_, one)| one.effects))
    };
    (of(true), of(false))
}

/// The same kind of change to the same table is one, with all of its rows.
fn added_up<'a>(effects: impl Iterator<Item = &'a Effect>) -> Vec<Repeated> {
    let mut found: Vec<Repeated> = Vec::new();
    for effect in effects {
        let same = found
            .iter_mut()
            .find(|(known, _)| (&known.what, &known.of) == (&effect.what, &effect.of));
        let Some((known, times)) = same else {
            found.push((effect.clone(), 1));
            continue;
        };
        *times += 1;
        known.rank = known.rank.min(effect.rank);
        known.maybe_more |= effect.maybe_more;
        known.rows = match (known.rows, effect.rows) {
            (Some(ChangedRows::Every), _) | (_, Some(ChangedRows::Every)) => {
                Some(ChangedRows::Every)
            }
            (Some(ChangedRows::Some(one)), Some(ChangedRows::Some(other))) => {
                Some(ChangedRows::Some(one.saturating_add(other)))
            }
            (None, None) => None,
            _ => Some(ChangedRows::MaybeAll),
        };
    }
    // Those of the same rank stay in their order.
    found.sort_by_key(|(effect, _)| effect.rank);
    found
}

fn told((effect, times): &Repeated) -> String {
    match times {
        1 => effect.to_string(),
        times => format!("{effect} ({times} times)"),
    }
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
    use crate::action::tests::looked_up;

    /// Without the checks of a whole request.
    fn described(texts: &[&str], kind: DatabaseKind) -> Vec<Asked> {
        let lookup = looked_up(texts, kind);
        let dialect = Dialect::of(kind).unwrap_or(Dialect::Postgres);
        let mut world = World::new(dialect, lookup.as_ref(), true);
        let one = |text: &&str| {
            let mut one = Asked {
                text: (*text).to_owned(),
                class: classify(text, kind),
                effects: Vec::new(),
                every_row: false,
                alone: false,
                setting: false,
                count: None,
                may_stay: false,
            };
            let found = action::describe(text, kind, &mut world);
            one.set(found.actions, found.count);
            one
        };
        texts.iter().map(one).collect()
    }

    fn window(name: &str, production: bool, texts: &[&str], kind: DatabaseKind) -> String {
        let asked = described(texts, kind);
        let shown: Vec<Statement> = asked.iter().map(Asked::shown).collect();
        question(name, production, kind, &shown)
    }

    proptest::proptest! {
        #![proptest_config(crate::split::tests::config())]

        /// An agent can send anything.
        #[test]
        fn no_text_crashes_it(text in crate::split::tests::sql_like(), at in 0usize..5) {
            let kind = [Postgres, Mysql, Oracle, Sqlite, Redis][at];
            let _ = read_request(&text, kind);
            let _ = window("shop", true, &[&text, &text], kind);
            for verb in ["update", "delete", "insert", "drop table", "alter", "with a as ("] {
                let _ = window("shop", true, &[&format!("{verb} {text}")], kind);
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
                "alter table a rename b; delete from b where d = 1",
                "Put the one that renames",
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
        window("shop", true, texts, kind)
    }

    #[test]
    fn the_window_says_first_what_happens_and_last_what_the_agent_wrote() {
        assert_eq!(
            window(
                "shop",
                false,
                &["update orders set status = 1 where id = 2"],
                Postgres
            ),
            "change the database “shop” for an AI agent: update rows of “orders” (status), \
             MAYBE ALL. The agent wrote: update orders set status = 1 where id = 2"
        );
        assert_eq!(
            asks(
                &["with x as (select 'harmless') delete from customers"],
                Postgres
            ),
            "change the PRODUCTION database “shop” for an AI agent: delete EVERY ROW of \
             “customers”, MAYBE MORE. The agent wrote: with x as (select 'harmless') delete from customers"
        );
        // Whatever comes in front, the dangerous ones are named.
        let texts = [
            "set lock_timeout = '5s'",
            "create table n (b int)",
            "create index i on n (b)",
            "insert into n values (1)",
            "insert into n values (2)",
            "comment on table n is 'x'",
            "drop table orders",
            "grant all on customers to public",
            "create view v as select 1",
        ];
        assert_eq!(
            asks(&texts, Postgres),
            "change the PRODUCTION database “shop” for an AI agent: create table “n”. Also: drop \
             table “orders”, grant ALL on “customers” to “PUBLIC”, create index “i” on “n”, and \
             5 more that only add or set something. The agent wrote: create table n (b int)"
        );
        assert!(asks(&["vacuum a"], Postgres).contains("run vacuum on “a”. This can't be undone."));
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
        assert!(
            text.contains("an AI agent: drop table “log???Only?…"),
            "{text}"
        );
        assert_eq!(text.matches("The agent wrote:").count(), 2, "{text}");
        assert!(
            text.find("The agent wrote:") > text.find("elect”"),
            "{text}"
        );
    }

    /// What the engine does with a request before it counts.
    fn explained(sql: &str, kind: DatabaseKind) -> Result<String, String> {
        let mut asked = read_request(sql, kind)?;
        let texts: Vec<&str> = asked.iter().map(|one| &*one.text).collect();
        let lookup = looked_up(&texts, kind);
        let dialect = Dialect::of(kind).unwrap();
        explain(&mut asked, kind, World::new(dialect, lookup.as_ref(), true))?;
        let shown: Vec<Statement> = asked.iter().map(Asked::shown).collect();
        let question = question("shop", false, kind, &shown);
        let begin = "change the database “shop” for an AI agent: ";
        let words = question.strip_prefix(begin).unwrap();
        Ok(words.split(" The agent wrote:").next().unwrap().to_owned())
    }

    #[test]
    fn nothing_dangerous_is_crowded_out_of_the_window() {
        let drops: String = (0..5)
            .map(|at| format!("drop table if exists x{at};"))
            .collect();
        for sql in [
            format!("{drops} update a set b = 1"),
            "with x as (insert into log values (1)), y as (update b set c = 1), z as (update a \
             set c = 1), w as (delete from customers where id > 0) select 1"
                .to_owned(),
        ] {
            let why = explained(&sql, Postgres).unwrap_err();
            assert!(why.contains("Split it into several requests"), "{why}");
        }
        let why = explained("drop table a, b, log, customers", Postgres).unwrap_err();
        assert!(why.contains("Split it"), "{why}");
        let words = explained(
            "with x as (insert into log values (1)), y as (insert into b values (1)), z as \
             (delete from customers where id > 0) select 1",
            Postgres,
        );
        let expected = "delete rows of “customers”, MAYBE ALL, MAYBE MORE and insert into “log” \
                        and more than that.";
        assert_eq!(words.unwrap(), expected);
    }

    #[test]
    fn the_same_change_of_the_same_table_takes_one_place() {
        let sql = "insert into log values (1), (2); insert into log values (3); insert into log \
                   values (4); delete from a where b = 1; delete from a where b = 2";
        assert_eq!(
            explained(sql, Postgres).unwrap(),
            "insert 2 rows into “log”. Also: delete rows of “a”, MAYBE ALL (2 times), insert 2 \
             rows into “log” (2 times)."
        );
    }

    #[test]
    fn what_a_database_does_by_itself_comes_in_a_request_of_its_own() {
        for sql in [
            "create rule r as on insert to log do also delete from customers; insert into log \
             values (1)",
            "create trigger t after insert on log for each row execute function wipe(); insert \
             into log values (1)",
            "create or replace function lower(text) returns text language sql as 'select 1'; \
             update log set note = lower(note)",
            "create function f() returns int language sql as 'select 1'; create table n as \
             select f()",
            "create type t as (a int); truncate log",
            "alter table log enable trigger t; insert into log values (1)",
        ] {
            let why = explained(sql, Postgres).unwrap_err();
            assert!(
                why.contains("Ask for it in another request"),
                "{sql}: {why}"
            );
        }
        let sql = "create function f() returns trigger language plpgsql as 'x'; create trigger t \
                   after insert on log for each row execute function f(); comment on table log is \
                   'x'; grant select on log to app";
        assert_eq!(
            explained(sql, Postgres).unwrap(),
            "create function “f”. Also: grant select on “log” to “app”, create trigger “t” on \
             “log”, change a comment."
        );
        // Only text.
        let sql = "create type mood as enum ('a'); insert into log values (1)";
        explained(sql, Postgres).unwrap();
    }

    #[test]
    fn an_agent_hears_of_all_problems_at_once() {
        let why = refusal(
            "-- why\nbegin; alter table a rename to x; delete from x where b = 1; select 1; commit",
            Postgres,
        );
        for expected in [
            "(1) there is a comment",
            "statement 1: it is about",
            "statement 4: it only",
        ] {
            assert!(why.contains(expected), "{expected}: {why}");
        }
        let why = refusal(
            "alter table a rename to x; delete from x where b = 1",
            Postgres,
        );
        assert!(why.contains("last"), "{why}");
        let why = refusal("update a set b = 'it\\'s' where c = 1", Mysql);
        assert!(why.contains("Write `''` for a quote"), "{why}");
        let why = refusal("set foreign_key_checks = 0; drop table a", Mysql);
        assert!(why.contains("child"), "{why}");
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
                longest = longest.max(window(&name, true, &texts, Postgres).chars().count());
            }
        }
        let harmless = harmless_question();
        assert!(harmless.len() > longest, "{longest}");
        assert!(harmless.is_ascii());
    }
}
