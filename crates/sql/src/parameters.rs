//! Parameters such as `:id`, `?` and `$1`: finds them in a statement, and puts values in their
//! place.
//!
//! The database gets the finished statement, which is also what the user sees. So a value is
//! written into the text, and has to stay one value there: at the end, the finished text is cut
//! into tokens again, and those around the values have to be the same as before.

use std::ops::Range;

use querent_core::DatabaseKind;

use crate::{
    Dialect,
    literal::quoted,
    token::{Kind, Lexer, Token, is_word_part},
};

/// Something in a statement that needs a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameter {
    /// As it is written where it stands first.
    pub name: String,
    /// It has a name, so the same one in another statement means the same. `?` and `$1` don't.
    pub shared: bool,
    /// It is all that stands in the brackets of an `in (...)`, so several values make sense.
    pub list: bool,
}

/// Where a value stands. Both are bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The number of the parameter, from 0.
    pub parameter: usize,
    /// In the finished text.
    pub at: Range<usize>,
    /// Of the parameter in the statement.
    pub source: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filled {
    /// Parameters without a value, or with one that can't be used, are still in it.
    pub text: String,
    /// In their order. One parameter can have several.
    pub places: Vec<Place>,
    /// What is wrong with a value, with the number of its parameter.
    pub problems: Vec<(usize, String)>,
    /// A value has a backslash, which is only right while the server reads two of them as one. A
    /// session of MySQL can have that turned off.
    pub needs_escapes: bool,
}

/// How a value is written at its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    Value,
    /// `:'name'` of psql, which is always a text.
    Text,
    /// `:"name"` of psql, the name of a table or column.
    Name,
}

struct Found {
    parameter: usize,
    at: Range<usize>,
    style: Style,
}

/// Behind these words a value comes, so a `?` there is none of the operators of PostgreSQL. Where
/// this list is too short, PostgreSQL complains about the `?`, and nothing is taken for something
/// that it isn't.
const BEFORE_A_VALUE: &str = "all and any between by case distinct else escape from having ilike in \
    is like limit not offset on or returning select similar some symmetric then to using when \
    where";

/// With these, a parenthesis behind doesn't make a call: `not (a) = b`.
const NO_CALLS: &str = "all any binary case distinct interval not prior select some";

/// Behind a negative number, these signs would take the number without its sign: `-5::text`.
const TIGHT: &[u8] = b":*^/%[.|&!~@#";

/// The parameters of a statement, each once. Redis has none: a `?` belongs to a pattern and a
/// `:` to the name of a key.
pub fn parameters(statement: &str, kind: DatabaseKind) -> Vec<Parameter> {
    Dialect::of(kind).map_or_else(Vec::new, |dialect| find(statement, dialect).0)
}

