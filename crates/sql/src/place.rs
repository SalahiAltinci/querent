//! Where a statement that an agent asks for can run: whether its database takes it inside of a
//! transaction together with others, and whether it changes what the others mean. The lists are
//! here and not in the drivers, because somebody has to know it before anything is sent.

use querent_core::DatabaseKind;

use crate::{
    Dialect,
    token::{Kind, Lexer, Token},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// In a transaction, as far as anybody knows.
    Anywhere,
    /// The database refuses it inside of a transaction, or does nothing there.
    Alone,
    /// It only says how long the others may wait, or when constraints are checked. Nothing of it is
    /// saved.
    Setting,
    /// It would change what the others mean, or does nothing for them. A sentence without its
    /// end.
    Refused(&'static str),
}

const CHANGES_MEANING: &str = "it changes what other statements mean, so nobody could tell from their text what they do. \
     Write the schema in front of each name instead. Only a time limit for waiting, such as \
     `lock_timeout`, can be set in a request";

/// What isn't known counts as `Anywhere`, where the database itself says no.
pub fn place(statement: &str, kind: DatabaseKind) -> Place {
    match Dialect::of(kind) {
        None => of_command(statement),
        Some(dialect) => Words::new(statement, dialect).place(),
    }
}

/// The commands that Redis itself marks with `no_multi`, without those that nobody can run here.
fn of_command(statement: &str) -> Place {
    const ALONE: [&str; 5] = ["save", "shutdown", "replicaof", "slaveof", "failover"];
    let first = statement.split_ascii_whitespace().next();
    match first {
        Some(name) if ALONE.iter().any(|one| name.eq_ignore_ascii_case(one)) => Place::Alone,
        _ => Place::Anywhere,
    }
}

struct Words<'a> {
    text: &'a str,
    dialect: Dialect,
    tokens: Vec<Token>,
    /// In small letters. Empty for what is no plain word, a name in quotes among it.
    words: Vec<String>,
}

impl<'a> Words<'a> {
    fn new(text: &'a str, dialect: Dialect) -> Self {
        let mut lexer = Lexer::new(text, 0, dialect);
        let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
            .filter(|token| !token.is_comment() && !token.is(b';'))
            .collect();
        let word = |token: &Token| match token.kind {
            Kind::Word => text[token.start..token.end].to_ascii_lowercase(),
            _ => String::new(),
        };
        Self {
            text,
            dialect,
            words: tokens.iter().map(word).collect(),
            tokens,
        }
    }

    fn word(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }

    fn has(&self, wanted: &str) -> bool {
        self.words.iter().any(|word| word == wanted)
    }

    /// Whether the statement is one of these settings, with a number or a time such as `'5s'`, and
    /// ends there.
    fn is_limit(&self, mut at: usize, names: &[&str]) -> bool {
        if !names.contains(&self.word(at)) {
            return false;
        }
        at += 1;
        let is_sign = self.tokens.get(at).is_some_and(|token| token.is(b'='));
        if !is_sign && self.word(at) != "to" {
            return false;
        }
        let Some(value) = self.tokens.get(at + 1) else {
            return false;
        };
        let value_text = self.text[value.start..value.end].trim_matches('\'');
        let digits = value_text.trim_start_matches(|c: char| c.is_ascii_digit());
        self.tokens.len() == at + 2
            && matches!(value.kind, Kind::Number | Kind::String)
            && value_text.starts_with(|c: char| c.is_ascii_digit())
            && ["", "us", "ms", "s", "min", "h"].contains(&digits.trim_start_matches(' '))
    }

    fn place(&self) -> Place {
        match self.dialect {
            Dialect::Postgres => self.in_postgres(),
            Dialect::Mysql => self.in_mysql(),
            Dialect::Oracle => self.in_oracle(),
            Dialect::Sqlite => self.in_sqlite(),
        }
    }

