//! Finds an `update` or `delete` without a `where`, which is far more often a mistake than meant.

use querent_core::DatabaseKind;

use crate::{
    Dialect,
    token::{Kind, Lexer, Token},
};

/// Whether some part of a statement changes all rows of a table. Only for a warning: a condition
/// that is always true counts as one, and so does a join in MySQL's `update`.
pub fn changes_every_row(statement: &str, kind: DatabaseKind) -> bool {
    let Some(dialect) = Dialect::of(kind) else {
        return false;
    };
    let mut lexer = Lexer::new(statement, 0, dialect);
    let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
        .filter(|token| !token.is_comment())
        .collect();
    let word = |at: usize| match tokens.get(at) {
        Some(token) if token.kind == Kind::Word => &statement[token.start..token.end],
        _ => "",
    };
    let is = |at: usize, wanted: &str| word(at).eq_ignore_ascii_case(wanted);
    // Others only mention these words, such as `create table ... on delete cascade`.
    let first = tokens.iter().position(|token| !token.is(b'('));
    let begins = ["update", "delete", "with", "explain"];
    if !first.is_some_and(|at| begins.iter().any(|begin| is(at, begin))) {
        return false;
    }
    (0..tokens.len()).any(|at| {
        if !is(at, "update") && !is(at, "delete") {
            return false;
        }
        // Behind other words it is a part of something else: `for update`, `then delete`.
        let begins = at == 0
            || tokens[at - 1].is(b'(')
            || tokens[at - 1].is(b')')
            || ["explain", "analyze", "verbose"]
                .iter()
                .any(|before| is(at - 1, before));
        begins
            && !is_limited(
                &tokens[at..],
                &|offset, wanted| is(at + offset, wanted),
                dialect,
            )
    })
}

/// Whether what begins with the first token has a condition of its own, not only one in brackets.
fn is_limited(tokens: &[Token], is: &dyn Fn(usize, &str) -> bool, dialect: Dialect) -> bool {
    let mut depth = 0_usize;
    for (at, token) in tokens.iter().enumerate() {
        if token.is(b'(') {
            depth += 1;
        } else if token.is(b')') {
            if depth == 0 {
                return false;
            }
            depth -= 1;
        } else if depth == 0 && (is(at, "where") || dialect == Dialect::Mysql && is(at, "limit")) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use querent_core::DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite};

    use super::*;

    #[test]
    fn an_update_or_delete_without_a_condition_changes_every_row() {
        for statement in [
            "delete from orders",
            "DELETE FROM orders;",
            "update orders set status = 'open'",
            "delete /* where id = 1 */ from orders -- where id = 1",
            "update orders set status = 'where'",
            "update orders set \"where\" = 1",
            "update orders set total = (select sum(x) from items where items.id = orders.id)",
            "with gone as (delete from orders returning *) select * from gone where id = 1",
            "with old as (select * from orders where id < 9) delete from orders using old",
            "with old as materialized (select 1), x as (update a set b = 1) select 1",
            "explain analyze delete from orders",
            "explain (analyze, costs off) update orders set id = 1",
            "delete from orders returning *",
        ] {
            assert!(changes_every_row(statement, Postgres), "{statement}");
        }
        for kind in [Mysql, Oracle, Sqlite] {
            assert!(changes_every_row("delete from orders", kind));
        }
        assert!(changes_every_row("delete orders", Oracle));
    }

    #[test]
    fn a_condition_or_another_statement_needs_no_warning() {
        for statement in [
            "delete from orders where id = 1",
            "update orders set status = 'open' /* all */ where id = 1",
            "with x as (delete from orders where id = 1 returning *) select * from x",
            "with x as (select 1) update orders set a = 1 from x where x.a = orders.a",
            "delete from orders where current of c",
            "select * from orders for update",
            "select \"update\", 'delete from x' from orders",
            "insert into orders values (1) on conflict (id) do update set id = 1",
            "merge into a using b on a.id = b.id when matched then delete",
            "create table a (b int references c on delete cascade)",
            "create trigger t before delete on a for each row execute function f()",
            "truncate orders",
            "",
            "((",
        ] {
            assert!(!changes_every_row(statement, Postgres), "{statement}");
        }
        assert!(!changes_every_row("delete from orders limit 5", Mysql));
        assert!(changes_every_row("delete from orders limit 5", Postgres));
        assert!(!changes_every_row("delete from orders", Redis));
    }
}
