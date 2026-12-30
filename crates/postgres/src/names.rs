//! The columns of a result: names of types and tables, for which the server sends only numbers.

use std::collections::HashMap;

use fallible_iterator::FallibleIterator;
use postgres_protocol::message::backend::RowDescriptionBody;
use querent_core::{Column, ColumnSource, Error, ValueKind};

use crate::wire::{Wire, unreadable};

/// A column as the server describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    name: String,
    type_id: u32,
    type_modifier: i32,
    /// Table and number of the column, or zeros.
    source: (u32, i16),
}

/// Types of the server itself have fixed numbers. These need no question to the server, which
/// matters for `show`: a query before `set transaction` would make that fail.
const KNOWN: [(u32, &str, ValueKind); 22] = [
    (16, "boolean", ValueKind::Boolean),
    (17, "bytea", ValueKind::Binary),
    (18, "\"char\"", ValueKind::Text),
    (19, "name", ValueKind::Text),
    (20, "bigint", ValueKind::Number),
    (21, "smallint", ValueKind::Number),
    (23, "integer", ValueKind::Number),
    (25, "text", ValueKind::Text),
    (26, "oid", ValueKind::Number),
    (114, "json", ValueKind::Json),
    (700, "real", ValueKind::Number),
    (701, "double precision", ValueKind::Number),
    (1043, "character varying", ValueKind::Text),
    (1082, "date", ValueKind::Time),
    (1083, "time without time zone", ValueKind::Time),
    (1114, "timestamp without time zone", ValueKind::Time),
    (1184, "timestamp with time zone", ValueKind::Time),
    (1186, "interval", ValueKind::Time),
    (1700, "numeric", ValueKind::Number),
    (2278, "void", ValueKind::Other),
    (2950, "uuid", ValueKind::Other),
    (3802, "jsonb", ValueKind::Json),
];

const TYPES: &str = "\
select t.oid, m.modifier, pg_catalog.format_type(t.oid, m.modifier), t.typcategory
from rows from (pg_catalog.unnest($1::oid[]), pg_catalog.unnest($2::int4[])) m (id, modifier)
join pg_catalog.pg_type t on t.oid = m.id";

const SOURCES: &str = "\
select a.attrelid, a.attnum, n.nspname, c.relname, a.attname
from rows from (pg_catalog.unnest($1::oid[]), pg_catalog.unnest($2::int2[])) s (id, number)
join pg_catalog.pg_attribute a on a.attrelid = s.id
    and a.attnum = s.number
join pg_catalog.pg_class c on c.oid = a.attrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace";

/// Returns `on` if the transaction is read-only. That it is a query matters too: after it, the
/// transaction can't become read-write any more.
pub const LOCK_READ_ONLY: &str = "select pg_catalog.current_setting('transaction_read_only')";

/// Roles that a read-only transaction doesn't stop, and that this login is or can become.
pub const POWERS: &str = "\
select session_user, r.rolname, r.rolsuper, r.rolreplication from pg_catalog.pg_roles r
where (r.rolsuper or r.rolreplication or r.rolname operator(pg_catalog.=) any (array[
        'pg_execute_server_program', 'pg_write_server_files', 'pg_read_server_files'
    ]::pg_catalog.name[]))
    and pg_catalog.pg_has_role(session_user, r.oid, 'MEMBER')
order by r.rolname operator(pg_catalog.<>) session_user, r.rolname";

pub fn fields(description: &RowDescriptionBody) -> Result<Vec<Field>, Error> {
    description
        .fields()
        .map(|field| {
            Ok(Field {
                name: field.name().to_owned(),
                type_id: field.type_oid(),
                type_modifier: field.type_modifier(),
                source: (field.table_oid(), field.column_id()),
            })
        })
        .collect()
        .map_err(|error| unreadable(&error))
}

/// Asks the server for the names that aren't known here. Nothing is remembered, because tables
/// and columns can get other names, and a wrong one would be worse than a question more.
pub async fn columns(wire: &mut Wire, fields: &[Field]) -> Result<Vec<Column>, Error> {
    let types: Vec<_> = fields
        .iter()
        .filter(|field| known(field).is_none())
        .map(|field| (field.type_id, field.type_modifier))
        .collect();
    let mut names = HashMap::new();
    if !types.is_empty() {
        for row in ask(wire, TYPES, &types).await? {
            if let [Some(id), Some(modifier), Some(name), Some(category)] = &row[..] {
                let kind = kind(id, category);
                names.insert((id.clone(), modifier.clone()), (name.clone(), kind));
            }
        }
    }
    let sources: Vec<_> = fields
        .iter()
        .map(|field| field.source)
        .filter(|(table, number)| *table != 0 && *number != 0)
        .collect();
    let mut tables = HashMap::new();
    if !sources.is_empty() {
        for row in ask(wire, SOURCES, &sources).await? {
            if let [
                Some(id),
                Some(number),
                Some(schema),
                Some(relation),
                Some(column),
            ] = &row[..]
            {
                let source = ColumnSource {
                    schema: schema.clone(),
                    relation: relation.clone(),
                    column: column.clone(),
                };
                tables.insert((id.clone(), number.clone()), source);
            }
        }
    }
    let column = |field: &Field| {
        let key = (field.type_id.to_string(), field.type_modifier.to_string());
        let (type_name, kind) = names
            .get(&key)
            .cloned()
            .unwrap_or_else(|| without_asking(field));
        let source = (field.source.0.to_string(), field.source.1.to_string());
        Column {
            name: field.name.clone(),
            type_name,
            kind,
            source: tables.get(&source).cloned(),
        }
    };
    Ok(fields.iter().map(column).collect())
}

/// For the rare case that somebody has changed the table a moment ago, when it is too late for
/// questions.
pub fn columns_without_asking(fields: &[Field]) -> Vec<Column> {
    let column = |field: &Field| {
        let (type_name, kind) = without_asking(field);
        Column {
            name: field.name.clone(),
            type_name,
            kind,
            source: None,
        }
    };
    fields.iter().map(column).collect()
}

fn without_asking(field: &Field) -> (String, ValueKind) {
    known(field).unwrap_or_else(|| (format!("type {}", field.type_id), ValueKind::Other))
}

fn known(field: &Field) -> Option<(String, ValueKind)> {
    if field.type_modifier != -1 {
        return None;
    }
    let (_, name, kind) = KNOWN.iter().find(|(id, ..)| *id == field.type_id)?;
    Some(((*name).to_owned(), *kind))
}

fn kind(id: &str, category: &str) -> ValueKind {
    let known = KNOWN.iter().find(|(known, ..)| known.to_string() == id);
    if let Some((.., kind)) = known {
        return *kind;
    }
    match category {
        "N" => ValueKind::Number,
        "B" => ValueKind::Boolean,
        "D" | "T" => ValueKind::Time,
        // Texts and enums.
        "S" | "E" => ValueKind::Text,
        _ => ValueKind::Other,
    }
}

async fn ask<A: ToString, B: ToString>(
    wire: &mut Wire,
    sql: &str,
    pairs: &[(A, B)],
) -> Result<Vec<Vec<Option<String>>>, Error> {
    let list = |items: Vec<String>| format!("{{{}}}", items.join(","));
    let first = list(pairs.iter().map(|(first, _)| first.to_string()).collect());
    let second = list(pairs.iter().map(|(_, second)| second.to_string()).collect());
    wire.query(sql, &[&first, &second]).await
}
