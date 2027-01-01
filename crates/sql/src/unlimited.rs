//! Finds a statement that changes every row of a table, which is far more often a mistake than
//! meant.

use std::borrow::Cow;

use querent_core::DatabaseKind;

use crate::{
    Dialect,
    token::{Kind, Lexer, Token},
};

/// Whether some part of a statement is a `truncate`, or an `update` or `delete` without a `where`.
/// Only for a warning: a condition that is always true counts as one, and what a function or a
/// text that is run does stays unseen. A join in MySQL's `update` doesn't count as a condition.
pub fn changes_every_row(statement: &str, kind: DatabaseKind) -> bool {
    let Some(dialect) = Dialect::of(kind) else {
        return false;
    };
    let statement = without_disguise(statement, dialect);
    let mut lexer = Lexer::new(&statement, 0, dialect);
    let tokens: Vec<Token> = std::iter::from_fn(|| lexer.next())
        .filter(|token| !token.is_comment())
        .collect();
    let word = |at: usize| match tokens.get(at) {
        Some(token) if token.kind == Kind::Word => &statement[token.start..token.end],
        _ => "",
    };
    let is = |at: usize, wanted: &str| word(at).eq_ignore_ascii_case(wanted);
    let is_one = |at: usize, wanted: &[&str]| wanted.iter().any(|wanted| is(at, wanted));
    // Others only mention these words, such as `create table ... on delete cascade`.
    let Some(first) = tokens.iter().position(|token| !token.is(b'(')) else {
        return false;
    };
    let is_block = dialect == Dialect::Oracle && is_one(first, &["begin", "declare"]);
    if is(first, "truncate") {
        return true;
    } else if !is_block && !is_one(first, &["update", "delete", "with", "explain"]) {
        return false;
    }
    const RUNS: [&str; 2] = ["analyze", "analyse"];
    if is(first, "explain") && !(first..tokens.len()).any(|at| is_one(at, &RUNS)) {
        // Only shows what would happen.
        return false;
    }
    (0..tokens.len()).any(|at| {
        if !is_one(at, &["update", "delete"]) {
            return false;
        }
        // Behind other words it is a part of something else: `for update`, `when matched then
        // delete`.
        let begins = at == 0
            || tokens[at - 1].is(b'(')
            || tokens[at - 1].is(b')')
            || is_one(at - 1, &["analyze", "analyse", "verbose"])
            || is_block
                && (tokens[at - 1].is(b';')
                    || tokens[at - 1].is(b'>')
                    || is_one(at - 1, &["begin", "then", "else", "loop"]));
        begins
            && !is_limited(
                &tokens[at..],
                &|offset, wanted| is(at + offset, wanted),
                dialect,
            )
    })
}

/// MySQL and MariaDB run what is in `/*! ... */` and `/*M! ... */`, maybe with the number of a
/// version in front. Each byte that goes becomes a space.
fn without_disguise(statement: &str, dialect: Dialect) -> Cow<'_, str> {
    let mut text = Cow::Borrowed(statement);
    // One can be inside of another, but nobody means that.
    for _ in 0..3 {
        let mut lexer = Lexer::new(&text, 0, dialect);
        let hidden: Vec<Token> = std::iter::from_fn(|| lexer.next())
            .filter(|token| token.kind == Kind::Executable)
            .collect();
        if hidden.is_empty() {
            break;
        }
        let mut bytes = text.into_owned().into_bytes();
        for token in hidden {
            let mut inside = bytes[token.start..token.end].iter();
            let opening = inside.position(|byte| *byte == b'!').map_or(0, |at| at + 1);
            let digits = bytes[token.start + opening..token.end].iter();
            let digits = digits.take_while(|byte| byte.is_ascii_digit()).count();
            bytes[token.start..token.start + opening + digits].fill(b' ');
            if token.closed {
                bytes[token.end - 2..token.end].fill(b' ');
            }
        }
        // Only whole characters of ASCII were replaced.
        text = Cow::Owned(String::from_utf8(bytes).unwrap_or_default());
    }
    text
}

/// Whether what begins with the first token has a condition of its own, not only one in brackets.
pub(crate) fn is_limited(
    tokens: &[Token],
    is: &dyn Fn(usize, &str) -> bool,
    dialect: Dialect,
) -> bool {
    let mut depth = 0_usize;
    for (at, token) in tokens.iter().enumerate() {
        if token.is(b'(') {
            depth += 1;
        } else if token.is(b')') {
            if depth == 0 {
                return false;
            }
            depth -= 1;
        } else if depth == 0 && token.is(b';') {
            return false;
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
            "explain analyse delete from orders",
            "EXPLAIN (ANALYSE) delete from orders",
            "truncate orders",
            "/* all */ truncate table orders cascade",
            "explain (analyze, costs off) update orders set id = 1",
            "delete from orders returning *",
        ] {
            assert!(changes_every_row(statement, Postgres), "{statement}");
        }
        for kind in [Mysql, Oracle, Sqlite] {
            assert!(changes_every_row("delete from orders", kind));
        }
        assert!(changes_every_row("delete orders", Oracle));
        for statement in [
            "/*! delete from orders */",
            "/*!50000 delete from orders*/",
            "/*M! delete from orders */",
            "/*M!100100 update orders */ set a = 1",
        ] {
            assert!(changes_every_row(statement, Mysql), "{statement}");
        }
        for statement in [
            "begin delete from orders; end;",
            "declare n number; begin update orders set a = 1; commit; end;",
            "begin if 1 = 1 then delete orders; end if; end;",
            "begin <<here>> delete from orders; select 1 into n from dual where 1 = 1; end;",
        ] {
            assert!(changes_every_row(statement, Oracle), "{statement}");
        }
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
            "explain delete from orders",
            "explain (costs off) update orders set id = 1",
            "",
            "((",
        ] {
            assert!(!changes_every_row(statement, Postgres), "{statement}");
        }
        assert!(!changes_every_row("delete from orders limit 5", Mysql));
        for statement in [
            "delete from orders /*! where id = 1 */",
            "/*! delete from orders where id = 1 */",
            "select '/*! delete from orders */'",
            "/* delete from orders */ select 1",
            "/*!",
        ] {
            assert!(!changes_every_row(statement, Mysql), "{statement}");
        }
        for statement in [
            "begin delete from orders where id = 1; end;",
            "begin for r in (select id from orders for update) loop null; end loop; end;",
            "create trigger t before delete on orders begin delete from log; end;",
        ] {
            assert!(!changes_every_row(statement, Oracle), "{statement}");
        }
        assert!(changes_every_row("delete from orders limit 5", Postgres));
        assert!(!changes_every_row("delete from orders", Redis));
    }
}
