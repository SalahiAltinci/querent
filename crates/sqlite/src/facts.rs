//! Whether a table is simple: a change of its rows then does nothing but what its keys and
//! triggers say. Nobody can define a function in the file itself. The catalog is read anew each
//! time, which is quick for a file, and has the keys and triggers already.

use querent_core::{
    Error,
    catalog::{Relation, RelationKind, Schema},
    facts::{Change, Doubt, Facts, FollowUp, ObjectName, Question, Reference, TableFacts},
};
use rusqlite::Connection;

use crate::{
    catalog::{self, query, quoted, text},
    ddl,
};

/// What SQLite tells about a table, in its schema table and its list of tables, and was looked at
/// for this file. A test fails when a later version tells more.
pub const KNOWN_COLUMNS: &str = "type name tbl_name rootpage sql schema name type ncol wr strict";

pub fn load(
    connection: &Connection,
    attached: &[String],
    question: &Question,
) -> Result<Facts, Error> {
    let catalog = catalog::load(connection, attached)?;
    let mut tables = Vec::new();
    for name in &question.tables {
        // In the order in which SQLite looks for it.
        let mut schemas = catalog.schemas.iter().filter(|schema| {
            let wanted = name.schema.as_ref();
            wanted.is_none_or(|wanted| wanted.eq_ignore_ascii_case(&schema.name))
        });
        let found = schemas.find_map(|schema| Some((schema, relation(schema, &name.name)?)));
        tables.push(match found {
            Some((schema, relation)) => Some(table(connection, schema, relation)?),
            None => hidden(name),
        });
    }
    Ok(Facts {
        tables,
        // A name of a type is only a word here.
        types: vec![None; question.types.len()],
        sequences: vec![false; question.sequences.len()],
        routines: Vec::new(),
        doubt: None,
        definition_doubt: None,
        ignores_case: true,
        new_schema: "main".to_owned(),
    })
}

fn relation<'a>(schema: &'a Schema, name: &str) -> Option<&'a Relation> {
    let mut relations = schema.relations.iter();
    relations.find(|relation| relation.name.eq_ignore_ascii_case(name))
}

/// The catalog leaves out the tables that SQLite keeps for itself.
fn hidden(name: &ObjectName) -> Option<TableFacts> {
    let start = name.name.get(..7)?;
    start.eq_ignore_ascii_case("sqlite_").then(|| TableFacts {
        schema: name.schema.clone().unwrap_or_else(|| "main".to_owned()),
        name: name.name.clone(),
        doubt: Some("belongs to the database itself"),
        ..TableFacts::default()
    })
}

fn table(
    connection: &Connection,
    schema: &Schema,
    relation: &Relation,
) -> Result<TableFacts, Error> {
    let place = quoted(&schema.name);
    let sql = format!("pragma {place}.table_list({})", quoted(&relation.name));
    let kinds = query(connection, &sql, |row| text(row, 2))?;
    let literal = relation.name.replace('\'', "''");
    let sql = format!("select sql from {place}.sqlite_schema where name = '{literal}'");
    let sources = query(connection, &sql, |row| text(row, 0))?;
    let source = sources.concat().to_lowercase();
    let mut triggers = Vec::new();
    let mut has_odd_trigger = false;
    for trigger in &relation.triggers {
        match ddl::change(&trigger.action).as_deref() {
            Some("insert") => triggers.push(Change::Insert),
            Some("update") => triggers.push(Change::Update),
            Some("delete") => triggers.push(Change::Delete),
            _ => has_odd_trigger = true,
        }
    }
    let doubt: Option<Doubt> = [
        (relation.kind == RelationKind::View, "is a view"),
        (kinds != ["table"], "isn't an ordinary table"),
        (
            source.is_empty() || relation.comment.is_some(),
            "can't be read",
        ),
        // Each insert and update can then delete other rows, or keep a part of its own.
        (
            source.contains("conflict"),
            "has its own rule for rows that collide",
        ),
        (
            has_odd_trigger,
            "has a trigger that Querent doesn't understand",
        ),
    ]
    .into_iter()
    .find_map(|(holds, doubt)| holds.then_some(doubt));
    Ok(TableFacts {
        schema: schema.name.clone(),
        name: relation.name.clone(),
        columns: relation
            .columns
            .iter()
            .map(|one| one.name.clone())
            .collect(),
        also_change: relation
            .columns
            .iter()
            .filter(|one| one.generated.is_some())
            .map(|one| one.name.clone())
            .collect(),
        doubt,
        triggers,
        referred_by: references(schema, &relation.name),
        keeps_changes: false,
    })
}

/// Keys lead only to tables of the same file.
fn references(schema: &Schema, name: &str) -> Vec<Reference> {
    let follow_up = |rule: &Option<String>| match rule.as_deref() {
        None | Some("NO ACTION" | "RESTRICT") => FollowUp::Nothing,
        Some("CASCADE") => FollowUp::Cascade,
        Some(_) => FollowUp::Set,
    };
    let mut found = Vec::new();
    for child in &schema.relations {
        for key in &child.foreign_keys {
            if !key.target_relation.eq_ignore_ascii_case(name) {
                continue;
            }
            found.push(Reference {
                schema: schema.name.clone(),
                name: child.name.clone(),
                columns: key.columns.clone(),
                target_columns: key.target_columns.clone(),
                on_delete: follow_up(&key.on_delete),
                on_update: follow_up(&key.on_update),
            });
        }
    }
    found
}
