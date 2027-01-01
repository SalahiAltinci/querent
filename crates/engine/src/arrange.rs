//! Another order for the rows of a result, and only those with a condition.
//!
//! If all rows are here, the engine sorts them itself and asks nobody. Otherwise the database has
//! to, and a condition is always for the database. Then the statement of the result runs once more
//! with something around it, but only if it certainly just reads.

use std::sync::Arc;

use querent_core::{
    Cell, DatabaseKind, Error, ErrorKind, RowOrder, StatementClass, catalog::Catalog,
};
use querent_protocol::{
    RpcError, code,
    methods::{CompleteConditionResult, ConditionItem},
};
use querent_sql::{
    Around, Arrangement, Dialect, ItemKind, OTHER_COLUMNS, OwnOrder, around, classify,
    complete_condition, doubt, forgets_order, own_order, shows_its_tables, written_names,
};

use crate::{
    order::sorted,
    results::{NamesNow, StoredResult},
};

/// A result that runs again with something around its statement.
pub struct Arranged {
    original: Arc<StoredResult>,
    around: Around,
    order: Option<RowOrder>,
    own: OwnOrder,
    kind: DatabaseKind,
    /// The columns tell which table they are from, and there is no other one.
    shows_tables: bool,
    /// What names mean by now where the result is from, or meant when that session has ended.
    there: NamesNow,
}

const MAY_CHANGE: &str = "the statement would have to run once more, and it may change something";

fn refused(message: impl Into<String>) -> RpcError {
    RpcError::new(code::REFUSED, message)
}

fn unsupported(message: impl Into<String>) -> RpcError {
    Error::new(ErrorKind::Unsupported, message).into()
}

/// How the database puts the values in order that `order` is about. Without a catalog,
/// [`OwnOrder::Unknown`] means that one is necessary.
pub fn order_of_values(
    result: &StoredResult,
    order: Option<RowOrder>,
    catalog: Option<&Catalog>,
    kind: DatabaseKind,
) -> OwnOrder {
    order
        .and_then(|order| result.columns.get(order.column))
        .map_or(OwnOrder::Usual, |column| own_order(column, catalog, kind))
}

/// The same rows in the order of a column, or as the database has sent them. `own` is the answer to
/// [`order_of_values`]. `code::REFUSED` means that only the database can do it.
pub fn sort(
    result: &StoredResult,
    order: Option<RowOrder>,
    own: &OwnOrder,
    kind: DatabaseKind,
) -> Result<StoredResult, RpcError> {
    if result.truncated {
        return Err(refused(format!(
            "only the first {} rows are here, so the engine can't sort them",
            result.len()
        )));
    }
    let Some(order) = order else {
        if result.is_sorted {
            let message = "the database has sorted these rows, so nobody knows their order without";
            return Err(refused(message));
        }
        let mut places: Vec<usize> = (0..result.len()).collect();
        places.sort_by_key(|row| result.place(*row));
        return Ok(result.in_order(&places, false));
    };
    let Some(column) = result.columns.get(order.column) else {
        let message = "this result has no such column";
        return Err(RpcError::new(code::INVALID_PARAMS, message));
    };
    let rows = result.rows(0, result.len());
    let sorted = |own| sorted(rows, column, own, order, kind, |row| result.place(row));
    let mut places = sorted(own);
    if places.is_none() && *own != OwnOrder::Usual && check(result, false, kind).is_err() {
        // The database can't sort them either, so an order by the letters is better than none.
        places = sorted(&OwnOrder::Usual);
    }
    let places = places.ok_or_else(|| {
        let name = &column.name;
        refused(match own {
            OwnOrder::Usual => format!(
                "the times in `{name}` are written in a way that can mean several, so the engine \
                 can't sort them"
            ),
            _ => format!(
                "the engine doesn't know the order of the values in `{name}`, so only the database \
                 can sort them"
            ),
        })
    })?;
    Ok(result.in_order(&places, true))
}

/// Says why nothing can go around the statement of a result, if that is so.
fn check(
    result: &StoredResult,
    has_condition: bool,
    kind: DatabaseKind,
) -> Result<Dialect, RpcError> {
    let Some(dialect) = Dialect::of(kind).filter(|_| kind != DatabaseKind::Demo) else {
        let name = match kind {
            DatabaseKind::Redis => "Redis",
            _ => "the demo database",
        };
        return Err(unsupported(if has_condition {
            format!("{name} knows no conditions, so its rows can't be filtered")
        } else {
            format!("{name} can't sort, and the engine can only when it has all rows")
        }));
    };
    // Such as `show tables`. What the order is makes no difference.
    let any = Arrangement {
        order: Some(RowOrder {
            column: 0,
            descending: false,
        }),
        ..Arrangement::default()
    };
    around(&result.statement, &result.columns, any, dialect)?;
    if classify(&result.statement, kind) != StatementClass::Read {
        return Err(unsupported(MAY_CHANGE));
    }
    Ok(dialect)
}

