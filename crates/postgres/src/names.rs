//! The columns of a result: names of types and tables, for which the server sends only numbers.

use std::collections::HashMap;

use fallible_iterator::FallibleIterator;
use postgres_protocol::message::backend::RowDescriptionBody;
use querent_core::{Column, ColumnSource, Error, ValueKind};

use crate::wire::{TextRow, Wire, unreadable};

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

/// The names of types as this session would write them: with the schema only if it isn't in the
/// search path. So this query, and all others here, run with the search path of the user, see
/// `Wire::query_on_any_path`.
const TYPES: &str = "\
select m.id, m.modifier, pg_catalog.format_type(m.id, m.modifier),
    (select t.typcategory from pg_catalog.pg_type t where t.oid operator(pg_catalog.=) m.id)
from rows from (
    pg_catalog.unnest($1::pg_catalog.oid[]), pg_catalog.unnest($2::pg_catalog.int4[])
) m (id, modifier)";

const SOURCES: &str = "\
select a.attrelid, a.attnum, n.nspname, c.relname, a.attname
from rows from (
    pg_catalog.unnest($1::pg_catalog.oid[]), pg_catalog.unnest($2::pg_catalog.int2[])
) s (id, number)
join pg_catalog.pg_attribute a on a.attrelid operator(pg_catalog.=) s.id
    and a.attnum operator(pg_catalog.=) s.number
join pg_catalog.pg_class c on c.oid operator(pg_catalog.=) a.attrelid
join pg_catalog.pg_namespace n on n.oid operator(pg_catalog.=) c.relnamespace";

/// What the functions return, which `psql` writes in the same way as the types.
pub const RESULTS: &str = "\
select p.oid, pg_catalog.pg_get_function_result(p.oid) from pg_catalog.pg_proc p";

/// What has a say in what becomes of the values of a table.
pub const STRUCTURE: &str = "\
select a.attnum, c.relkind, c.oid, a.attname, a.atttypid, a.atttypmod, a.attnotnull, a.attgenerated,
    a.attidentity, t.typbasetype, t.typtypmod, (
        select pg_catalog.array_agg(e.enumlabel order by e.enumsortorder)
        from pg_catalog.pg_enum e where e.enumtypid operator(pg_catalog.=) t.oid
    )
from pg_catalog.pg_attribute a
join pg_catalog.pg_type t on t.oid operator(pg_catalog.=) a.atttypid
join pg_catalog.pg_class c on c.oid operator(pg_catalog.=) a.attrelid
where a.attrelid operator(pg_catalog.=) $1::pg_catalog.text::pg_catalog.regclass
    and not a.attisdropped
order by a.attnum";

/// About the server and the session.
pub const SESSION: &str = "\
select pg_catalog.current_setting('server_version'), pg_catalog.current_setting('search_path'),
    pg_catalog.array_to_json(pg_catalog.current_schemas(true))";

pub const SET_PATH: &str = "select pg_catalog.set_config('search_path', $1, true)";

/// The numbers of tables and sequences whose names, with quotes, are in a list of JSON.
pub const TABLE_IDS: &str = "\
select pg_catalog.to_regclass(n.name)::pg_catalog.oid
from pg_catalog.json_array_elements_text($1::pg_catalog.json) with ordinality n (name, number)
order by n.number";

/// The same for types.
pub const TYPE_IDS: &str = "\
select pg_catalog.to_regtype(n.name)::pg_catalog.oid
from pg_catalog.json_array_elements_text($1::pg_catalog.json) with ordinality n (name, number)
order by n.number";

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
        for row in ask(wire, TYPES, &types).await?.unwrap_or_default() {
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
        for row in ask(wire, SOURCES, &sources).await?.unwrap_or_default() {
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

/// Types by number and modifier, where an empty modifier means that there is none.
pub async fn type_names(
    wire: &mut Wire,
    types: &[(String, String)],
) -> Result<HashMap<(String, String), String>, Error> {
    let nulls = |modifier: &String| match modifier.as_str() {
        "" => "NULL".to_owned(),
        modifier => modifier.to_owned(),
    };
    let types: Vec<_> = types.iter().map(|(id, m)| (id, nulls(m))).collect();
    let mut names = HashMap::new();
    for row in ask(wire, TYPES, &types).await?.unwrap_or_default() {
        if let [Some(id), modifier, Some(name), _] = &row[..] {
            let modifier = modifier.clone().unwrap_or_default();
            names.insert((id.clone(), modifier), name.clone());
        }
    }
    Ok(names)
}

/// Nothing when this user may not read the catalog of the server.
async fn ask<A: ToString, B: ToString>(
    wire: &mut Wire,
    sql: &str,
    pairs: &[(A, B)],
) -> Result<Option<Vec<TextRow>>, Error> {
    let list = |items: Vec<String>| format!("{{{}}}", items.join(","));
    let first = list(pairs.iter().map(|(first, _)| first.to_string()).collect());
    let second = list(pairs.iter().map(|(_, second)| second.to_string()).collect());
    wire.query_if_allowed_on_any_path(sql, &[&first, &second])
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The live tests plant objects with the names of all that the server has. This finds what
    /// nobody has planted yet, and needs no server.
    #[test]
    fn queries_on_the_path_of_the_user_name_every_schema() {
        let queries = [
            TYPES,
            SOURCES,
            RESULTS,
            TABLE_IDS,
            TYPE_IDS,
            STRUCTURE,
            SESSION,
            SET_PATH,
            LOCK_READ_ONLY,
            POWERS,
        ];
        for sql in queries {
            let rest = sql
                .replace("operator(pg_catalog.=)", "")
                .replace("operator(pg_catalog.<>)", "");
            for operator in ["=", "<", ">", "~", "||", " + ", " - ", "->"] {
                assert!(!rest.contains(operator), "{operator} in {sql}");
            }
            for (start, _) in rest.match_indices('(') {
                let word = rest[..start].rsplit([' ', '\n', '(', ',']).next().unwrap();
                // `n (name, number)` names columns.
                let safe = word.is_empty() || word.starts_with("pg_catalog.") || word == "any";
                assert!(safe, "{word}( in {sql}");
            }
            for (start, _) in rest.match_indices("::") {
                assert!(
                    rest[start + 2..].starts_with("pg_catalog."),
                    "a cast in {sql}"
                );
            }
            for word in rest.split_whitespace() {
                let hidden = [
                    "in", "case", "nullif", "between", "like", "using", "distinct",
                ];
                assert!(!hidden.contains(&word), "{word} in {sql}");
            }
        }
    }
}