/// Writes values into a statement. `values` are texts as somebody types them, in the order of
/// [`parameters`]:
///
/// - `42`, `-1.5`, `null`, `true` and `false` stay as they are. `007` is a text.
/// - `=now()` is an expression, of which everything but the `=` goes into the statement.
/// - `'42'` is a text, and so is everything else.
pub fn fill(statement: &str, kind: DatabaseKind, values: &[Option<&str>]) -> Filled {
    let mut filled = Filled {
        text: String::with_capacity(statement.len()),
        places: Vec::new(),
        problems: Vec::new(),
        needs_escapes: false,
    };
    let Some(dialect) = Dialect::of(kind) else {
        filled.text.push_str(statement);
        return filled;
    };
    let mut behind = 0;
    for found in find(statement, dialect).1 {
        filled.text.push_str(&statement[behind..found.at.start]);
        behind = found.at.end;
        let source = &statement[found.at.clone()];
        let value = values
            .get(found.parameter)
            .copied()
            .flatten()
            .map(|typed| written(typed, found.style, dialect));
        let mut text = match value {
            None => source.to_owned(),
            Some(Ok(text)) => text,
            Some(Err(problem)) => {
                if !filled.problems.iter().any(|(at, _)| *at == found.parameter) {
                    filled.problems.push((found.parameter, problem));
                }
                source.to_owned()
            }
        };
        let is_filled = text != source;
        let before = filled.text.bytes().last();
        let is_negative = is_filled && text.starts_with('-');
        let next = statement[behind..].trim_start().bytes().next();
        if is_negative && (before == Some(b'-') || next.is_some_and(|byte| TIGHT.contains(&byte))) {
            // Two of them begin a comment.
            text = format!("({text})");
        }
        filled.needs_escapes |= is_filled && dialect == Dialect::Mysql && text.contains('\\');
        // `in?` and `?and`: the next letters would belong to the value.
        let sticks = |byte: u8| is_word_part(byte, dialect) || b"'\"`@.&".contains(&byte);
        // `*` and `-` together can be another operator.
        let joins = is_negative && before.is_some_and(|byte| b"+*/<>=~!#%^|".contains(&byte));
        if is_filled && (joins || before.is_some_and(sticks)) {
            filled.text.push(' ');
        }
        let start = filled.text.len();
        filled.text.push_str(&text);
        filled.places.push(Place {
            parameter: found.parameter,
            at: start..filled.text.len(),
            source: found.at.clone(),
        });
        if is_filled
            && statement
                .as_bytes()
                .get(behind)
                .copied()
                .is_some_and(sticks)
        {
            filled.text.push(' ');
        }
    }
    filled.text.push_str(&statement[behind..]);
    if let Some(parameter) = misfit(statement, &filled, dialect) {
        filled.problems.push((
            parameter,
            "in this place, the database would not read this as one value".to_owned(),
        ));
    }
    filled
}

/// The first value that has changed how the text around it is read.
fn misfit(statement: &str, filled: &Filled, dialect: Dialect) -> Option<usize> {
    let tokens = |text: &str, from: Range<usize>| -> Vec<(Kind, String)> {
        let mut lexer = Lexer::new(&text[..from.end], from.start, dialect);
        std::iter::from_fn(|| lexer.next())
            .map(|token| (token.kind, text[token.start..token.end].to_owned()))
            .collect()
    };
    if dialect == Dialect::Mysql
        && let Some(parameter) = merged(filled)
    {
        return Some(parameter);
    }
    let mut lexer = Lexer::new(statement, 0, dialect);
    let mut places = filled.places.iter().peekable();
    let mut found = tokens(&filled.text, 0..filled.text.len()).into_iter();
    let mut last = 0;
    while let Some(token) = lexer.next() {
        let expected = match places.next_if(|place| place.source.start == token.start) {
            Some(place) => {
                last = place.parameter;
                lexer.pos = place.source.end;
                tokens(&filled.text, place.at.clone())
            }
            None => vec![(token.kind, statement[token.start..token.end].to_owned())],
        };
        for token in expected {
            if found.next() != Some(token) {
                return Some(last);
            }
        }
    }
    found.next().map(|_| last)
}

/// The first value that MySQL would read as one text with its neighbor: `'a' 'b'` is `ab` there.
fn merged(filled: &Filled) -> Option<usize> {
    let mut lexer = Lexer::new(&filled.text, 0, Dialect::Mysql);
    let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
        .filter(|token| !token.is_comment())
        .collect();
    let value = |token: &Token| {
        let is_in = |place: &&Place| place.at.start <= token.start && token.end <= place.at.end;
        filled.places.iter().find(is_in)
    };
    // What the server runs in a comment can begin with a text.
    let is_text = |token: &Token| matches!(token.kind, Kind::String | Kind::Executable);
    tokens
        .windows(2)
        .filter(|two| is_text(&two[0]) && is_text(&two[1]))
        .find_map(|two| match (value(&two[0]), value(&two[1])) {
            // Two texts in one expression are the wish of whoever has typed it.
            (Some(one), Some(other)) if one == other => None,
            (one, other) => one.or(other).map(|place| place.parameter),
        })
}

/// What an open bracket is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    Paren,
    /// `json_object(`, where `:` stands between a key and its value.
    Json,
    /// `array[`
    List,
    /// `a[`, where `:` stands between two bounds.
    Subscript,
}