/// Whether it is important to know if the server is MySQL or MariaDB.
pub fn depends_on_server(
    result: &StoredResult,
    filter: Option<&str>,
    order: Option<RowOrder>,
    kind: DatabaseKind,
) -> bool {
    kind == DatabaseKind::Mysql
        && filter.is_some()
        && order.is_none()
        && forgets_order(&result.statement)
}

impl Arranged {
    /// `rows` is how many of them somebody wants to have, and `is_mariadb` the answer to
    /// [`depends_on_server`]. For the order, `own` is the one to [`order_of_values`]. `there` is how
    /// names are by now in the session of the result.
    pub fn new(
        original: Arc<StoredResult>,
        filter: Option<&str>,
        (order, own): (Option<RowOrder>, OwnOrder),
        rows: usize,
        kind: DatabaseKind,
        is_mariadb: bool,
        there: NamesNow,
    ) -> Result<Self, RpcError> {
        if filter.is_none() && order.is_none() {
            // Any statement that only reads can run as it is, also `show tables`.
            if classify(&original.statement, kind) != StatementClass::Read {
                return Err(unsupported(MAY_CHANGE));
            }
            let dialect = Dialect::of(kind).unwrap_or(Dialect::Postgres);
            let around = Around::alone(&original.statement, dialect);
            return Ok(Self::with(original, around, (order, own), kind, there));
        }
        let dialect = check(&original, filter.is_some(), kind)?;
        if order.is_some_and(|order| order.column >= original.columns.len()) {
            let message = "this result has no such column";
            return Err(RpcError::new(code::INVALID_PARAMS, message));
        }
        let wanted = Arrangement {
            condition: filter,
            order,
            // One more tells whether there are others.
            rows: Some(rows.saturating_add(1)),
            keep_order: is_mariadb && depends_on_server(&original, filter, order, kind),
        };
        let around = around(&original.statement, &original.columns, wanted, dialect)?;
        if classify(&around.text, kind) != StatementClass::Read {
            return Err(doubt(filter.unwrap_or_default(), &around, kind).into());
        }
        Ok(Self::with(original, around, (order, own), kind, there))
    }

    fn with(
        original: Arc<StoredResult>,
        around: Around,
        (order, own): (Option<RowOrder>, OwnOrder),
        kind: DatabaseKind,
        there: NamesNow,
    ) -> Self {
        // MySQL calls a temporary table as the one that it hides, and Oracle says nothing at all.
        let shows_tables = matches!(kind, DatabaseKind::Postgres | DatabaseKind::Sqlite)
            && Dialect::of(kind).is_some_and(|dialect| {
                shows_its_tables(&original.columns, &original.statement, dialect)
            })
            // Another file can be attached under the same name.
            && (kind != DatabaseKind::Sqlite
                || original.columns.iter().all(|column| {
                    let source = column.source.as_ref();
                    source.is_none_or(|source| matches!(source.schema.as_str(), "main" | "temp"))
                }));
        Self {
            original,
            around,
            order,
            own,
            kind,
            shows_tables,
            there,
        }
    }

    /// Refuses to run where the statement can mean other tables than when its rows were read, and
    /// nobody would see it. `here` is how it is in the session that is about to run it.
    pub fn check_names(&self, here: &NamesNow) -> Result<(), Error> {
        let before = self.original.names;
        let is_same = here.names == before
            // A new session begins with the first meaning of each name. That is still the one of
            // the rows if nothing has happened to it in theirs, also not after they were read: a
            // `create synonym` stays.
            || before.changes == 0 && here.names.changes == 0 && self.there.names.changes == 0;
        if self.shows_tables || is_same {
            return Ok(());
        }
        let last = here.last.as_ref().or(self.there.last.as_ref());
        let last = last.map_or("something", String::as_str);
        let message = if here.names.session == before.session {
            format!(
                "{last} has run in this session since these rows were read, and can have changed \
                 which table a name means. Run the statement again first"
            )
        } else {
            format!(
                "these rows are from an earlier session, and {last} has run in one of the two, which \
                 can have changed which table a name means. Run the statement again first"
            )
        };
        Err(Error::new(ErrorKind::Statement, message))
    }

    pub fn text(&self) -> &str {
        &self.around.text
    }

    pub fn explain(&self, error: Error) -> Error {
        self.around.explain(error)
    }

