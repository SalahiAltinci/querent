//! Where a statement can run: whether its database takes it inside of a transaction together with
//! others, and whether what it does lasts longer than the session. The lists are here and not in
//! the drivers, because somebody has to know it before anything is sent.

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
    /// It only sets up the session, or takes a lock that ends with the transaction. Nothing of it
    /// is saved.
    Session,
    /// It can't do anything for the statements of the same transaction, for this reason. A
    /// sentence without its end.
    Useless(&'static str),
}

/// What isn't known counts as `Anywhere`, where the database itself says no.
pub fn place(statement: &str, kind: DatabaseKind) -> Place {
    match Dialect::of(kind) {
        None => of_command(statement),
        Some(dialect) => Words::new(statement, dialect).place(),
    }
}

/// The commands that Redis itself marks with `no_multi`, without those that nobody can run here.
fn of_command(statement: &str) -> Place {
    let first = statement.split_ascii_whitespace().next();
    let is_alone = |name: &str| {
        ["save", "shutdown", "replicaof", "slaveof", "failover"]
            .iter()
            .any(|one| name.trim_matches(['"', '\'']).eq_ignore_ascii_case(one))
    };
    match first {
        Some(name) if is_alone(name) => Place::Alone,
        _ => Place::Anywhere,
    }
}

struct Words {
    dialect: Dialect,
    /// In small letters. Empty for what is no plain word, a name in quotes among it.
    words: Vec<String>,
    /// The words inside of everything but texts, such as those of `@@global.a`.
    parts: Vec<String>,
    /// Only words, names, texts, numbers and `=`. Nothing that could call a function.
    is_plain: bool,
}

impl Words {
    fn new(statement: &str, dialect: Dialect) -> Self {
        let mut lexer = Lexer::new(statement, 0, dialect);
        let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
            .filter(|token| !token.is_comment())
            .collect();
        let word = |token: &Token| match token.kind {
            Kind::Word => statement[token.start..token.end].to_ascii_lowercase(),
            _ => String::new(),
        };
        let is_plain = |token: &Token| {
            matches!(
                token.kind,
                Kind::Word | Kind::Quoted | Kind::String | Kind::Number | Kind::Param
            ) || b"=,.-+:@;*".iter().any(|symbol| token.is(*symbol))
        };
        let parts = tokens
            .iter()
            .filter(|token| token.kind != Kind::String)
            .flat_map(|token| {
                let text = &statement[token.start..token.end];
                text.split(|c: char| !c.is_alphanumeric() && c != '_')
            });
        Self {
            dialect,
            parts: parts.map(str::to_ascii_lowercase).collect(),
            words: tokens.iter().map(word).collect(),
            is_plain: tokens.iter().all(is_plain),
        }
    }

    fn word(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }

    fn has(&self, wanted: &str) -> bool {
        self.words.iter().any(|word| word == wanted)
    }

    fn mentions(&self, wanted: &str) -> bool {
        self.parts.iter().any(|part| part == wanted)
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
        match self.word(0) {
            "set" | "reset" | "lock" | "listen" | "unlisten" if self.is_plain => Place::Session,
            _ => Place::Anywhere,
        }
    }

    fn in_mysql(&self) -> Place {
        match (self.word(0), self.word(1)) {
            ("lock", "table" | "tables") => Place::Useless(
                "MySQL and MariaDB give the locks of `lock tables` back when a transaction begins. \
                 `select ... for update` or the statements themselves take the locks they need",
            ),
            ("set", _) if self.mentions("autocommit") => Place::Useless(
                "it is about the transaction, which Querent begins and ends for all statements of \
                 a request",
            ),
            ("set", _) => {
                // These outlive the session. `@@global.x` has the word too.
                const LASTING: [&str; 7] = [
                    "global",
                    "persist",
                    "persist_only",
                    "password",
                    "default",
                    "resource",
                    "statement",
                ];
                if self.is_plain && !LASTING.iter().any(|word| self.mentions(word)) {
                    Place::Session
                } else {
                    Place::Anywhere
                }
            }
            ("use", _) if self.is_plain => Place::Session,
            _ => Place::Anywhere,
        }
    }

