//! Another order for the rows of a result, and only those with a condition.
//!
//! If all rows are here, the engine sorts them itself and asks nobody. Otherwise the database has
//! to, and a condition is always for the database. Then the statement of the result runs once more
//! with something around it, but only if it certainly just reads.

use std::sync::Arc;

use querent_core::{Cell, DatabaseKind, Error, ErrorKind, RowOrder, StatementClass};
use querent_protocol::{
    RpcError, code,
    methods::{CompleteConditionResult, ConditionItem},
};
use querent_sql::{
    Around, Arrangement, Dialect, ItemKind, OTHER_COLUMNS, around, classify, complete_condition,
    doubt, forgets_order, written_names,
};

use crate::{order::sorted, results::StoredResult};

/// A result that runs again with something around its statement.
pub struct Arranged {
    original: Arc<StoredResult>,
    around: Around,
    order: Option<RowOrder>,
    kind: DatabaseKind,
}

fn refused(message: impl Into<String>) -> RpcError {
    RpcError::new(code::REFUSED, message)
}

fn unsupported(message: impl Into<String>) -> RpcError {
    Error::new(ErrorKind::Unsupported, message).into()
}

/// The same rows in the order of a column, or as the database has sent them. `code::REFUSED` means
/// that only the database can do it.
pub fn sort(
    result: &StoredResult,
    order: Option<RowOrder>,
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
    let places = sorted(rows, column, order, kind, |row| result.place(row)).ok_or_else(|| {
        refused(format!(
            "the times in `{}` are written in a way that can mean several, so the engine can't \
             sort them",
            column.name
        ))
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
        return Err(unsupported(
            "the statement would have to run once more, and it may change something",
        ));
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
    /// [`depends_on_server`].
    pub fn new(
        original: Arc<StoredResult>,
        filter: Option<&str>,
        order: Option<RowOrder>,
        rows: usize,
        kind: DatabaseKind,
        is_mariadb: bool,
    ) -> Result<Self, RpcError> {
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
        Ok(Self {
            original,
            around,
            order,
            kind,
        })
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
        // A server that only repeats the name of the table in the statement says nothing here.
        let knows_tables = self.kind != DatabaseKind::Mysql;
        let mut pairs = original.columns.iter().zip(&ran.columns);
        let is_moved = knows_tables
            && pairs.any(|(before, now)| {
                before.source.is_some() && now.source.is_some() && before.source != now.source
            });
        let is_elsewhere =
            original.schema.is_some() && ran.schema.is_some() && original.schema != ran.schema;
        if ran.columns.len() != original.columns.len() {
            return Err(Error::new(ErrorKind::Statement, OTHER_COLUMNS));
        } else if is_moved || is_elsewhere {
            let what = if is_moved {
                "the statement reads from other tables"
            } else {
                "the session has another current schema"
            };
            let message =
                format!("{what} by now than when these rows were read. Run it again first");
            return Err(Error::new(ErrorKind::Statement, message));
        }
        ran.statement.clone_from(&original.statement);
        ran.columns.clone_from(&original.columns);
        ran.may_hide |= original.may_hide;
        ran.is_sorted = self.order.is_some();
        let Some(order) = self.order.filter(|_| !ran.truncated) else {
            return Ok(ran);
        };
        // As the engine does it without a condition. Otherwise capitals, for example, would have
        // another place as soon as there is one.
        let kind = self.kind;
        tokio::task::spawn_blocking(move || sort(&ran, Some(order), kind).unwrap_or(ran))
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

/// What can be typed in a condition. `position` counts characters.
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
        chosen: found.chosen,
        items: found.items.into_iter().map(item).collect(),
    })
}