    /// Makes what has come back a result of the original statement, so that whatever needs to know
    /// where the rows are from goes by that.
    pub async fn finish(self, mut ran: StoredResult) -> Result<StoredResult, Error> {
        let original = &self.original;
        let mut pairs = original.columns.iter().zip(&ran.columns);
        // For a `union`, SQLite names another one of its tables each time.
        let is_moved = (self.shows_tables || self.kind == DatabaseKind::Postgres)
            && pairs.any(|(before, now)| {
                let knows_both = before.source.is_some() && now.source.is_some();
                (self.shows_tables || knows_both) && before.source != now.source
            });
        if ran.columns.len() != original.columns.len() {
            return Err(Error::new(ErrorKind::Statement, OTHER_COLUMNS));
        } else if is_moved {
            let message = "the statement reads from other tables by now than when these rows were \
                           read. Run it again first";
            return Err(Error::new(ErrorKind::Statement, message));
        }
        ran.statement.clone_from(&original.statement);
        ran.columns.clone_from(&original.columns);
        ran.is_sorted = self.order.is_some();
        let Some(order) = self.order.filter(|_| !ran.truncated) else {
            return Ok(ran);
        };
        // As the engine does it without a condition. Otherwise capitals, for example, would have
        // another place as soon as there is one. What the engine can't sort stays as it is.
        let (kind, own) = (self.kind, self.own);
        tokio::task::spawn_blocking(move || sort(&ran, Some(order), &own, kind).unwrap_or(ran))
            .await
            .map_err(|_| {
                let message = "a part of the engine crashed while it sorted the rows";
                Error::new(ErrorKind::Internal, message)
            })
    }
}

/// A condition for the value at a place, which somebody goes on writing.
pub fn condition(
    result: &StoredResult,
    row: usize,
    column: usize,
    kind: DatabaseKind,
) -> Result<String, RpcError> {
    let dialect = check(result, true, kind)?;
    let names = written_names(&result.columns, dialect);
    let (Some(about), Some(name)) = (result.columns.get(column), names.get(column)) else {
        let message = "this result has no such column";
        return Err(RpcError::new(code::INVALID_PARAMS, message));
    };
    let Some(cell) = result.rows(row, 1).first().and_then(|row| row.get(column)) else {
        // Without rows, or for a new one.
        return Ok(format!("{name} = "));
    };
    let is_cut = matches!(cell, Cell::Cut { .. });
    let text = querent_sql::condition(about, name, cell.as_str(), is_cut, kind);
    Ok(text.unwrap_or_else(|| format!("{name} = ")))
}

/// What can be typed in a condition. `position` counts characters, and so does the answer.
pub fn complete(
    result: &StoredResult,
    text: &str,
    position: usize,
    kind: DatabaseKind,
) -> Result<CompleteConditionResult, RpcError> {
    let dialect = check(result, true, kind)?;
    let bytes = text
        .char_indices()
        .nth(position)
        .map_or(text.len(), |(at, _)| at);
    let found = complete_condition(
        &result.statement,
        &result.columns,
        text,
        bytes,
        dialect,
        None,
    );
    let item = |item: querent_sql::Item| ConditionItem {
        kind: match item.kind {
            ItemKind::Keyword => "keyword",
            ItemKind::Schema => "schema",
            ItemKind::Table => "table",
            ItemKind::View => "view",
            ItemKind::Alias => "alias",
            ItemKind::Column => "column",
            ItemKind::Function => "function",
            ItemKind::Type => "type",
            ItemKind::Condition => "condition",
        }
        .to_owned(),
        wants_arguments: item.wants_arguments,
        label: item.label,
        detail: item.detail,
        insert: item.insert,
    };
    Ok(CompleteConditionResult {
        start: text[..found.replace.start].chars().count(),
        end: text[..found.replace.end].chars().count(),
        items: found.items.into_iter().map(item).collect(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::results::{Collector, Names};

    /// How names are in a session after so many changes.
    fn after(session: u64, changes: u64) -> NamesNow {
        NamesNow {
            names: Names { session, changes },
            last: (changes > 0).then(|| format!("`use x{changes}`")),
        }
    }

    /// For rows from the session 1, which were read after `read` changes of it.
    fn check(read: u64, there: u64, here: NamesNow) -> Result<(), String> {
        let mut original = Collector::default().into_result("select 1", None, 10, None);
        original.names = after(1, read).names;
        let own = (None, OwnOrder::Usual);
        let kind = DatabaseKind::Mysql;
        let there = after(1, there);
        let arranged = Arranged::new(Arc::new(original), None, own, 10, kind, false, there);
        let checked = arranged
            .unwrap_or_else(|_| panic!("refused"))
            .check_names(&here);
        checked.map_err(|error| error.message)
    }

    #[test]
    fn a_statement_runs_again_only_while_its_names_mean_the_same() {
        assert_eq!(check(0, 0, after(1, 0)), Ok(()));
        assert_eq!(check(3, 3, after(1, 3)), Ok(()));
        let message = check(3, 4, after(1, 4)).unwrap_err();
        assert!(
            message.starts_with("`use x4` has run in this session"),
            "{message}"
        );

        // In a new session.
        assert_eq!(check(0, 0, after(2, 0)), Ok(()));
        for (read, there, here, culprit) in [
            (0, 0, 1, "`use x1`"),
            // What has changed for good is the same in the new one.
            (0, 2, 0, "`use x2`"),
            (2, 2, 0, "`use x2`"),
            (2, 2, 2, "`use x2`"),
        ] {
            let message = check(read, there, after(2, here)).unwrap_err();
            assert!(
                message.contains(&format!("earlier session, and {culprit}")),
                "{message}"
            );
        }
    }
}
