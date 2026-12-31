//! How each database begins and ends a transaction.

use querent_core::{DatabaseKind, TransactionEnd, TransactionStep};

use crate::{
    Dialect, StatementClass, classify,
    token::{Kind, Lexer},
};

/// The statement that ends an open transaction.
pub fn ending(kind: DatabaseKind, end: TransactionEnd) -> &'static str {
    match (kind, end) {
        // Its commands wait on the server until one of these.
        (DatabaseKind::Redis, TransactionEnd::Commit) => "exec",
        (DatabaseKind::Redis, TransactionEnd::Rollback) => "discard",
        (_, TransactionEnd::Commit) => "commit",
        (_, TransactionEnd::Rollback) => "rollback",
    }
}

/// What a statement does to the transaction as a whole. `None` for everything else, savepoints
/// among it, and for a statement that ends a transaction only on the side, as `create table` does
/// in MySQL and Oracle.
pub fn transaction_step(statement: &str, kind: DatabaseKind) -> Option<TransactionStep> {
    use TransactionStep::{Begin, Commit, Rollback};
    if classify(statement, kind) != StatementClass::Transaction {
        return None;
    }
    let words = words(statement, kind);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["multi", ..] => Some(Begin),
        ["exec", ..] => Some(Commit),
        ["discard", ..] => Some(Rollback),
        ["begin" | "start", ..] => Some(Begin),
        // Elsewhere it only says how the next one shall be.
        ["set", "transaction", ..] if kind == DatabaseKind::Oracle => Some(Begin),
        // Of two phases, by another session as a rule.
        ["commit" | "rollback", "prepared", ..] => None,
        ["commit" | "end", ..] => Some(Commit),
        ["rollback" | "abort", rest @ ..] if !rest.contains(&"to") => Some(Rollback),
        _ => None,
    }
}

fn words(statement: &str, kind: DatabaseKind) -> Vec<String> {
    let Some(dialect) = Dialect::of(kind) else {
        let lines = statement.lines().map(str::trim);
        let mut lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
        let line = lines.next().unwrap_or_default().to_lowercase();
        return line.split_whitespace().map(str::to_owned).collect();
    };
    let mut lexer = Lexer::new(statement, 0, dialect);
    std::iter::from_fn(|| lexer.next())
        .filter(|token| token.kind == Kind::Word)
        .map(|token| statement[token.start..token.end].to_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use querent_core::DatabaseKind::{Demo, Mysql, Oracle, Postgres, Redis, Sqlite};

    use super::*;
    use TransactionStep::{Begin, Commit, Rollback};

    #[test]
    fn each_database_gets_the_statement_that_it_knows() {
        for kind in [Demo, Mysql, Oracle, Postgres, Redis, Sqlite] {
            for (end, step) in [
                (TransactionEnd::Commit, Commit),
                (TransactionEnd::Rollback, Rollback),
            ] {
                assert_eq!(
                    transaction_step(ending(kind, end), kind),
                    Some(step),
                    "{kind}"
                );
            }
        }
        assert_eq!(ending(Redis, TransactionEnd::Commit), "exec");
    }

    #[test]
    fn only_what_is_about_the_whole_transaction_is_a_step() {
        for (statement, kind, step) in [
            ("begin", Postgres, Some(Begin)),
            ("START TRANSACTION READ ONLY", Mysql, Some(Begin)),
            ("/* now */ Commit;", Oracle, Some(Commit)),
            ("end", Postgres, Some(Commit)),
            ("abort", Postgres, Some(Rollback)),
            ("rollback and chain", Postgres, Some(Rollback)),
            ("rollback to savepoint a", Postgres, None),
            ("rollback work to a", Oracle, None),
            ("set transaction read only", Oracle, Some(Begin)),
            ("set transaction isolation level serializable", Mysql, None),
            ("commit prepared 'x'", Postgres, None),
            ("savepoint a", Sqlite, None),
            ("release a", Sqlite, None),
            ("create table a (b int)", Mysql, None),
            ("# note\nMULTI", Redis, Some(Begin)),
            ("EXEC", Redis, Some(Commit)),
            ("watch a", Redis, None),
            ("commit", Redis, None),
        ] {
            assert_eq!(transaction_step(statement, kind), step, "{statement}");
        }
    }
}
