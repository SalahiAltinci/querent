//! Tells whether a statement leaves the meaning of names alone: after it, `orders` has to be the same
//! table as before, for the statements that run next in the same session.
//!
//! This is a promise too, so only what is known here keeps them. A temporary table can hide another
//! one, a setting can lead to another schema, and a function that isn't known can do both.

use querent_core::{DatabaseKind, StatementClass};

use super::{Words, classify, hidden_call, readings};
use crate::{
    Dialect,
    token::{Kind, Token},
};

use StatementClass::{Read, Write};

/// Settings that decide how values are written, how long something may take, and how the database
/// finds the rows. None of them is about names.
const SETTINGS: [&str; 56] = [
    // How values are written and read
    "timezone",
    "time_zone",
    "datestyle",
    "intervalstyle",
    "extra_float_digits",
    "bytea_output",
    "client_encoding",
    "names",
    "group_concat_max_len",
    // What is checked, and what one is told
    "client_min_messages",
    "foreign_key_checks",
    "unique_checks",
    "sql_safe_updates",
    "sql_notes",
    "sql_warnings",
    "application_name",
    // Transactions and limits
    "autocommit",
    "transaction",
    "statement_timeout",
    "lock_timeout",
    "idle_in_transaction_session_timeout",
    "max_execution_time",
    "max_statement_time",
    "lock_wait_timeout",
    "innodb_lock_wait_timeout",
    "cte_max_recursion_depth",
    // How the database finds the rows
    "work_mem",
    "maintenance_work_mem",
    "hash_mem_multiplier",
    "temp_buffers",
    "random_page_cost",
    "seq_page_cost",
    "cpu_tuple_cost",
    "cpu_index_tuple_cost",
    "cpu_operator_cost",
    "parallel_setup_cost",
    "parallel_tuple_cost",
    "max_parallel_workers",
    "max_parallel_workers_per_gather",
    "effective_cache_size",
    "effective_io_concurrency",
    "join_collapse_limit",
    "from_collapse_limit",
    "default_statistics_target",
    "plan_cache_mode",
    "constraint_exclusion",
    "track_io_timing",
    "sort_buffer_size",
    "join_buffer_size",
    "tmp_table_size",
    "max_heap_table_size",
    "eq_range_index_dive_limit",
    "profiling",
    "statistics_level",
    "workarea_size_policy",
    "cursor_sharing",
];

/// How many others begin: `nls_date_format`, `enable_seqscan`, `optimizer_mode`.
const FAMILIES: [&str; 5] = ["nls_", "enable_", "optimizer_", "jit", "geqo"];

/// Whether names certainly mean the same after a statement as before. What the end of a transaction
/// takes back isn't looked at here.
///
/// What a trigger does isn't seen, nor in an `insert` or `update` of Oracle a function without
/// parentheses.
pub fn keeps_names(statement: &str, kind: DatabaseKind) -> bool {
    let class = classify(statement, kind);
    let Some(dialect) = Dialect::of(kind) else {
        return matches!(class, Read | Write) && !leads_to_other_keys(statement);
    };
    if class == Read {
        return true;
    }
    let usual = readings(dialect).into_iter().next();
    let words = usual.and_then(|usual| Words::new(statement, dialect, false, usual).ok());
    words.is_some_and(|words| words.keep_names(class == Write))
}

/// `select 2` in Redis, where each database has its own keys.
fn leads_to_other_keys(command: &str) -> bool {
    command.split(['\n', '\r']).any(|line| {
        let name = line.split_ascii_whitespace().next().unwrap_or_default();
        name.eq_ignore_ascii_case("select") || name.eq_ignore_ascii_case("swapdb")
    })
}

fn is_harmless_setting(name: &str) -> bool {
    SETTINGS.contains(&name) || FAMILIES.iter().any(|family| name.starts_with(family))
}