    /// Where the source of PostgreSQL calls `PreventInTransactionBlock`.
    fn in_postgres(&self) -> Place {
        let is_alone = match (self.word(0), self.word(1)) {
            ("vacuum", _)
            | ("create" | "drop", "database" | "tablespace")
            | ("create" | "alter" | "drop", "subscription")
            | ("alter", "system") => true,
            ("create" | "drop", "index" | "unique") => self.has("concurrently"),
            ("alter", "database") => self.has("tablespace"),
            ("alter", "table") => self.has("detach") && self.has("concurrently"),
            // Of all tables, or of the partitions of one, which the name doesn't tell.
            ("cluster", second) => second.is_empty() || second == "verbose",
            ("reindex", _) => {
                self.has("concurrently")
                    || ["schema", "database", "system"]
                        .iter()
                        .any(|what| self.has(what))
            }
            _ => false,
        };
        if is_alone {
            return Place::Alone;
        }
        match (self.word(0), self.word(1)) {
            // Which constraints are checked at the end, for this transaction.
            ("set", "constraints") => Place::Setting,
            ("set", scope) => {
                let at = 1 + usize::from(["local", "session"].contains(&scope));
                match self.is_limit(at, &["lock_timeout", "statement_timeout"]) {
                    true => Place::Setting,
                    false => Place::Refused(CHANGES_MEANING),
                }
            }
            (
                "reset" | "prepare" | "execute" | "deallocate" | "discard" | "load" | "declare"
                | "fetch" | "move" | "close",
                _,
            ) => Place::Refused(CHANGES_MEANING),
            ("lock" | "listen" | "unlisten", _) => Place::Refused(ENDS_AT_ONCE),
            _ => Place::Anywhere,
        }
    }

    fn in_mysql(&self) -> Place {
        match (self.word(0), self.word(1)) {
            ("lock" | "unlock", _) => Place::Refused(ENDS_AT_ONCE),
            ("set", _) if self.has("foreign_key_checks") => Place::Refused(
                "a request can't switch off the checks of foreign keys, because then rows can be \
                 left without the ones that they refer to. Drop or empty the child tables before \
                 their parents, or drop the foreign key first and add it again at the end",
            ),
            ("set", scope) => {
                let at = 1 + usize::from(scope == "session");
                let names = ["lock_wait_timeout", "innodb_lock_wait_timeout"];
                match self.is_limit(at, &names) {
                    true => Place::Setting,
                    false => Place::Refused(CHANGES_MEANING),
                }
            }
            ("use" | "prepare" | "execute" | "deallocate" | "handler" | "delimiter", _) => {
                Place::Refused(CHANGES_MEANING)
            }
            _ => Place::Anywhere,
        }
    }

    fn in_oracle(&self) -> Place {
        match (self.word(0), self.word(1)) {
            ("set", "constraint" | "constraints") => Place::Setting,
            ("alter", "session")
                if self.word(2) == "set" && self.is_limit(3, &["ddl_lock_timeout"]) =>
            {
                Place::Setting
            }
            ("alter", "session") | ("set", _) => Place::Refused(CHANGES_MEANING),
            ("lock", _) => Place::Refused(ENDS_AT_ONCE),
            _ => Place::Anywhere,
        }
    }

    fn in_sqlite(&self) -> Place {
        match self.word(0) {
            "vacuum" => return Place::Alone,
            "attach" | "detach" => return Place::Refused(CHANGES_MEANING),
            "pragma" => {}
            _ => return Place::Anywhere,
        }
        // `pragma main.user_version = 5`
        let name = match self.word(3) {
            "" => self.word(1),
            name if self.tokens[2].is(b'.') => name,
            _ => self.word(1),
        };
        match name {
            "foreign_keys" => Place::Refused(
                "`pragma foreign_keys` does nothing inside of a transaction, and the statements of \
                 a request run in one. `pragma defer_foreign_keys = on` moves the check to its end",
            ),
            "journal_mode" | "wal_checkpoint" => Place::Alone,
            "defer_foreign_keys" => Place::Setting,
            "busy_timeout" if self.is_limit(1, &["busy_timeout"]) => Place::Setting,
            // These are a part of the file.
            "user_version" | "application_id" | "auto_vacuum" | "incremental_vacuum"
            | "optimize" => Place::Anywhere,
            _ => Place::Refused(CHANGES_MEANING),
        }
    }
}

const ENDS_AT_ONCE: &str = "it does nothing that lasts longer than the transaction. The statements take the locks that \
     they need themselves";

