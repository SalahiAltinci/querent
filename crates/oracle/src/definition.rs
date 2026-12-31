//! Definitions of objects as statements that create them again.
//!
//! `dbms_metadata` writes them, but only for objects of the own schema, or for users with the
//! role `select_catalog_role`. It also needs to write, so it doesn't work for users that are
//! read-only. An agent should have neither, so for them the driver puts the definition together
//! from the catalog.

use querent_core::{
    Error, ErrorKind,
    catalog::{IndexPart, Key, ObjectKind, ObjectPath, Relation, RelationKind},
};

use crate::{
    call::Bind,
    catalog::{Only, Path, load_relations, package_of, row_of, text},
    names::{literal, quoted},
    server::{Rows, Server, Whose},
};

/// Without storage details, and with an end after each statement.
const SETTINGS: &str = "\
begin
  sys.dbms_metadata.set_transform_param(sys.dbms_metadata.session_transform, 'DEFAULT', true);
  sys.dbms_metadata.set_transform_param(
    sys.dbms_metadata.session_transform, 'SEGMENT_ATTRIBUTES', false);
  sys.dbms_metadata.set_transform_param(sys.dbms_metadata.session_transform, 'STORAGE', false);
  sys.dbms_metadata.set_transform_param(sys.dbms_metadata.session_transform, 'TABLESPACE', false);
  sys.dbms_metadata.set_transform_param(
    sys.dbms_metadata.session_transform, 'SQLTERMINATOR', true);
end;";
/// The user may have settings of their own for later.
const SETTINGS_BACK: &str = "\
begin
  sys.dbms_metadata.set_transform_param(sys.dbms_metadata.session_transform, 'DEFAULT', true);
end;";

const PUT_TOGETHER: &str = "\
-- Put together from the catalog, because dbms_metadata doesn't work for this login. Details such
-- as partitions may be missing.
";

/// Something that has a definition of its own.
struct Object {
    /// As in `all_objects`.
    kind: String,
    path: Path,
}

pub async fn load(server: &mut Server, path: &ObjectPath) -> Result<String, Error> {
    let object = match path.kind {
        ObjectKind::Index | ObjectKind::Trigger => find_part(server, path).await?,
        _ => find(server, path).await?,
    };
    let has_metadata = done(server.block(Whose::Driver, SETTINGS, &[]).await)?.is_some();
    let result = define(server, &object, path, has_metadata).await;
    if has_metadata {
        done(server.block(Whose::Driver, SETTINGS_BACK, &[]).await)?;
    }
    let mut definition = result?;
    definition.truncate(definition.trim_end().len());
    definition.push('\n');
    Ok(definition)
}

/// Only an error that ends the session is one here. Everything else means that there is no
/// answer for this login.
fn done<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if matches!(error.kind, ErrorKind::Lost | ErrorKind::Cancelled) => Err(error),
        Err(_) => Ok(None),
    }
}

async fn find(server: &mut Server, path: &ObjectPath) -> Result<Object, Error> {
    let package = path.signature.as_deref().and_then(package_of);
    let name = package.unwrap_or(&path.name);
    // In the order in which they matter: a materialized view is also a table.
    let kinds: &[&str] = match path.kind {
        ObjectKind::Relation => &["MATERIALIZED VIEW", "TABLE", "VIEW", "SYNONYM"],
        ObjectKind::Routine => &["FUNCTION", "PROCEDURE", "PACKAGE", "SYNONYM"],
        ObjectKind::Type => &["TYPE", "PACKAGE", "DOMAIN", "SYNONYM"],
        ObjectKind::Sequence => &["SEQUENCE", "SYNONYM"],
        _ => &[],
    };
    let found = server
        .ask(
            "select object_type from sys.all_objects where owner = :1 and object_name = :2",
            &[Bind::Text(&path.schema), Bind::Text(name)],
        )
        .await?;
    let found: Vec<String> = found.into_iter().flatten().flatten().collect();
    let kind = kinds.iter().find(|kind| found.iter().any(|f| f == *kind));
    let kind = kind.ok_or_else(|| not_found(path))?;
    Ok(Object {
        kind: (*kind).to_owned(),
        path: (path.schema.clone(), name.to_owned()),
    })
}

