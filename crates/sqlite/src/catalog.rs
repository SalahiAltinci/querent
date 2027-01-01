//! The catalog, from the schema tables and pragmas of each attached database. The pragmas are
//! statements of their own: a view in a hostile file can't take the place of one, as it could
//! for the table functions of the same names.

use std::collections::{HashMap, HashSet};

use querent_core::{
    Error, ErrorKind,
    catalog::{
        Catalog, Check, ForeignKey, Identity, Index, IndexPart, Key, ObjectKind, ObjectPath,
        Relation, RelationColumn, RelationKind, Schema, Trigger,
    },
};
use rusqlite::{Connection, Row, types::ValueRef};

use crate::{ddl, error::from_sqlite};

/// A name that a damaged file holds need not be UTF-8.
pub fn text(row: &Row<'_>, at: usize) -> rusqlite::Result<String> {
    Ok(match row.get_ref(at)? {
        ValueRef::Null => String::new(),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes).into(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
    })
}

pub fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub fn query<T>(
    connection: &Connection,
    sql: &str,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, Error> {
    let run = || {
        let mut statement = connection.prepare(sql)?;
        statement
            .query_map([], read)?
            .collect::<rusqlite::Result<Vec<T>>>()
    };
    run().map_err(|error| from_sqlite(error, sql))
}

/// A row of a schema table.
struct Object {
    kind: String,
    name: String,
    table: String,
    sql: String,
}

fn objects(connection: &Connection, schema: &str) -> Result<Vec<Object>, Error> {
    let sql = format!(
        "select type, name, tbl_name, sql from {}.sqlite_schema order by name",
        quoted(schema)
    );
    query(connection, &sql, |row| {
        Ok(Object {
            kind: text(row, 0)?,
            name: text(row, 1)?,
            table: text(row, 2)?,
            sql: text(row, 3)?,
        })
    })
}

pub fn load(connection: &Connection, attached: &[String]) -> Result<Catalog, Error> {
    let names: Vec<String> = std::iter::once("main".to_owned())
        .chain(attached.iter().cloned())
        .collect();
    let mut schemas = Vec::new();
    for name in &names {
        schemas.push(schema(connection, name)?);
    }
    Ok(Catalog {
        server: format!("SQLite {}", rusqlite::version()),
        default_schemas: names,
        schemas,
        ..Catalog::default()
    })
}

fn schema(connection: &Connection, schema: &str) -> Result<Schema, Error> {
    let objects = objects(connection, schema)?;
    let by_name: HashMap<(&str, &str), &Object> = objects
        .iter()
        .map(|object| ((object.kind.as_str(), object.name.as_str()), object))
        .collect();
    // The name of the table is as the trigger writes it, which can be in other capitals.
    let mut triggers: HashMap<String, Vec<Trigger>> = HashMap::new();
    for object in objects.iter().filter(|object| object.kind == "trigger") {
        let table = object.table.to_ascii_lowercase();
        triggers.entry(table).or_default().push(Trigger {
            name: object.name.clone(),
            action: ddl::trigger(&object.sql),
        });
    }
    let estimates = estimates(connection, schema)?;
    // Without the tables that a virtual table keeps for itself.
    let listed = query(
        connection,
        &format!("pragma {}.table_list", quoted(schema)),
        |row| Ok((text(row, 1)?, text(row, 2)?, row.get::<_, bool>(4)?)),
    )?;
    let mut relations = Vec::new();
    let mut shadows = HashSet::new();
    for (name, kind, without_rowid) in listed {
        if kind == "shadow" {
            shadows.insert(name);
            continue;
        }
        if name.starts_with("sqlite_") {
            continue;
        }
        let object = by_name
            .get(&("table", name.as_str()))
            .or_else(|| by_name.get(&("view", name.as_str())));
        let sql = object.map_or("", |object| &object.sql);
        let mut relation = Relation {
            name: name.clone(),
            kind: if kind == "view" {
                RelationKind::View
            } else {
                RelationKind::Table
            },
            row_estimate: estimates.get(&name).copied(),
            triggers: triggers
                .remove(&name.to_ascii_lowercase())
                .unwrap_or_default(),
            ..Relation::default()
        };
        if kind == "virtual" {
            relation.comment = Some("virtual table".to_owned());
        }
        let parsed = if kind == "view" || kind == "virtual" {
            ddl::Table::default()
        } else {
            ddl::table(sql)
        };
        match columns(connection, schema, &mut relation, &parsed, without_rowid) {
            Ok(()) => {}
            Err(error) if stops(&error) => return Err(error),
            // A view of a table that is gone, or a module that this SQLite doesn't have.
            Err(error) => relation.comment = Some(format!("can't be read: {}", error.message)),
        }
        relation.checks = parsed
            .checks
            .into_iter()
            .map(|(name, expression)| Check { name, expression })
            .collect();
        if kind != "view" && kind != "virtual" {
            let found = indexes(connection, schema, &mut relation, &by_name)
                .and_then(|()| foreign_keys(connection, schema, &mut relation));
            match found {
                Err(error) if stops(&error) => return Err(error),
                Err(error) => relation.comment = Some(format!("can't be read: {}", error.message)),
                Ok(()) => {}
            }
        }
        relations.push(relation);
    }
    point_to_names(&mut relations);
    relations.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Schema {
        name: schema.to_owned(),
        relations,
        ..Schema::default()
    })
}