    fn in_oracle(&self) -> Place {
        match (self.word(0), self.word(1)) {
            ("alter", "session") | ("lock", "table") | ("set", "role" | "constraint")
                if self.is_plain =>
            {
                Place::Session
            }
            ("set", "constraints") if self.is_plain => Place::Session,
            _ => Place::Anywhere,
        }
    }

    fn in_sqlite(&self) -> Place {
        const OF_SESSION: [&str; 17] = [
            "analysis_limit",
            "automatic_index",
            "busy_timeout",
            "cache_size",
            "cache_spill",
            "case_sensitive_like",
            "defer_foreign_keys",
            "ignore_check_constraints",
            "journal_size_limit",
            "legacy_alter_table",
            "locking_mode",
            "mmap_size",
            "query_only",
            "recursive_triggers",
            "secure_delete",
            "temp_store",
            "threads",
        ];
        match self.word(0) {
            "vacuum" => return Place::Alone,
            "attach" | "detach" => return Place::Session,
            "pragma" => {}
            _ => return Place::Anywhere,
        }
        // `pragma main.journal_mode = wal`: the names of schemas are none of these.
        let is = |name: &&str| self.word(1) == *name || self.word(3) == *name;
        if is(&"foreign_keys") {
            return Place::Useless(
                "`pragma foreign_keys` does nothing inside of a transaction, and the statements of \
                 a request always run in one. `pragma defer_foreign_keys = on` moves the check to \
                 the end of it. The option `foreign-keys` of the connection turns them on",
            );
        }
        if is(&"synchronous") {
            return Place::Useless("SQLite refuses `pragma synchronous` inside of a transaction");
        }
        if is(&"journal_mode") || is(&"wal_checkpoint") {
            Place::Alone
        } else if OF_SESSION.iter().any(is) {
            Place::Session
        } else {
            Place::Anywhere
        }
    }
}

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
            (Redis, &["save", "SHUTDOWN nosave", "\"save\""]),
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
    fn what_ends_with_the_session_is_told_apart_from_what_stays() {
        for (kind, statement) in [
            (Postgres, "set lock_timeout = '5s'"),
            (Postgres, "set local search_path to a, \"b\""),
            (Postgres, "reset all"),
            (Postgres, "lock table a in share mode"),
            (Mysql, "set names utf8mb4"),
            (Mysql, "set @@session.sql_mode = '', @a = 1"),
            (Mysql, "use shop"),
            (Oracle, "alter session set ddl_lock_timeout = 5"),
            (Oracle, "lock table a in exclusive mode"),
            (Sqlite, "pragma defer_foreign_keys = on"),
            (Sqlite, "attach 'x' as y"),
        ] {
            assert_eq!(place(statement, kind), Place::Session, "{statement}");
        }
        // Each of these can change something for good.
        for (kind, statement) in [
            (Mysql, "set global max_connections = 5"),
            (Mysql, "set @@global.max_connections = 5"),
            (Mysql, "set persist max_connections = 5"),
            (Mysql, "set password = 'x'"),
            (Mysql, "set default role a to b"),
            (Mysql, "set @a = wipe()"),
            (Mysql, "set @a = (select wipe())"),
            (
                Mysql,
                "set statement max_statement_time = 1 for delete from a",
            ),
            (Mysql, "/*!50000 set global a = 1 */"),
            (Mysql, "set /*! global */ a = 1"),
            (Postgres, "alter role a set b = 1"),
        ] {
            assert_eq!(place(statement, kind), Place::Anywhere, "{statement}");
        }
        for (kind, statement) in [
            (Mysql, "set autocommit = 0"),
            (Mysql, "lock tables a write"),
            (Sqlite, "pragma foreign_keys = off"),
            (Sqlite, "PRAGMA main.foreign_keys(0)"),
        ] {
            let found = place(statement, kind);
            assert!(matches!(found, Place::Useless(_)), "{statement}: {found:?}");
        }
    }
}