/// Indexes and triggers can be in another schema than their table. An index that belongs to a
/// key is defined by this key.
async fn find_part(server: &mut Server, path: &ObjectPath) -> Result<Object, Error> {
    let query = if path.kind == ObjectKind::Trigger {
        "select 'TRIGGER', owner, trigger_name, table_name from sys.all_triggers \
         where table_owner = :1 and trigger_name = :2"
    } else {
        "select case when c.constraint_name is null then 'INDEX' else 'CONSTRAINT' end, \
         nvl(c.owner, i.owner), nvl(c.constraint_name, i.index_name), i.table_name \
         from sys.all_indexes i left join sys.all_constraints c on c.owner = i.table_owner \
         and c.table_name = i.table_name and c.index_name = i.index_name \
         and nvl(c.index_owner, c.owner) = i.owner and c.constraint_type in ('P', 'U') \
         where i.table_owner = :1 and i.index_name = :2"
    };
    let binds = [Bind::Text(&path.schema), Bind::Text(&path.name)];
    for row in server.ask(query, &binds).await? {
        let [kind, owner, name, table] = row_of(row)?;
        if path.relation.is_none() || path.relation == table {
            return Ok(Object {
                kind: text(kind),
                path: (text(owner), text(name)),
            });
        }
    }
    Err(not_found(path))
}

fn not_found(path: &ObjectPath) -> Error {
    Error::new(
        ErrorKind::NotFound,
        format!(
            "there is no such object as {}.{}, or this login may not see it",
            path.schema, path.name
        ),
    )
}

async fn define(
    server: &mut Server,
    object: &Object,
    path: &ObjectPath,
    has_metadata: bool,
) -> Result<String, Error> {
    let own = if has_metadata {
        metadata(server, &object.kind, &object.path).await?
    } else {
        None
    };
    match (object.kind.as_str(), own) {
        ("TABLE" | "VIEW" | "MATERIALIZED VIEW", own) => relation(server, object, own).await,
        (_, Some(own)) => Ok(own),
        ("INDEX" | "CONSTRAINT", None) => {
            let table = path.relation.clone().unwrap_or_default();
            let table = (path.schema.clone(), table);
            let relation = one_relation(server, &table).await?;
            let part = relation.and_then(|relation| {
                index(&table, &relation, &path.name).or_else(|| {
                    let line = key_line(&relation, &object.path.1)?;
                    Some(format!("ALTER TABLE {} ADD {line};", in_schema(&table)))
                })
            });
            part.map(|part| format!("{PUT_TOGETHER}{part}"))
                .ok_or_else(|| hidden(object))
        }
        ("TRIGGER", None) => trigger(server, object).await,
        ("SEQUENCE", None) => sequence(server, object).await,
        ("SYNONYM", None) => synonym(server, object).await,
        _ => source(server, object).await,
    }
}

/// What the server itself makes of an object.
async fn metadata(server: &mut Server, kind: &str, path: &Path) -> Result<Option<String>, Error> {
    let kind = match kind {
        "DOMAIN" => "SQL_DOMAIN".to_owned(),
        kind => kind.replace(' ', "_"),
    };
    let rows = server
        .ask(
            "select sys.dbms_metadata.get_ddl(:1, :2, :3) from sys.dual",
            &[Bind::Text(&kind), Bind::Text(&path.1), Bind::Text(&path.0)],
        )
        .await;
    let definition = done(rows)?.and_then(first);
    Ok(definition.map(|definition| {
        let definition = definition.trim();
        let definition = match definition.strip_suffix(';') {
            Some(rest) => format!("{};", rest.trim_end()),
            None => definition.to_owned(),
        };
        if kind == "MATERIALIZED_VIEW" {
            without_storage(&definition)
        } else {
            definition
        }
    }))
}

fn first(rows: Rows) -> Option<String> {
    rows.into_iter().flatten().next().flatten()
}

/// For a materialized view the settings have no effect.
fn without_storage(definition: &str) -> String {
    let starts = [
        "SEGMENT CREATION ",
        "ORGANIZATION HEAP ",
        "NOCOMPRESS ",
        "COMPRESS ",
        "USING INDEX PCTFREE ",
        "STORAGE(",
        "TABLESPACE ",
        "PCTINCREASE ",
        "BUFFER_POOL ",
    ];
    let mut in_query = false;
    let kept = definition.lines().filter(|line| {
        let line = line.trim_start();
        in_query |= line.starts_with("AS ");
        in_query || !starts.iter().any(|start| line.starts_with(start))
    });
    kept.collect::<Vec<_>>().join("\n")
}

