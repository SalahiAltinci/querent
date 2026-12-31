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

/// Whether a statement could commit the open transaction, or a part of it, or undo a part. `false`
/// is a promise: whoever hears nothing more of the statement still knows that nothing before it
/// was saved. MySQL and Oracle commit before `create table`, `truncate` and more, MySQL also before
/// a second `begin`, and a procedure can do anything. So only what is known not to is let through.
pub fn may_commit(statement: &str, kind: DatabaseKind) -> bool {
    if kind == DatabaseKind::Redis {
        // All others wait in the queue of `multi`.
        return transaction_step(statement, kind) == Some(TransactionStep::Commit);
    }
    match classify(statement, kind) {
        StatementClass::Read => false,
        StatementClass::Write => {
            let words = words(statement, kind);
            let first = words.first().map(String::as_str);
            !matches!(first, Some("insert" | "update" | "delete" | "merge"))
        }
        StatementClass::Transaction => {
            transaction_step(statement, kind) != Some(TransactionStep::Rollback)
        }
        StatementClass::Schema | StatementClass::Unknown => true,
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
    fn only_plain_changes_certainly_commit_nothing() {
        for statement in [
            "select 1",
            "insert into t values (1)",
            "/* a */ UPDATE t set a = 1",
            "delete from t",
            "merge into t using u on (t.a = u.a) when matched then update set a = 1",
            "rollback",
        ] {
            for kind in [Mysql, Oracle, Postgres] {
                assert!(!may_commit(statement, kind), "{kind}: {statement}");
            }
        }
        for statement in [
            "truncate t",
            "truncate table t",
            "create table u (a int)",
            "alter table t add b int",
            "begin",
            "commit",
            "savepoint a",
            "rollback to a",
            "call p()",
            "lock tables t read",
            "set autocommit = 1",
            "analyze table t",
            "replace into t values (1)",
            "/*!50000 truncate t */",
            "insert into t values (1); commit",
        ] {
            for kind in [Mysql, Oracle, Postgres, Sqlite] {
                assert!(may_commit(statement, kind), "{kind}: {statement}");
            }
        }
        assert!(may_commit("exec", Redis));
        for statement in ["set a 1", "eval 'return 1' 0", "discard", "flushdb"] {
            assert!(!may_commit(statement, Redis), "{statement}");
        }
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
