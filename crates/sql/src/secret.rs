//! Recognizes statements that hold a password, so that nobody writes them into a history.
//!
//! A wrong yes costs an entry that somebody would have liked to find again. A wrong no leaves a
//! password in a file. So whatever looks like one counts.

use querent_core::DatabaseKind;

use crate::{
    Dialect,
    token::{Kind, Lexer, Token},
    unlimited::without_disguise,
};

/// What the names of columns, options and variables with a password contain.
const NAMES: [&str; 7] = [
    "password",
    "passwd",
    "passphrase",
    "passwort",
    "pwd",
    "secret",
    "api_key",
];

/// A statement without any of these holds nothing that is looked for here.
const TRACES: [&str; 12] = [
    "pass",
    "pwd",
    "secret",
    "api_key",
    "identified",
    "crypt",
    "://",
    "key",
    "auth",
    "acl",
    "credential",
    "sentinel",
];

/// Functions that get a password or a key as an argument.
const FUNCTIONS: [&str; 6] = [
    "crypt",
    "pgp_sym_encrypt",
    "pgp_sym_decrypt",
    "aes_encrypt",
    "aes_decrypt",
    "create_credential",
];

/// Whether a statement holds a password, as `create role ... password` and `identified by` do, or
/// a text such as `host=db password=x`. Looks into texts and comments too, because a statement can
/// be the text of another one.
pub fn holds_password(statement: &str, kind: DatabaseKind) -> bool {
    let lower = statement.to_lowercase();
    if !TRACES.iter().any(|trace| lower.contains(trace)) {
        return false;
    }
    match Dialect::of(kind) {
        Some(dialect) => in_sql(&without_disguise(statement, dialect), dialect, 0),
        None => in_redis(&lower),
    }
}

fn is_name(word: &str) -> bool {
    NAMES.iter().any(|name| word.contains(name))
}

fn in_sql(statement: &str, dialect: Dialect, depth: usize) -> bool {
    let mut lexer = Lexer::new(statement, 0, dialect);
    let (comments, tokens): (Vec<Token>, Vec<Token>) =
        std::iter::from_fn(|| lexer.next()).partition(Token::is_comment);
    let text = |token: &Token| &statement[token.start..token.end];
    if comments.iter().any(|comment| in_text(text(comment))) {
        return true;
    }
    // In lower case, and nothing for everything else.
    let words: Vec<String> = tokens
        .iter()
        .map(|token| match token.kind {
            Kind::Word | Kind::Quoted | Kind::Param => text(token).to_lowercase(),
            _ => String::new(),
        })
        .collect();
    let is_text = |at: usize| {
        let content = |token: &Token| text(token).trim_matches(|c| c == '\'' || c == '"').len();
        tokens
            .get(at)
            .is_some_and(|token| token.kind == Kind::String && content(token) > 0)
    };
    let text_follows = |at: usize| (at + 1..tokens.len()).any(is_text);
    let word = |at: usize| words.get(at).map_or("", String::as_str);
    let first = word(0);
    let changes_rows = ["insert", "replace", "update", "merge", "with"].contains(&first);
    // These only name a column so, unless the text is right behind it.
    let is_about_tables = words.iter().take(8).any(|word| {
        [
            "table",
            "view",
            "index",
            "type",
            "trigger",
            "function",
            "procedure",
            "package",
            "policy",
        ]
        .contains(&word.as_str())
    });
    let sets_up =
        ["create", "alter", "set", "change", "start"].contains(&first) && !is_about_tables;
    for at in 0..tokens.len() {
        let known = word(at);
        let has_key = match known {
            // `identified externally` has none.
            "identified" => {
                (at + 1..tokens.len()).any(|at| ["by", "as", "using", "values"].contains(&word(at)))
            }
            _ if at == 1 && first == "pragma" => {
                ["key", "rekey", "hexkey", "hexrekey", "textkey", "textrekey"].contains(&known)
            }
            "key" => first == "attach",
            _ if FUNCTIONS.contains(&known) => text_follows(at),
            _ if is_name(known) => {
                let mut next = at + 1;
                while tokens
                    .get(next)
                    .is_some_and(|token| b"=:><(!".iter().any(|symbol| token.is(*symbol)))
                {
                    next += 1;
                }
                is_text(next) || (changes_rows || sets_up) && text_follows(at)
            }
            _ => false,
        };
        if has_key {
            return true;
        }
    }
    tokens
        .iter()
        .filter(|token| token.kind == Kind::String)
        .map(text)
        .any(|text| {
            in_text(text) || depth < 2 && in_sql(&inside(text, dialect), dialect, depth + 1)
        })
}

/// What stands between the quotes of a text.
fn inside(text: &str, dialect: Dialect) -> String {
    let marks: &[char] = &['\'', '"', '$'];
    let Some(first) = text.find(marks) else {
        return String::new();
    };
    let content = &text[first..];
    if let Some(tag) = content.strip_prefix('$') {
        // The tag at the end can stay: no rule looks at it.
        return tag.split_once('$').map_or("", |(_, rest)| rest).to_owned();
    }
    let content = content.trim_matches(|c| c == '\'' || c == '"');
    let content = content.replace("''", "'");
    if dialect == Dialect::Mysql {
        return content.replace("\\'", "'").replace("\\\"", "\"");
    }
    content
}