/// A table or view with everything that belongs to it.
async fn relation(
    server: &mut Server,
    object: &Object,
    own: Option<String>,
) -> Result<String, Error> {
    let path = &object.path;
    let Some(relation) = one_relation(server, path).await? else {
        return own.ok_or_else(|| hidden(object));
    };
    let is_put_together = own.is_none();
    let mut parts = vec![match own {
        Some(own) => own,
        None => put_together(server, path, &relation).await?,
    }];
    // Without those of the keys, and one that the server has made for a materialized view.
    let indexes = server
        .ask(
            "select owner, index_name from sys.all_indexes where table_owner = :1 \
             and table_name = :2 and index_type not in ('LOB', 'IOT - TOP') \
             and index_name not like 'I\\_SNAP$\\_%' escape '\\' \
             and (owner, index_name) not in (select nvl(index_owner, owner), index_name \
             from sys.all_constraints where owner = :3 and table_name = :4 \
             and index_name is not null) order by index_name",
            &[
                Bind::Text(&path.0),
                Bind::Text(&path.1),
                Bind::Text(&path.0),
                Bind::Text(&path.1),
            ],
        )
        .await?;
    for row in indexes {
        let [owner, name] = row_of(row)?;
        let index_path = (text(owner), text(name));
        let own = match is_put_together {
            true => None,
            false => metadata(server, "INDEX", &index_path).await?,
        };
        parts.extend(own.or_else(|| index(path, &relation, &index_path.1)));
    }
    parts.extend(comments(path, &relation));
    let triggers = server
        .ask(
            "select owner, trigger_name from sys.all_triggers \
             where table_owner = :1 and table_name = :2 order by trigger_name",
            &[Bind::Text(&path.0), Bind::Text(&path.1)],
        )
        .await?;
    for row in triggers {
        let [owner, name] = row_of(row)?;
        let object = Object {
            kind: "TRIGGER".to_owned(),
            path: (text(owner), text(name)),
        };
        let own = match is_put_together {
            true => None,
            false => metadata(server, &object.kind, &object.path).await?,
        };
        parts.push(match own {
            Some(own) => own,
            None => trigger(server, &object).await?,
        });
    }
    let header = if is_put_together { PUT_TOGETHER } else { "" };
    Ok(format!("{header}{}", parts.join("\n\n")))
}

async fn one_relation(server: &mut Server, path: &Path) -> Result<Option<Relation>, Error> {
    let mut relations = load_relations(server, Only::One(path)).await?;
    Ok(relations.found.remove(path))
}