#[cfg(test)]
mod tests {
    use querent_core::DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite};

    use super::*;

    #[test]
    fn what_a_database_refuses_in_a_transaction_can_only_run_alone() {
        for (kind, statements) in [
            (
                Postgres,
                &[
                    "vacuum",
                    "VACUUM (full) orders",
                    "create index concurrently a on b (c)",
                    "create unique index /* x */ concurrently a on b (c)",
                    "drop index concurrently a",
                    "reindex (verbose) table concurrently a",
                    "reindex database shop",
                    "create database a",
                    "drop database a",
                    "alter system set a = 1",
                    "alter table a detach partition b concurrently",
                    "cluster",
                ][..],
            ),
            (
                Sqlite,
                &[
                    "vacuum",
                    "vacuum into 'x'",
                    "pragma journal_mode = wal",
                    "pragma main.journal_mode(delete)",
                ],
            ),
            (Redis, &["save", "SHUTDOWN nosave"]),
        ] {
            for statement in statements {
                assert_eq!(place(statement, kind), Place::Alone, "{kind}: {statement}");
            }
        }
        for (kind, statement) in [
            (Postgres, "create index a on b (c)"),
            (Postgres, "create index \"concurrently\" on b (c)"),
            (Postgres, "alter database a set b = 1"),
            (Postgres, "alter type a add value 'b'"),
            (Postgres, "cluster a using b"),
            (Postgres, "reindex table a"),
            (Mysql, "create table a (b int)"),
            (Mysql, "optimize table a"),
            (Oracle, "alter system flush shared_pool"),
            (Sqlite, "pragma user_version = 5"),
            (Redis, "bgsave"),
            (Redis, "set save 1"),
        ] {
            assert_eq!(place(statement, kind), Place::Anywhere, "{statement}");
        }
    }

    #[test]
    fn only_time_limits_and_constraints_can_be_set_for_the_others() {
        for (kind, statement) in [
            (Postgres, "set lock_timeout = '5s'"),
            (Postgres, "SET LOCAL statement_timeout TO 5000"),
            (Postgres, "set constraints all deferred"),
            (Mysql, "set session lock_wait_timeout = 5"),
            (Mysql, "set innodb_lock_wait_timeout = 5;"),
            (Oracle, "alter session set ddl_lock_timeout = 5"),
            (Sqlite, "pragma defer_foreign_keys = on"),
            (Sqlite, "pragma busy_timeout = 500"),
        ] {
            assert_eq!(place(statement, kind), Place::Setting, "{statement}");
        }
        for (kind, statement) in [
            (Postgres, "set search_path = a"),
            (Postgres, "set local role b"),
            (Postgres, "set session_replication_role = replica"),
            (Postgres, "set lock_timeout = 5, search_path = a"),
            (Postgres, "set lock_timeout = 'x'"),
            (Postgres, "set \"search_path\" = a"),
            (Postgres, "reset all"),
            (Postgres, "execute a"),
            (Postgres, "lock table a"),
            (Mysql, "set sql_mode = 'ANSI'"),
            (Mysql, "set lock_wait_timeout = 5, sql_mode = 'ANSI'"),
            (Mysql, "set lock_wait_timeout = wipe()"),
            (Mysql, "set @a = 1"),
            (Mysql, "set global max_connections = 5"),
            (Mysql, "set foreign_key_checks = 0"),
            (Mysql, "set autocommit = 0"),
            (Mysql, "set names utf8mb4"),
            (Mysql, "use shop"),
            (Mysql, "lock tables a write"),
            (Oracle, "alter session set current_schema = a"),
            (
                Oracle,
                "alter session set ddl_lock_timeout = 5 current_schema = a",
            ),
            (Oracle, "set role a"),
            (Sqlite, "attach 'x' as y"),
            (Sqlite, "pragma foreign_keys = off"),
            (Sqlite, "PRAGMA main.foreign_keys(0)"),
            (Sqlite, "pragma writable_schema = on"),
        ] {
            let found = place(statement, kind);
            assert!(matches!(found, Place::Refused(_)), "{statement}: {found:?}");
        }
    }
}