impl Words<'_> {
    /// `writes`: it does nothing worse, as far as its words tell.
    fn keep_names(&self, writes: bool) -> bool {
        // A block, or another delimiter.
        if self.tokens.iter().any(|token| token.is(b';')) {
            return false;
        }
        match self.word(0) {
            // A query among them locks its rows or fills a variable. In parentheses it has no first
            // word.
            "select" | "with" | "values" | "table" | "" => {
                writes
                    && !self.calls_unknown()
                    && (self.dialect != Dialect::Oracle || hidden_call(self.text).is_none())
            }
            "insert" | "update" | "delete" | "merge" | "replace" | "truncate" | "explain"
            | "copy" | "load" => writes && !self.calls_unknown(),
            // These have names and options, and run nothing that could do more.
            "vacuum" | "reindex" | "cluster" | "refresh" | "optimize" => writes,
            "analyze" => writes || self.analyzes_table(),
            "create" => self.creates_index(),
            "drop" => self.word(1) == "index",
            "set" => self.sets_harmless(),
            "reset" => self.tokens.len() == 2 && is_harmless_setting(self.word(1)),
            "alter" => self.alters_session(),
            _ => false,
        }
    }

    /// Whether something with parentheses isn't known. [`classify`] doesn't look for that in what
    /// writes.
    fn calls_unknown(&self) -> bool {
        // `into t (id, name)`, and in MySQL also without `into`.
        let is_target = |index: usize| {
            let before = self.before_path(index);
            matches!(before, "into" | "insert" | "replace" | "ignore" | "copy")
        };
        (0..self.tokens.len()).any(|index| {
            // Functions can be defined in the statement itself, with any body.
            let defines = self.dialect == Dialect::Oracle
                && matches!(self.word(index), "function" | "procedure");
            defines
                || self.opens(index)
                    && !is_target(index)
                    // `when not matched then insert (id)`, `on conflict (id)`, `set (a, b) = (1, 2)`
                    && !matches!(self.word(index), "insert" | "conflict" | "set" | "returning")
                    // `explain (analyze) insert`, `copy (select`
                    && !(index == 0 && matches!(self.word(0), "explain" | "copy"))
                    && !self.is_harmless_parenthesis(index)
        })
    }

    /// Whether a parenthesis follows something that can be a name.
    fn opens(&self, index: usize) -> bool {
        !matches!(self.tokens[index].kind, Kind::Symbol(_)) && self.is(index + 1, b'(')
    }

    /// The word in front of a name, also when that has a schema.
    fn before_path(&self, index: usize) -> &str {
        let mut first = index;
        while first > 1 && self.is(first - 1, b'.') {
            first -= 2;
        }
        first.checked_sub(1).map_or("", |at| self.word(at))
    }

    /// In MariaDB, `analyze` in front of a statement runs it.
    fn analyzes_table(&self) -> bool {
        let at = match self.word(1) {
            "local" | "no_write_to_binlog" => 2,
            _ => 1,
        };
        self.word(at) == "table" && !self.tokens.iter().any(|token| token.is(b'('))
    }

    /// `create index` with nothing but columns and known functions in it.
    fn creates_index(&self) -> bool {
        let kinds = ["unique", "bitmap", "fulltext", "spatial"];
        let at = if kinds.contains(&self.word(1)) { 2 } else { 1 };
        if self.word(at) != "index" {
            return false;
        } else if matches!(self.dialect, Dialect::Mysql | Dialect::Sqlite) {
            // An index can't call functions of the user there, and `name (10)` is the beginning of a
            // value.
            return true;
        }
        let table = (at..self.tokens.len()).find(|&at| self.word(at) == "on");
        let is_table = |index: usize| {
            // `on orders (`, `on only shop.orders (`
            table.is_some_and(|on| {
                let path = (on + 1..index).all(|at| {
                    self.word(at) == "only"
                        || self.is(at, b'.')
                        || matches!(self.tokens[at].kind, Kind::Word | Kind::Quoted)
                            && (self.is(at + 1, b'.') || self.word(at) == "only")
                });
                index > on && path
            })
        };
        !(at..self.tokens.len()).any(|index| {
            self.opens(index)
                && !is_table(index)
                // `using btree (`
                && self.word(index.saturating_sub(1)) != "using"
                && !matches!(self.word(index), "include" | "with")
                && !self.is_harmless_parenthesis(index)
        })
    }

    /// `set time_zone = '+00:00'`, `set @id = 5` and others that have nothing to do with names.
    fn sets_harmless(&self) -> bool {
        // A function could do anything, and behind a comma comes another setting.
        if self
            .tokens
            .iter()
            .any(|token| token.is(b'(') || token.is(b','))
        {
            return false;
        }
        let at = match self.word(1) {
            "session" | "local" => 2,
            _ => 1,
        };
        let Some(token) = self.tokens.get(at) else {
            return false;
        };
        if token.kind != Kind::Param {
            return is_harmless_setting(self.word(at))
                || self.word(at) == "time" && self.word(at + 1) == "zone";
        }
        let name = self.text_of(token).to_ascii_lowercase();
        match name.strip_prefix("@@") {
            Some(name) => {
                let own = ["session.", "local."];
                let bare = own.iter().find_map(|its| name.strip_prefix(its));
                is_harmless_setting(bare.unwrap_or(name))
            }
            None => name.starts_with('@'),
        }
    }

    /// `alter session set nls_date_format = 'YYYY'`. Oracle takes several with only a blank between
    /// them, so each has to be known.
    fn alters_session(&self) -> bool {
        const FIRST: usize = 3;
        let count = self.tokens.len();
        self.dialect == Dialect::Oracle
            && self.word(1) == "session"
            && self.word(2) == "set"
            && count > FIRST
            && (count - FIRST).is_multiple_of(3)
            && (FIRST..count).step_by(3).all(|at| {
                is_harmless_setting(self.word(at))
                    && self.is(at + 1, b'=')
                    && !matches!(self.tokens[at + 2].kind, Kind::Symbol(_))
            })
    }

    fn text_of(&self, token: &Token) -> &str {
        &self.text[token.start..token.end]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite};

    #[test]
    fn what_can_give_a_name_another_meaning_is_noticed() {
        for (kind, sql) in [
            (Mysql, "use other"),
            (Mysql, "USE `other`;"),
            (Mysql, "create temporary table t (id int)"),
            (Mysql, "drop temporary table t"),
            (Mysql, "create table t (id int)"),
            (Mysql, "alter table t rename to u"),
            (Mysql, "call anything()"),
            (Mysql, "do f()"),
            (Mysql, "select my_function(1)"),
            (Mysql, "insert into t (id) values (my_function(1))"),
            (
                Mysql,
                "insert into t (id) values (1) on duplicate key update a = f(1)",
            ),
            (Mysql, "delete from t where f (id) = 1"),
            (Mysql, "select f() into @x"),
            (Mysql, "select id from t where f() = 1 for update"),
            (Mysql, "select id from t where f() = 1 for share"),
            (Mysql, "select id from t where f() = 1 lock in share mode"),
            (Mysql, "(select f()) for update"),
            (Mysql, "analyze select f()"),
            (Mysql, "analyze format=json update t set a = f()"),
            (Mysql, "load data infile 'x' into table t set a = f()"),
            (Mysql, "set @x = my_function()"),
            (Mysql, "set @x = 1, sql_mode = 'ANSI_QUOTES'"),
            (Mysql, "set @@sql_mode = 'ANSI_QUOTES'"),
            (Mysql, "set @@session.sql_mode = 'ANSI_QUOTES'"),
            (Mysql, "set @@global.autocommit = 1"),
            (Mysql, "set /*!50000 sql_mode = 'ANSI', */ autocommit = 1"),
            (Mysql, "set statement max_statement_time = 1 for select f()"),
            (Postgres, "set search_path = other"),
            (Postgres, "SET LOCAL \"search_path\" TO other"),
            (Postgres, "set schema 'other'"),
            (Postgres, "set role other"),
            (Postgres, "set session authorization other"),
            (Postgres, "reset all"),
            (Postgres, "reset search_path"),
            (Postgres, "reset role"),
            (Postgres, "discard all"),
            (Postgres, "select set_config('search_path', 'other', false)"),
            (Postgres, "select * into temp t from other.t"),
            (Postgres, "create temp table t as select 1"),
            (Postgres, "do $$ begin end $$"),
            (Postgres, "alter table t rename to u"),
            (Postgres, "insert into t values (f())"),
            (Postgres, "insert into t (id) select shop.f(1)"),
            (Postgres, "update t set a = f(b) where id in (1, 2)"),
            (
                Postgres,
                "with x as (delete from t returning f(id)) select * from x",
            ),
            (Postgres, "select count(*) from t where f() = 1 for update"),
            (Postgres, "explain analyze insert into t (id) values (f())"),
            (Postgres, "explain (analyze) update t set a = f()"),
            (Postgres, "copy (select f()) to stdout"),
            (Postgres, "create index i on t (f(name))"),
            (Postgres, "create index i on t (id) where shop.f(id)"),
            (Postgres, "create schema s create index i on t (id)"),
            (Oracle, "alter session set current_schema = other"),
            (
                Oracle,
                "alter session set nls_date_format = 'YYYY' current_schema = other",
            ),
            (
                Oracle,
                "alter session set current_schema = other nls_date_format = 'YYYY'",
            ),
            (Oracle, "alter session set edition = other"),
            (Oracle, "alter session set nls_date_format"),
            (Oracle, "alter session enable parallel query"),
            (Oracle, "begin anything; end;"),
            (Oracle, "create private temporary table ora$ptt_t (id int)"),
            (Oracle, "create or replace synonym s for other"),
            (Oracle, "select id from t where f() = 1 for update"),
            (Oracle, "select f from dual for update"),
            (
                Oracle,
                "merge into t using u on (t.id = u.id) when matched then update set a = p.f(1)",
            ),
            (Oracle, "create index i on t (f(name))"),
            (Sqlite, "attach 'x.db' as x"),
            (Sqlite, "create temp table t (id int)"),
            (Redis, "# the other one\n SELECT 2"),
            (Redis, "swapdb 0 1"),
        ] {
            assert!(!keeps_names(sql, kind), "{kind:?}: {sql}");
        }
    }

    #[test]
    fn what_has_nothing_to_do_with_names_keeps_them() {
        for (kind, sql) in [
            (Mysql, "select * from t"),
            (Mysql, "insert into t values (1)"),
            (
                Mysql,
                "insert into t (id, name) values (1, concat('a', 'b'))",
            ),
            (
                Mysql,
                "insert ignore into `t` (id) values (1) on duplicate key update a = values(a)",
            ),
            (Mysql, "replace t (id) values (1)"),
            (Mysql, "select id from t where id in (1, 2) for update"),
            (Mysql, "select max(id) into @x from t"),
            (Mysql, "(select id from t) for update"),
            (Mysql, "set @x = 5;"),
            (Mysql, "set @x := 'a'"),
            (Mysql, "set time_zone = '+00:00'"),
            (Mysql, "set sql_safe_updates = 0"),
            (Mysql, "SET autocommit = 1"),
            (
                Mysql,
                "set session transaction isolation level read committed",
            ),
            (
                Mysql,
                "set @@session.optimizer_switch = 'mrr=on,mrr_cost_based=off'",
            ),
            (Mysql, "set session sort_buffer_size = 1000000"),
            (Mysql, "analyze table orders, customers"),
            (Mysql, "analyze local table orders"),
            (Mysql, "create index by_total on orders (total);"),
            (Mysql, "create index by_name on orders (name(10))"),
            (Mysql, "drop index by_total on orders"),
            (Mysql, "truncate table t"),
            (Postgres, "update t set a = lower(b)"),
            (
                Postgres,
                "insert into shop.orders (id, name) values (1, lower('A')), (2, 'b')",
            ),
            (
                Postgres,
                "insert into t (id) values (1) on conflict (id) do update set (a, b) = (1, 2)",
            ),
            (
                Postgres,
                "insert into t (id) select count(*) from u where id in (1, 2) returning (id)",
            ),
            (
                Postgres,
                "update t set a = coalesce(b, 1) where (id = 1) and not exists (select 1)",
            ),
            (Postgres, "select id from t for update skip locked"),
            (Postgres, "explain analyze insert into t (id) values (1)"),
            (Postgres, "explain (analyze, buffers) delete from t"),
            (Postgres, "copy t (a, b) from stdin"),
            (Postgres, "copy (select count(*) from t) to stdout"),
            (Postgres, "set timezone to 'UTC'"),
            (Postgres, "set time zone 'UTC'"),
            (Postgres, "set local statement_timeout = 5"),
            (Postgres, "set work_mem = '64MB'"),
            (Postgres, "set enable_seqscan = off"),
            (Postgres, "reset enable_seqscan"),
            (Postgres, "analyze"),
            (Postgres, "vacuum (analyze) shop.orders (id, name)"),
            (Postgres, "create index on orders (customer_id)"),
            (
                Postgres,
                "create unique index concurrently if not exists i on only shop.orders \
                 using btree (lower(name), id desc) include (total) with (fillfactor = 70) \
                 where (total > 0)",
            ),
            (Postgres, "drop index concurrently if exists a, shop.b"),
            (Oracle, "alter session set nls_date_format = 'YYYY'"),
            (
                Oracle,
                "alter session set nls_date_format = 'YYYY' optimizer_mode = first_rows_10",
            ),
            (Oracle, "create bitmap index i on shop.orders (status)"),
            (Oracle, "create index i on orders (upper(name))"),
            (Oracle, "drop index i"),
            (Oracle, "analyze table orders compute statistics"),
            (Oracle, "select id from t where id = 1 for update"),
            (
                Oracle,
                "merge into t using (select 1 id from dual) u on (t.id = u.id) \
                 when not matched then insert (id) values (u.id)",
            ),
            (Sqlite, "delete from t"),
            (Sqlite, "insert or replace into t (id) values (1)"),
            (Sqlite, "create index i on t (lower(name))"),
            (Sqlite, "analyze"),
            (Redis, "set a 1"),
            (Redis, "get a"),
        ] {
            assert!(keeps_names(sql, kind), "{kind:?}: {sql}");
        }
    }
}