fn find(statement: &str, dialect: Dialect) -> (Vec<Parameter>, Vec<Found>) {
    let (mut parameters, mut all) = (Vec::<Parameter>::new(), Vec::new());
    if !statement.contains([':', '?', '$', '@']) {
        return (parameters, all);
    }
    let mut lexer = Lexer::new(statement, 0, dialect);
    let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
        .filter(|token| !token.is_comment())
        .collect();
    let text = |at: usize| &statement[tokens[at].start..tokens[at].end];
    let is_word = |at: usize, wanted: &str| {
        tokens[at].kind == Kind::Word && text(at).eq_ignore_ascii_case(wanted)
    };
    let begins_with = |words: &[&str]| !tokens.is_empty() && words.iter().any(|w| is_word(0, w));
    let head = tokens.len().min(8);
    let makes = |wanted: &[&str]| {
        begins_with(&["create"]) && (1..head).any(|at| wanted.iter().any(|w| is_word(at, w)))
    };
    // `:new.id` and `:old.id`, which can have other names too.
    let is_trigger = dialect == Dialect::Oracle && makes(&["trigger"]);
    // The label of a loop, also with a space in front of the colon.
    let is_label = |at: usize| {
        dialect == Dialect::Mysql
            && ["begin", "loop", "repeat", "while"]
                .iter()
                .any(|word| text(at)[1..].eq_ignore_ascii_case(word))
    };
    // `$1` is an argument there.
    let has_arguments = dialect == Dialect::Postgres
        && (makes(&["function", "procedure"]) || begins_with(&["prepare"]));
    let mut open = Vec::new();
    let mut skip = None;
    for (at, token) in tokens.iter().enumerate() {
        if skip == Some(at) {
            continue;
        }
        let before = at.checked_sub(1);
        let touches_next = tokens
            .get(at + 1)
            .is_some_and(|next| next.start == token.end);
        let follows = |symbol: u8| before.is_some_and(|at| tokens[at].is(symbol));
        let follows_word = |wanted: &str| before.is_some_and(|at| is_word(at, wanted));
        match token.kind {
            Kind::Symbol(b'(') => open.push(
                if follows_word("json_object") || follows_word("json_objectagg") {
                    Open::Json
                } else {
                    Open::Paren
                },
            ),
            Kind::Symbol(b'[') => {
                let inner = open.last() == Some(&Open::List) && (follows(b'[') || follows(b','));
                open.push(if inner || follows_word("array") {
                    Open::List
                } else {
                    Open::Subscript
                });
            }
            Kind::Symbol(b')' | b']') => {
                open.pop();
            }
            _ => {}
        }
        // A value can't stand directly behind another one.
        let follows_value = before.is_some_and(|at| {
            let kind = tokens[at].kind;
            matches!(
                kind,
                Kind::String | Kind::Quoted | Kind::Number | Kind::Param
            ) || matches!(kind, Kind::Symbol(b')' | b']'))
        });
        let follows_name = before.is_some_and(|at| tokens[at].kind == Kind::Word);
        let mut written = text(at);
        let is_one = match (written.as_bytes()[0], token.kind) {
            (b':', Kind::Param) => {
                let is_separator = match open.last() {
                    Some(Open::Subscript) => follows_name || follows(b'['),
                    Some(Open::Json) => follows_name && !follows_word("value"),
                    _ => false,
                };
                let is_label = follows_name && is_label(at);
                token.closed && !is_trigger && !follows_value && !is_separator && !is_label
            }
            // `limit:n`: a colon behind a letter is none for the lexer.
            (b':', Kind::Symbol(_)) if touches_next && tokens[at + 1].kind == Kind::Word => {
                let is_one = !is_trigger
                    && before.is_some_and(|before| {
                        tokens[before].kind == Kind::Word
                            && !open.contains(&Open::Subscript)
                            && !open.contains(&Open::Json)
                            && !(before > 0 && tokens[before - 1].is(b'.'))
                            && is_before_a_value(text(before))
                    });
                if is_one {
                    written = &statement[token.start..tokens[at + 1].end];
                    skip = Some(at + 1);
                }
                is_one
            }
            (b'$', Kind::Param) => match dialect {
                Dialect::Postgres => !has_arguments,
                Dialect::Sqlite => true,
                _ => false,
            },
            (b'@', Kind::Param) => dialect == Dialect::Sqlite,
            (b'?', Kind::Param) => true,
            (b'?', Kind::Symbol(_)) => {
                dialect == Dialect::Postgres
                    && !follows_value
                    && !follows(b'.')
                    && !is_operator(statement, token.start)
                    && before.is_none_or(|before| {
                        let is_column = before > 0 && tokens[before - 1].is(b'.');
                        tokens[before].kind != Kind::Word
                            || !is_column && is_before_a_value(text(before))
                    })
            }
            _ => false,
        };
        if !is_one {
            continue;
        }
        if written == "?" && touches_next {
            // `?1`, as JPA has it.
            let next = &tokens[at + 1];
            let digits = &statement[next.start..next.end];
            if next.kind == Kind::Number && digits.bytes().all(|byte| byte.is_ascii_digit()) {
                written = &statement[token.start..next.end];
                skip = Some(at + 1);
            }
        }
        let (name, style) = match written.as_bytes() {
            [b':', b'\'', ..] => (format!(":{}", written[1..].trim_matches('\'')), Style::Text),
            [b':', b'"', ..] => (format!(":{}", written[1..].trim_matches('"')), Style::Name),
            _ => (written.to_owned(), Style::Value),
        };
        let same = |known: &Parameter| match dialect {
            _ if name == "?" => false,
            Dialect::Oracle => known.name.eq_ignore_ascii_case(&name),
            _ => known.name == name,
        };
        let parameter = parameters.iter().position(same).unwrap_or_else(|| {
            let is_numbered = name[1..].bytes().all(|byte| byte.is_ascii_digit());
            let behind = tokens.get(skip.unwrap_or(at) + 1);
            let is_alone = follows(b'(') && behind.is_some_and(|token| token.is(b')'));
            parameters.push(Parameter {
                name: name.clone(),
                shared: !is_numbered,
                list: is_alone && at > 1 && is_word(at - 2, "in"),
            });
            parameters.len() - 1
        });
        all.push(Found {
            parameter,
            at: token.start..token.start + written.len(),
            style,
        });
    }
    (parameters, all)
}