/// `password=x`, `"password": "x"` or `postgres://user:x@host`.
fn in_text(text: &str) -> bool {
    let lower = text.to_lowercase();
    let named = NAMES.iter().any(|name| {
        lower.match_indices(name).any(|(at, name)| {
            let rest = lower[at + name.len()..].trim_start_matches(['"', '\'', ' ', '\t']);
            rest.strip_prefix(['=', ':'])
                .is_some_and(|value| !value.trim_matches(['"', '\'', ' ', '*', '/']).is_empty())
        })
    });
    let is_end = |c: char| c.is_whitespace() || matches!(c, '/' | '\'' | '"');
    named
        || lower.split("://").skip(1).any(|rest| {
            let login = rest.split(is_end).next().unwrap_or_default();
            login
                .rsplit_once('@')
                .is_some_and(|(login, _)| login.contains(':'))
        })
}

fn in_redis(line: &str) -> bool {
    let words: Vec<&str> = line
        .split_whitespace()
        .map(|word| word.trim_matches(['"', '\'']))
        .collect();
    match words.as_slice() {
        ["auth", ..] | ["acl", "setuser", ..] => true,
        ["hello" | "migrate", rest @ ..] => {
            rest.iter().any(|word| ["auth", "auth2"].contains(word))
        }
        ["config" | "sentinel", "set", rest @ ..] => rest
            .iter()
            .any(|word| word.contains("pass") || word.contains("auth")),
        [_, rest @ ..] => {
            // The name of a key or field, with a value behind it.
            let named = rest.iter().position(|word| is_name(word));
            named.is_some_and(|at| at + 1 < rest.len()) || in_text(line)
        }
        [] => false,
    }
}

#[cfg(test)]
mod tests {
    use querent_core::DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite};

    use super::*;

    #[test]
    fn a_statement_that_sets_a_password_is_recognized() {
        for (kind, statement) in [
            (Postgres, "create role app login password 'x'"),
            (Postgres, "ALTER USER app WITH ENCRYPTED PASSWORD 'x'"),
            (
                Postgres,
                "alter role app valid until '2030-01-01' password 'x",
            ),
            (Postgres, "alter role app password $$x$$"),
            (
                Postgres,
                "create user mapping for a server b options (user 'a', password 'x')",
            ),
            (
                Postgres,
                "create subscription s connection 'host=a password=x' publication p",
            ),
            (Postgres, "select dblink_connect('host=a password = x')"),
            (Postgres, "select dblink_connect('postgres://a:x@host/db')"),
            (
                Postgres,
                "insert into users (name, password) values ('a', 'x')",
            ),
            (
                Postgres,
                "update users set password = crypt('x', gen_salt('bf')) where id = 1",
            ),
            (Postgres, "select * from users where \"Password\" = 'x'"),
            (
                Postgres,
                "do $$ begin execute 'create role a password ''x'''; end $$",
            ),
            (
                Postgres,
                "do $a$ begin perform set_config('app.secret', 'x', false); end $a$ -- pwd: x",
            ),
            (Postgres, "/* password: x */ select 1"),
            (Mysql, "create user a@b identified by 'x'"),
            (
                Mysql,
                "alter user a identified with caching_sha2_password as 'x'",
            ),
            (Mysql, "/*!50000 create user a identified by 'x' */"),
            (Mysql, "set password for 'a'@'b' = 'x'"),
            (Mysql, "set password = password('x')"),
            (
                Mysql,
                "change master to master_host='a', master_password='x'",
            ),
            (Mysql, "prepare s from 'alter user a identified by \\'x\\''"),
            (Mysql, "select aes_encrypt('text', 'x')"),
            (Oracle, "create user a identified by x"),
            (Oracle, "alter user a identified by \"x\" replace y"),
            (
                Oracle,
                "create database link l connect to a identified by x using 'b'",
            ),
            (
                Oracle,
                "begin execute immediate 'alter user a identified by x'; end;",
            ),
            (
                Oracle,
                "begin dbms_cloud.create_credential(username => 'a', password => 'x'); end;",
            ),
            (Sqlite, "pragma key = 'x'"),
            (Sqlite, "attach 'a.db' as a key 'x'"),
            (Redis, "AUTH x"),
            (Redis, "auth app x"),
            (Redis, "hello 3 auth app x"),
            (Redis, "acl setuser app on >x"),
            (Redis, "config set requirepass x"),
            (Redis, "hset user:1 name a password x"),
            (Redis, "set user:1:password x"),
            (Redis, "set backup postgres://a:x@host/db"),
        ] {
            assert!(holds_password(statement, kind), "{kind}: {statement}");
        }
    }

    #[test]
    fn a_statement_that_only_mentions_one_is_kept() {
        for (kind, statement) in [
            (Postgres, "select 1"),
            (Postgres, "select id, password from users where name = 'a'"),
            (Postgres, "select * from users where password is null"),
            (Postgres, "select * from users where password <> ''"),
            (Postgres, "alter role app password null"),
            (Postgres, "create role app login"),
            (
                Postgres,
                "create table users (id int, password text not null, state text default 'new')",
            ),
            (Postgres, "delete from users where password is null"),
            (Postgres, "select 'https://example.com/a:b@c'"),
            (Postgres, "select key from settings where key = 'a'"),
            (Postgres, "comment on column users.password is 'a hash'"),
            (Oracle, "create user a identified externally"),
            (Mysql, "create user a"),
            (Sqlite, "pragma foreign_keys = on"),
            (Redis, "get user:1:password"),
            (Redis, "config get requirepass"),
            (Redis, "hget user:1 password"),
            (Redis, ""),
        ] {
            assert!(!holds_password(statement, kind), "{kind}: {statement}");
        }
    }
}