fn stops(error: &Error) -> bool {
    matches!(error.kind, ErrorKind::Cancelled | ErrorKind::Timeout)
        || error.code.as_deref() == Some("SQLITE_BUSY")
}

/// What `analyze` has counted, if it has ever run.
fn estimates(connection: &Connection, schema: &str) -> Result<HashMap<String, u64>, Error> {
    let exists = format!(
        "select 1 from {}.sqlite_schema where name = 'sqlite_stat1' and type = 'table'",
        quoted(schema)
    );
    if query(connection, &exists, |_| Ok(()))?.is_empty() {
        return Ok(HashMap::new());
    }
    let sql = format!("select tbl, stat from {}.sqlite_stat1", quoted(schema));
    let rows = query(connection, &sql, |row| Ok((text(row, 0)?, text(row, 1)?)))?;
    let estimate = |(table, stat): (String, String)| {
        let rows = stat.split(' ').next()?.parse().ok()?;
        Some((table, rows))
    };
    Ok(rows.into_iter().filter_map(estimate).collect())
}

fn columns(
    connection: &Connection,
    schema: &str,
    relation: &mut Relation,
    parsed: &ddl::Table,
    without_rowid: bool,
) -> Result<(), Error> {
    let sql = format!(
        "pragma {}.table_xinfo({})",
        quoted(schema),
        quoted(&relation.name)
    );
    let rows = query(connection, &sql, |row| {
        let default = match row.get_ref(4)? {
            ValueRef::Null => None,
            _ => Some(text(row, 4)?),
        };
        Ok((
            text(row, 1)?,
            text(row, 2)?,
            row.get::<_, bool>(3)?,
            default,
            row.get::<_, u32>(5)?,
            row.get::<_, u32>(6)?,
        ))
    })?;
    let mut key: Vec<(u32, String, String)> = Vec::new();
    for (name, type_name, not_null, default, in_key, hidden) in rows {
        // Hidden columns of virtual tables aren't part of `select *`.
        if hidden == 1 {
            continue;
        }
        if in_key > 0 {
            key.push((in_key, name.clone(), type_name.clone()));
        }
        let generated = (hidden >= 2).then(|| {
            let found = parsed
                .generated
                .iter()
                .find(|(column, _)| column.eq_ignore_ascii_case(&name));
            found.map_or_else(String::new, |(_, expression)| expression.clone())
        });
        relation.columns.push(RelationColumn {
            nullable: !not_null && !(without_rowid && in_key > 0),
            name,
            type_name,
            default,
            generated,
            ..RelationColumn::default()
        });
    }
    key.sort();
    // Such a column is another name for the number of the row.
    if let [(_, name, type_name)] = key.as_slice()
        && !without_rowid
        && type_name.eq_ignore_ascii_case("integer")
        && let Some(column) = relation.columns.iter_mut().find(|c| &c.name == name)
    {
        column.nullable = false;
        column.identity = Some(Identity::ByDefault);
    }
    if !key.is_empty() {
        relation.primary_key = Some(Key {
            name: None,
            columns: key.into_iter().map(|(_, name, _)| name).collect(),
        });
    }
    Ok(())
}

fn indexes(
    connection: &Connection,
    schema: &str,
    relation: &mut Relation,
    objects: &HashMap<(&str, &str), &Object>,
) -> Result<(), Error> {
    let sql = format!(
        "pragma {}.index_list({})",
        quoted(schema),
        quoted(&relation.name)
    );
    let mut list = query(connection, &sql, |row| {
        Ok((text(row, 1)?, row.get::<_, bool>(2)?, text(row, 3)?))
    })?;
    list.sort();
    for (name, unique, origin) in list {
        let sql = format!("pragma {}.index_xinfo({})", quoted(schema), quoted(&name));
        let columns = query(connection, &sql, |row| {
            Ok((row.get::<_, i64>(1)?, text(row, 2)?, row.get::<_, bool>(5)?))
        })?;
        let source = objects.get(&("index", name.as_str()));
        let (written, condition) = ddl::index(source.map_or("", |object| &object.sql));
        let parts: Vec<IndexPart> = columns
            .into_iter()
            .filter(|(_, _, is_key)| *is_key)
            .enumerate()
            .map(|(at, (number, column, _))| {
                // -2 is an expression, -1 the number of the row.
                if number == -2 {
                    IndexPart::Expression(written.get(at).cloned().unwrap_or_default())
                } else if number == -1 {
                    IndexPart::Column("rowid".to_owned())
                } else {
                    IndexPart::Column(column)
                }
            })
            .collect();
        if origin == "u" {
            let columns = parts.iter().filter_map(|part| match part {
                IndexPart::Column(column) => Some(column.clone()),
                IndexPart::Expression(_) => None,
            });
            relation.unique_keys.push(Key {
                name: None,
                columns: columns.collect(),
            });
        }
        relation.indexes.push(Index {
            name,
            unique,
            parts,
            condition,
            method: None,
        });
    }
    Ok(())
}