fn is_before_a_value(word: &str) -> bool {
    BEFORE_A_VALUE
        .split_whitespace()
        .any(|known| known.eq_ignore_ascii_case(word))
}

/// Whether the `?` at this place is a part of `?|`, `?&` or `@?`, or of the `??` that JDBC has for
/// the operator.
fn is_operator(statement: &str, at: usize) -> bool {
    let (before, behind) = (&statement[..at], &statement[at + 1..]);
    before.ends_with(['@', '?'])
        || behind.starts_with(['&', '?'])
        // `?||'%'` puts two texts together.
        || behind.starts_with('|') && !behind.starts_with("||")
        // `?- line`, which asks whether it is horizontal, and `?-|`.
        || behind.starts_with("-|")
        || behind.starts_with("- ")
}

/// `42` or `-1.50`. Digits with a zero in front are the number of a house, a phone or a part, and
/// lose it as a number.
fn is_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    let all = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    all(whole) && all(fraction) && (whole == "0" || !whole.starts_with('0'))
}

/// The content of `'...'`, if that is one text as a whole.
fn unquoted(typed: &str) -> Option<String> {
    let inside = typed.strip_prefix('\'')?.strip_suffix('\'')?;
    let has_quote = inside.replace("''", "").contains('\'');
    (!has_quote).then(|| inside.replace("''", "'"))
}

fn written(typed: &str, style: Style, dialect: Dialect) -> Result<String, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("write a value, '' for an empty text, or null".to_owned());
    } else if typed.contains('\0') {
        return Err("it has a character with the number 0".to_owned());
    } else if let Some(expression) = typed.strip_prefix('=') {
        return match style {
            Style::Name => Err("a name is needed here, not an expression".to_owned()),
            _ => expression_as_value(expression.trim(), dialect),
        };
    }
    let is = |wanted: &str| typed.eq_ignore_ascii_case(wanted);
    let text = unquoted(typed);
    Ok(match style {
        Style::Name => dialect.quoted(text.as_deref().unwrap_or(typed)),
        _ if is("null") => typed.to_owned(),
        Style::Value if is_number(typed) || is("true") || is("false") => typed.to_owned(),
        _ => quoted(text.as_deref().unwrap_or(typed), dialect),
    })
}