fn comments(path: &Path, relation: &Relation) -> Option<String> {
    let name = in_schema(path);
    let what = match relation.kind {
        RelationKind::MaterializedView => "MATERIALIZED VIEW",
        _ => "TABLE",
    };
    let own = relation.comment.iter();
    let own = own.map(|comment| format!("COMMENT ON {what} {name} IS {};", literal(comment)));
    let columns = relation.columns.iter().filter_map(|column| {
        let comment = literal(column.comment.as_ref()?);
        let column = quoted(&column.name);
        Some(format!("COMMENT ON COLUMN {name}.{column} IS {comment};"))
    });
    let lines: Vec<String> = own.chain(columns).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

async fn put_together(
    server: &mut Server,
    path: &Path,
    relation: &Relation,
) -> Result<String, Error> {
    let name = in_schema(path);
    let (what, query) = match relation.kind {
        RelationKind::View => (
            "OR REPLACE VIEW",
            "select text from sys.all_views where owner = :1 and view_name = :2",
        ),
        RelationKind::MaterializedView => (
            "MATERIALIZED VIEW",
            "select query from sys.all_mviews where owner = :1 and mview_name = :2",
        ),
        _ => return Ok(table(&name, relation)),
    };
    let binds = [Bind::Text(&path.0), Bind::Text(&path.1)];
    let query = first(server.ask(query, &binds).await?).unwrap_or_default();
    let columns = relation.columns.iter().map(|column| column.name.as_str());
    let columns = list(columns);
    Ok(format!(
        "CREATE {what} {name} {columns} AS\n{};",
        query.trim()
    ))
}

fn table(name: &str, relation: &Relation) -> String {
    let columns = relation.columns.iter().map(|column| {
        let mut line = format!("{} {}", quoted(&column.name), column.type_name);
        if let Some(identity) = column.identity {
            line.push_str(match identity {
                querent_core::catalog::Identity::Always => " GENERATED ALWAYS AS IDENTITY",
                querent_core::catalog::Identity::ByDefault => " GENERATED BY DEFAULT AS IDENTITY",
            });
        }
        if let Some(expression) = &column.generated {
            line.push_str(&format!(" GENERATED ALWAYS AS ({expression}) VIRTUAL"));
        }
        if let Some(default) = &column.default {
            line.push_str(&format!(" DEFAULT {default}"));
        }
        if !column.nullable {
            line.push_str(" NOT NULL");
        }
        line
    });
    let keys = relation.primary_key.iter().chain(&relation.unique_keys);
    let keys = keys.filter_map(|key| key_line(relation, key.name.as_deref()?));
    let foreign = relation.foreign_keys.iter().map(|key| {
        let target = (key.target_schema.clone(), key.target_relation.clone());
        let on_delete = key.on_delete.as_ref();
        format!(
            "{}FOREIGN KEY {} REFERENCES {} {}{}",
            constraint(key.name.as_deref()),
            list(key.columns.iter().map(String::as_str)),
            in_schema(&target),
            list(key.target_columns.iter().map(String::as_str)),
            on_delete.map_or(String::new(), |rule| format!(" ON DELETE {rule}")),
        )
    });
    let checks = relation.checks.iter().map(|check| {
        let name = constraint(check.name.as_deref());
        format!("{name}CHECK ({})", check.expression)
    });
    let lines: Vec<String> = columns.chain(keys).chain(foreign).chain(checks).collect();
    format!("CREATE TABLE {name} (\n    {}\n);", lines.join(",\n    "))
}

/// Of the primary key or a unique one with this name.
fn key_line(relation: &Relation, name: &str) -> Option<String> {
    let line = |what: &str, key: &Key| {
        let columns = list(key.columns.iter().map(String::as_str));
        format!("{}{what} {columns}", constraint(key.name.as_deref()))
    };
    let is_it = |key: &&Key| key.name.as_deref() == Some(name);
    let primary = relation.primary_key.iter().find(is_it);
    let unique = relation.unique_keys.iter().find(is_it);
    primary
        .map(|key| line("PRIMARY KEY", key))
        .or_else(|| unique.map(|key| line("UNIQUE", key)))
}

/// Names that the server has made up mean nothing in another database.
fn constraint(name: Option<&str>) -> String {
    match name {
        Some(name) if !name.starts_with("SYS_") => format!("CONSTRAINT {} ", quoted(name)),
        _ => String::new(),
    }
}

fn index(table: &Path, relation: &Relation, name: &str) -> Option<String> {
    let index = relation.indexes.iter().find(|index| index.name == name)?;
    if key_line(relation, name).is_some() {
        return None;
    }
    let parts: Vec<String> = index
        .parts
        .iter()
        .map(|part| match part {
            IndexPart::Column(column) => quoted(column),
            IndexPart::Expression(expression) => expression.clone(),
        })
        .collect();
    let kind = match (index.unique, index.method.as_deref()) {
        (true, _) => "UNIQUE ",
        (_, Some("bitmap")) => "BITMAP ",
        _ => "",
    };
    Some(format!(
        "CREATE {kind}INDEX {} ON {} ({});",
        in_schema(&(table.0.clone(), name.to_owned())),
        in_schema(table),
        parts.join(", ")
    ))
}

async fn trigger(server: &mut Server, object: &Object) -> Result<String, Error> {
    let rows = server
        .ask(
            "select description, when_clause, status, trigger_body from sys.all_triggers \
             where owner = :1 and trigger_name = :2",
            &[Bind::Text(&object.path.0), Bind::Text(&object.path.1)],
        )
        .await?;
    let row = rows.into_iter().next().ok_or_else(|| hidden(object))?;
    let [description, condition, status, body] = row_of(row)?;
    let condition = condition.map_or(String::new(), |when| format!("\nWHEN ({})", when.trim()));
    let mut definition = format!(
        "CREATE OR REPLACE TRIGGER {}{condition}\n{}\n/",
        text(description).trim(),
        text(body).trim()
    );
    if text(status) == "DISABLED" {
        let name = in_schema(&object.path);
        definition.push_str(&format!("\nALTER TRIGGER {name} DISABLE;"));
    }
    Ok(definition)
}

async fn sequence(server: &mut Server, object: &Object) -> Result<String, Error> {
    let rows = server
        .ask(
            "select increment_by, min_value, max_value, cache_size, cycle_flag, order_flag \
             from sys.all_sequences where sequence_owner = :1 and sequence_name = :2",
            &[Bind::Text(&object.path.0), Bind::Text(&object.path.1)],
        )
        .await?;
    let row = rows.into_iter().next().ok_or_else(|| hidden(object))?;
    let [step, least, most, cache, cycle, order] = row_of(row)?.map(text);
    let mut definition = format!(
        "CREATE SEQUENCE {} INCREMENT BY {step} MINVALUE {least} MAXVALUE {most}",
        in_schema(&object.path)
    );
    definition.push_str(&match cache.as_str() {
        "0" => " NOCACHE".to_owned(),
        cache => format!(" CACHE {cache}"),
    });
    for (flag, words) in [(cycle, " CYCLE"), (order, " ORDER")] {
        if flag == "Y" {
            definition.push_str(words);
        }
    }
    Ok(format!("{PUT_TOGETHER}{definition};"))
}

async fn synonym(server: &mut Server, object: &Object) -> Result<String, Error> {
    let rows = server
        .ask(
            "select table_owner, table_name, db_link from sys.all_synonyms \
             where owner = :1 and synonym_name = :2",
            &[Bind::Text(&object.path.0), Bind::Text(&object.path.1)],
        )
        .await?;
    let row = rows.into_iter().next().ok_or_else(|| hidden(object))?;
    let [owner, name, link] = row_of(row)?;
    let name = quoted(&text(name));
    let target = owner.map_or(name.clone(), |owner| format!("{}.{name}", quoted(&owner)));
    let link = link.map_or(String::new(), |link| format!("@{link}"));
    let own = &object.path;
    let own = match own.0.as_str() {
        "PUBLIC" => format!("PUBLIC SYNONYM {}", quoted(&own.1)),
        _ => format!("SYNONYM {}", in_schema(own)),
    };
    Ok(format!("CREATE OR REPLACE {own} FOR {target}{link};"))
}

/// Of anything that is written in PL/SQL. The body of a package only shows to its owner.
async fn source(server: &mut Server, object: &Object) -> Result<String, Error> {
    let mut parts = Vec::new();
    for kind in [object.kind.clone(), format!("{} BODY", object.kind)] {
        let rows = server
            .ask(
                "select text from sys.all_source where owner = :1 and name = :2 and type = :3 \
                 order by line",
                &[
                    Bind::Text(&object.path.0),
                    Bind::Text(&object.path.1),
                    Bind::Text(&kind),
                ],
            )
            .await?;
        let source: String = rows.into_iter().flatten().flatten().collect();
        if !source.is_empty() {
            parts.push(format!("CREATE OR REPLACE {}\n/", source.trim_end()));
        }
    }
    if parts.is_empty() {
        return Err(hidden(object));
    }
    Ok(format!("{PUT_TOGETHER}{}", parts.join("\n\n")))
}

fn hidden(object: &Object) -> Error {
    Error::new(
        ErrorKind::Unsupported,
        format!(
            "this login may know of the {} {}.{}, but not see its definition",
            object.kind.to_lowercase(),
            object.path.0,
            object.path.1
        ),
    )
    .hint("Its owner sees it, and so do users with the role `select_catalog_role`.")
}

fn in_schema((schema, name): &Path) -> String {
    format!("{}.{}", quoted(schema), quoted(name))
}

fn list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<String> = names.map(quoted).collect();
    format!("({})", names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_materialized_view_loses_its_storage_but_not_its_query() {
        let definition = "CREATE MATERIALIZED VIEW \"A\".\"B\" (\"C\")\n  SEGMENT CREATION \
                          DEFERRED\n  ORGANIZATION HEAP PCTFREE 10\n NOCOMPRESS LOGGING\n  BUILD \
                          IMMEDIATE\n  USING INDEX PCTFREE 10\n  REFRESH FORCE\n  AS select c\n  \
                          TABLESPACE from t;";
        assert_eq!(
            without_storage(definition),
            "CREATE MATERIALIZED VIEW \"A\".\"B\" (\"C\")\n  BUILD IMMEDIATE\n  REFRESH FORCE\n  \
             AS select c\n  TABLESPACE from t;"
        );
    }
}