fn foreign_keys(
    connection: &Connection,
    schema: &str,
    relation: &mut Relation,
) -> Result<(), Error> {
    let sql = format!(
        "pragma {}.foreign_key_list({})",
        quoted(schema),
        quoted(&relation.name)
    );
    let mut rows = query(connection, &sql, |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            text(row, 2)?,
            text(row, 3)?,
            text(row, 4)?,
            text(row, 5)?,
            text(row, 6)?,
        ))
    })?;
    // SQLite counts the keys from the last one.
    rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut before = None;
    for (id, _, target, from, to, on_update, on_delete) in rows {
        let action = |action: String| (action != "NO ACTION").then_some(action);
        if before != Some(id) {
            before = Some(id);
            relation.foreign_keys.push(ForeignKey {
                target_schema: schema.to_owned(),
                target_relation: target,
                on_update: action(on_update),
                on_delete: action(on_delete),
                ..ForeignKey::default()
            });
        }
        if let Some(key) = relation.foreign_keys.last_mut() {
            key.columns.push(from);
            // Empty when the key is written without columns.
            if !to.is_empty() {
                key.target_columns.push(to);
            }
        }
    }
    Ok(())
}

/// SQLite keeps what a key points to as it was written, in any case. Here it gets the names that the
/// table and its columns have. A key without target columns points to the primary key.
fn point_to_names(relations: &mut [Relation]) {
    let targets: HashMap<String, (String, Vec<String>, Vec<String>)> = relations
        .iter()
        .map(|relation| {
            let key = relation.primary_key.as_ref();
            let key = key.map_or_else(Vec::new, |key| key.columns.clone());
            let columns = relation.columns.iter().map(|column| column.name.clone());
            (
                relation.name.to_ascii_lowercase(),
                (relation.name.clone(), key, columns.collect()),
            )
        })
        .collect();
    for key in relations.iter_mut().flat_map(|r| &mut r.foreign_keys) {
        // SQLite also takes a key to a table that isn't there.
        let Some((name, primary, columns)) = targets.get(&key.target_relation.to_ascii_lowercase())
        else {
            continue;
        };
        key.target_relation.clone_from(name);
        if key.target_columns.is_empty() {
            key.target_columns.clone_from(primary);
        }
        for target in &mut key.target_columns {
            if let Some(column) = columns.iter().find(|it| it.eq_ignore_ascii_case(target)) {
                target.clone_from(column);
            }
        }
    }
}

/// The statements as the file keeps them. For a table with its indexes and triggers.
pub fn definition(connection: &Connection, path: &ObjectPath) -> Result<String, Error> {
    let not_found = || {
        Error::new(
            ErrorKind::NotFound,
            format!("there is no `{}` in `{}`", path.name, path.schema),
        )
    };
    let kinds: &[&str] = match path.kind {
        ObjectKind::Relation => &["table", "view"],
        ObjectKind::Index => &["index"],
        ObjectKind::Trigger => &["trigger"],
        ObjectKind::Routine | ObjectKind::Type | ObjectKind::Sequence => return Err(not_found()),
    };
    let objects = objects(connection, &path.schema)
        .map_err(|error| if stops(&error) { error } else { not_found() })?;
    let found = objects
        .iter()
        .find(|object| kinds.contains(&object.kind.as_str()) && object.name == path.name)
        .ok_or_else(not_found)?;
    if found.sql.is_empty() {
        return Ok(format!(
            "-- SQLite makes `{}` itself, for a constraint of `{}`.\n",
            found.name, found.table
        ));
    }
    let mut definition = format!("{};\n", found.sql);
    if path.kind == ObjectKind::Relation {
        for other in &objects {
            if other.table == found.name
                && matches!(other.kind.as_str(), "index" | "trigger")
                && !other.sql.is_empty()
            {
                definition += &format!("\n{};\n", other.sql);
            }
        }
    }
    Ok(definition)
}