/// Checks an expression, or several with commas for `in (...)`, and puts parentheses around what
/// could mix with the text around it: `1 or true` behind `id =`.
fn expression_as_value(text: &str, dialect: Dialect) -> Result<String, String> {
    let mut lexer = Lexer::new(text, 0, dialect);
    let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next()).collect();
    if tokens.is_empty() {
        return Err("write an expression behind the `=`, such as `=now()`".to_owned());
    }
    let mut open = Vec::new();
    let (mut parts, mut start) = (Vec::new(), 0);
    for (at, token) in tokens.iter().enumerate() {
        if token.is_comment() || token.kind == Kind::Executable {
            return Err("a comment can't be a part of a value".to_owned());
        } else if !token.closed {
            return Err("a quote has no end".to_owned());
        }
        match token.kind {
            Kind::Symbol(b';') => return Err("a value can't have a `;`".to_owned()),
            Kind::Symbol(symbol @ (b'(' | b'[')) => open.push(symbol),
            Kind::Symbol(symbol @ (b')' | b']')) => {
                let partner = if symbol == b')' { b'(' } else { b'[' };
                if open.pop() != Some(partner) {
                    return Err("its parentheses don't match".to_owned());
                }
            }
            Kind::Symbol(b',') if open.is_empty() => {
                parts.push(&tokens[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&tokens[start..]);
    if !open.is_empty() {
        return Err("its parentheses don't match".to_owned());
    } else if parts.iter().any(|part| part.is_empty()) {
        return Err("a value is missing next to a comma".to_owned());
    } else if !find(text, dialect).1.is_empty() {
        return Err("an expression can't have parameters of its own".to_owned());
    }
    let parts: Vec<String> = parts
        .into_iter()
        .map(|part| {
            let written = &text[part[0].start..part[part.len() - 1].end];
            if stands_alone(part, text) {
                written.to_owned()
            } else {
                format!("({written})")
            }
        })
        .collect();
    Ok(parts.join(", "))
}

/// A single token, a name with dots, a call, or something in parentheses.
fn stands_alone(tokens: &[Token], text: &str) -> bool {
    let written = |token: &Token| &text[token.start..token.end];
    let is_name = |token: &Token| matches!(token.kind, Kind::Word | Kind::Quoted);
    if let [token] = tokens {
        return !matches!(token.kind, Kind::Symbol(_));
    }
    let mut name = 0;
    while tokens.get(name).is_some_and(is_name) {
        name += 1;
        if !tokens.get(name).is_some_and(|token| token.is(b'.')) {
            break;
        }
        name += 1;
    }
    let rest = &tokens[name..];
    let Some(first) = rest.first() else {
        return true;
    };
    let mut depth = 0_usize;
    let end = rest.iter().position(|token| {
        depth += usize::from(token.is(b'('));
        depth -= usize::from(token.is(b')') && depth > 0);
        depth == 0
    });
    let is_call = name != 1
        || !NO_CALLS
            .split_whitespace()
            .any(|word| word.eq_ignore_ascii_case(written(&tokens[0])));
    is_call && first.is(b'(') && end == Some(rest.len() - 1)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use querent_core::DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite};

    use super::*;

    fn names(statement: &str, kind: DatabaseKind) -> Vec<String> {
        let found = parameters(statement, kind).into_iter();
        found.map(|parameter| parameter.name).collect()
    }

    #[test]
    fn parameters_are_found_where_a_value_belongs() {
        for (kind, statement, expected) in [
            (
                Postgres,
                "select * from t where a = :a and b=:b or c = :a",
                ":a :b",
            ),
            (Postgres, "select $1, $2, $1", "$1 $2"),
            (
                Postgres,
                "select * from t where a = ? and b like ?||'%' limit ?",
                "? ? ?",
            ),
            (
                Postgres,
                "insert into t values (?, ?::int, :c::text)",
                "? ? :c",
            ),
            (Postgres, "select :'a', :\"b\"", ":a :b"),
            (Postgres, "select array[:a, :b], a[x + :c]", ":a :b :c"),
            (Postgres, "select date :day", ":day"),
            (
                Postgres,
                "select json_object('a': :v, 'b' value :w)",
                ":v :w",
            ),
            (Mysql, "select * from t where a = ? and b = :b", "? :b"),
            (Mysql, "select ? from t limit ?", "? ?"),
            (
                Oracle,
                "select * from t where a = :id and b = :ID and c = :1",
                ":id :1",
            ),
            (Oracle, "begin x := :a; p(:b); end;", ":a :b"),
            (Sqlite, "select ?, ?2, :a, @a, $a, ?2", "? ?2 :a @a $a"),
            (Postgres, "select ?1, ?2, ?1", "?1 ?2"),
            (
                Postgres,
                "select b.c like:a and x in:ids limit:n",
                ":a :ids :n",
            ),
            (Postgres, "select ?-1, ? - 1", "? ?"),
        ] {
            assert_eq!(
                names(statement, kind).join(" "),
                expected,
                "{kind}: {statement}"
            );
        }
        let shared = |statement| parameters(statement, Postgres)[0].shared;
        assert!(shared("select :a"));
        assert!(!shared("select $1") && !shared("select ?") && !shared("select :1"));
    }

    #[test]
    fn what_only_looks_like_a_parameter_is_none() {
        for (kind, statement) in [
            (Postgres, "select ':a ? $1', \":b\", $$ :c ? $$ -- :d ?"),
            (Postgres, "/* :a ? $1 */ select a::int, a :: int, a ::int"),
            (
                Postgres,
                "select doc ? 'a', doc ?| array['a'], doc ?& array['a']",
            ),
            (
                Postgres,
                "select t.doc ? 'a' and \"doc\" ? 'b' and (doc) ? 'c' from t",
            ),
            (
                Postgres,
                "select doc->'a' ? 'b', x.like ? 'c', '{}'::jsonb ? 'a'",
            ),
            (Postgres, "select doc @? '$.a', doc ?? 'a', $a1$ $1 $a1$"),
            (
                Postgres,
                "select a[1:2], a[:2], a[1:], a[x:y], a[1 :y], a[:y], a[x :y]",
            ),
            (Postgres, "select json_object('a' :v, k :w, 'b':x)"),
            (Postgres, "create function f(int) returns int return $1 + 1"),
            (Postgres, "prepare p as select $1"),
            (Postgres, "select '{}' operator(pg_catalog.?) 'a'"),
            (Postgres, "select ?- l1, ?-| l2, values ? 'a' from t"),
            (
                Postgres,
                "select json_objectagg(k :v), a[limit:n], t.limit:n",
            ),
            (Mysql, "l :loop set x = 1; end loop"),
            (Mysql, "again:loop set @a := 1, x := 2; end loop"),
            (Mysql, "select @a, @@global.b, '?', `?`, \":a\" # ?"),
            (Mysql, "select 1 /*! + :a */"),
            (Oracle, "begin x := 1; y:=2; end;"),
            (
                Oracle,
                "create or replace trigger t before insert on a referencing new as n for each row \
                 begin :new.id := :old.id + :n.x; end;",
            ),
            (Oracle, "select q'[:a]', '12:30' from dual"),
            (Sqlite, "select [:a], '@b'"),
            (Redis, "get user:1"),
            (Redis, "keys user:?:$1"),
            (Postgres, ""),
        ] {
            assert_eq!(names(statement, kind), [""; 0], "{kind}: {statement}");
        }
    }

    fn one(typed: &str, kind: DatabaseKind) -> Result<String, String> {
        let filled = fill("select * from t where a = :a", kind, &[Some(typed)]);
        match filled.problems.first() {
            Some((_, problem)) => Err(problem.clone()),
            None => Ok(filled.text["select * from t where a = ".len()..].to_owned()),
        }
    }

    #[test]
    fn a_value_is_written_as_what_it_looks_like() {
        for (typed, expected) in [
            ("42", "42"),
            (" -1.50 ", "-1.50"),
            ("0.5", "0.5"),
            ("007", "'007'"),
            ("1e5", "'1e5'"),
            ("1 or 1=1", "'1 or 1=1'"),
            ("null", "null"),
            ("TRUE", "TRUE"),
            ("open", "'open'"),
            ("O'Brien", "'O''Brien'"),
            ("'42'", "'42'"),
            ("'O''Brien'", "'O''Brien'"),
            ("''", "''"),
            ("'null'", "'null'"),
            ("'=a'", "'=a'"),
            ("' a '", "' a '"),
            ("'a' or 'b'", "'''a'' or ''b'''"),
            ("'", "''''"),
            ("a\nb", "'a\nb'"),
            ("=now()", "now()"),
            ("= current_date", "current_date"),
            ("=t.b", "t.b"),
            ("=a.f(1, (2))", "a.f(1, (2))"),
            ("=1 or true", "(1 or true)"),
            ("=not (x)", "(not (x))"),
            ("=exists (select 1)", "exists (select 1)"),
            ("=(1) + (2)", "((1) + (2))"),
            ("=(select 1)", "(select 1)"),
            ("=1, 2, a + 1", "1, 2, (a + 1)"),
            ("='a;b'", "'a;b'"),
        ] {
            assert_eq!(one(typed, Postgres).as_deref(), Ok(expected), "{typed}");
        }
        let attack = r"a\' or 1=1 -- ";
        assert_eq!(one(attack, Postgres).unwrap(), r"E'a\\'' or 1=1 --'");
        assert_eq!(one(attack, Mysql).unwrap(), r"'a\\'' or 1=1 --'");
        assert_eq!(one(r"a\b", Oracle).unwrap(), r"'a\b'");
        assert_eq!(one("=@x", Mysql).unwrap(), "@x");
        for typed in [
            "",
            "  ",
            "=",
            "=1; drop table t",
            "=1 -- a",
            "=1 /* a */",
            "=1)",
            "=(1",
            "=f(]",
            "='a",
            "=1,",
            "=:b",
            "=$1",
            "a\0b",
        ] {
            assert!(one(typed, Postgres).is_err(), "{typed}");
        }
        assert!(one("=1 # a", Mysql).is_err());
        assert!(one("=/*! 1 */", Mysql).is_err());
        assert!(one("=?", Mysql).is_err());
    }

    #[test]
    fn a_value_stays_apart_from_what_is_around_it() {
        let filled = |statement, kind, value| fill(statement, kind, &[Some(value)]).text;
        assert_eq!(filled("select 1-:a", Postgres, "-5"), "select 1-(-5)");
        assert_eq!(filled("select 1 - :a", Postgres, "-5"), "select 1 - -5");
        assert_eq!(
            filled("select 1 in?and 2", Mysql, "5"),
            "select 1 in 5 and 2"
        );
        assert_eq!(filled("select :a::int", Postgres, "5"), "select 5::int");
        assert_eq!(
            filled("select :a::text", Postgres, "-5"),
            "select (-5)::text"
        );
        assert_eq!(filled("select :a ** 2", Oracle, "-5"), "select (-5) ** 2");
        assert_eq!(filled("select 2^:a, 1", Postgres, "-5"), "select 2^ -5, 1");
        assert_eq!(
            filled("select x=:a or y", Postgres, "-5"),
            "select x= -5 or y"
        );
        assert_eq!(filled("select :'a'", Postgres, "5"), "select '5'");
        assert_eq!(filled("select :\"a\"", Postgres, "5"), "select \"5\"");
        assert_eq!(filled("select :'a'", Postgres, "null"), "select null");
        // Two texts in two lines are one for PostgreSQL.
        let merged = fill("select :a\n'b'", Postgres, &[Some("c")]);
        assert_eq!(merged.problems.len(), 1, "{merged:?}");
        // For MySQL also two in one line, and what it runs in a comment.
        for statement in [
            "select :a 'City'",
            "select 'City' /* a */ ?",
            "select ? ?",
            "select :a /*! 'City' */",
        ] {
            let values = [Some("c"), Some("d")];
            let merged = fill(statement, Mysql, &values);
            assert_eq!(merged.problems.len(), 1, "{statement}: {merged:?}");
        }
        assert!(
            fill("select :a, 'b'", Mysql, &[Some("c")])
                .problems
                .is_empty()
        );
    }

    #[test]
    fn a_backslash_needs_the_usual_setting_of_mysql() {
        let needs = |kind, value| fill("select :a", kind, &[Some(value)]).needs_escapes;
        assert!(needs(Mysql, "C:\\dir"));
        assert!(!needs(Mysql, "dir"));
        assert!(!needs(Postgres, "C:\\dir"));
    }

    #[test]
    fn a_list_is_what_stands_alone_in_the_brackets_of_in() {
        let list = |statement| parameters(statement, Postgres)[0].list;
        assert!(list("select a in (:ids)"));
        assert!(!list("select a in (:one, 2)"));
        assert!(!list("select f(:one)"));
    }

    #[test]
    fn places_lead_from_the_finished_statement_back_to_the_parameters() {
        let statement = "select :a, :b, :a, :c";
        let filled = fill(statement, Postgres, &[Some("one"), None, Some("=(")]);
        assert_eq!(filled.text, "select 'one', :b, 'one', :c");
        assert_eq!(filled.problems.len(), 1);
        assert_eq!(filled.problems[0].0, 2);
        let places: Vec<_> = filled
            .places
            .iter()
            .map(|place| {
                (
                    place.parameter,
                    &filled.text[place.at.clone()],
                    &statement[place.source.clone()],
                )
            })
            .collect();
        let (a, b, c) = ((0, "'one'", ":a"), (1, ":b", ":b"), (2, ":c", ":c"));
        assert_eq!(places, [a, b, a, c]);
    }

    fn pieces() -> impl Strategy<Value = String> {
        let parts = "select where in like :a :b :'c' :\"d\" ? $1 $2 @e 'x' \"y\" $$ $t$ ( ) [ ] , ; = \
             - / * | & : . 1 e N -- /* */ # ` ' \" \\ ä \n";
        let parts: Vec<&str> = parts.split(' ').filter(|part| !part.is_empty()).collect();
        let part = (prop::sample::select(parts), any::<bool>());
        prop::collection::vec(part, 0..16).prop_map(|parts| {
            let spaced =
                |(part, space): (&str, bool)| format!("{part}{}", if space { " " } else { "" });
            parts.into_iter().map(spaced).collect()
        })
    }

    /// The texts of all tokens that aren't inside of one of the places.
    fn tokens(text: &str, dialect: Dialect, places: &[Range<usize>]) -> Vec<String> {
        let mut lexer = Lexer::new(text, 0, dialect);
        std::iter::from_fn(|| lexer.next())
            .filter(|token| {
                let is_in = |at: &Range<usize>| at.start <= token.start && token.end <= at.end;
                !places.iter().any(is_in)
            })
            .map(|token| text[token.start..token.end].to_owned())
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

        /// The promise of this module: whatever is typed, unless it begins with `=`, is one value.
        #[test]
        fn a_value_never_becomes_more_than_one(
            statement in pieces(),
            typed in pieces(),
            number in 0..4_usize,
        ) {
            let kind = [Postgres, Oracle, Mysql, Sqlite][number];
            let dialect = Dialect::of(kind).unwrap();
            let count = parameters(&statement, kind).len();
            let filled = fill(&statement, kind, &vec![Some(typed.as_str()); count]);
            if count == 0 || !filled.problems.is_empty() {
                return Ok(());
            }
            if !typed.trim().starts_with('=') {
                for place in &filled.places {
                    let value = &filled.text[place.at.clone()];
                    let inner = value.strip_prefix('(').and_then(|v| v.strip_suffix(')'));
                    let found = tokens(inner.unwrap_or(value), dialect, &[]);
                    let is_one = found.len() == 1 || found.len() == 2 && found[0] == "-";
                    prop_assert!(is_one, "{value} in {}", filled.text);
                }
            }
            // Around the values nothing has changed.
            let at: Vec<_> = filled.places.iter().map(|place| place.at.clone()).collect();
            let source: Vec<_> = filled.places.iter().map(|place| place.source.clone()).collect();
            prop_assert_eq!(
                tokens(&filled.text, dialect, &at),
                tokens(&statement, dialect, &source)
            );
        }
    }
}
