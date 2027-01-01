//! Makes a catalog from a file with `create table` statements, so that the same file can also
//! set up a real database.
#![allow(dead_code, reason = "each test file uses a part of this")]

use std::{fs, path::Path, sync::Arc};

use querent_core::{
    DatabaseKind,
    catalog::{
        Catalog, ForeignKey, Key, Relation, RelationColumn, RelationKind, Routine, Schema, Sequence,
    },
};
use querent_sql::{Dialect, Index, split};

pub const SHOP: &str = include_str!("../valid/postgres/setup.sql");

/// Understands only the plain style of the files in `tests/valid`: one column or constraint
/// after the other, and `create view x (a, b) as ...` with the names of the columns.
pub fn catalog(sql: &str, kind: DatabaseKind, search: &[&str]) -> Catalog {
    let mut schemas: Vec<Schema> = search.iter().map(|name| schema(name)).collect();
    for piece in split(sql, Dialect::of(kind)) {
        // Spaces in names would cut them in two.
        let quoted = sql[piece.body].split(['"', '`']).enumerate();
        let statement = quoted
            .map(|(at, part)| match at % 2 {
                0 => part.replace('\n', " "),
                _ => format!("\"{}\"", part.replace(' ', "\u{1}")),
            })
            .collect::<String>();
        let words: Vec<&str> = statement.split_whitespace().collect();
        match words.as_slice() {
            ["create", "schema", name, ..] => schemas.push(schema(name)),
            ["create", what @ ("table" | "view"), path, ..] => {
                let relation = relation(path, &statement, *what == "view", search[0]);
                let (owner, _) = names(path, search[0]);
                let owner = schemas.iter_mut().find(|schema| schema.name == owner);
                owner.unwrap().relations.push(relation);
            }
            ["create", "function", path, ..] => {
                let (owner, name) = names(path.split('(').next().unwrap(), search[0]);
                let owner = schemas.iter_mut().find(|schema| schema.name == owner);
                owner.unwrap().routines.push(Routine {
                    name,
                    returns: Some("integer".to_owned()),
                    ..Routine::default()
                });
            }
            ["create", "sequence", name, ..] => schemas[0].sequences.push(Sequence {
                name: (*name).to_owned(),
                ..Sequence::default()
            }),
            ["create", "index" | "type", ..] | ["insert", ..] => {}
            [] => {}
            other => panic!("not understood: {other:?}"),
        }
    }
    Catalog {
        exact_names: None,
        server: "Test".to_owned(),
        default_schemas: search.iter().map(|&name| name.to_owned()).collect(),
        schemas,
        missing: Vec::new(),
        ..Catalog::default()
    }
}

pub fn index(sql: &str, kind: DatabaseKind, search: &[&str]) -> Index {
    Index::new(Arc::new(catalog(sql, kind, search)), kind).unwrap()
}

/// The tables in `tests/valid/postgres/setup.sql`.
pub fn shop() -> Index {
    index(SHOP, DatabaseKind::Postgres, &["public"])
}

/// The setup and the statements of a database, each with the file it comes from.
pub fn statements(kind: DatabaseKind) -> (String, Vec<(String, String)>) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/valid");
    let folder = folder.join(kind.to_string());
    let mut statements = Vec::new();
    let mut files: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        if name == "setup.sql" {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        for piece in split(&text, Dialect::of(kind)) {
            if !piece.is_empty() {
                statements.push((name.clone(), text[piece.body].to_owned()));
            }
        }
    }
    let setup = fs::read_to_string(folder.join("setup.sql")).unwrap();
    (setup, statements)
}

fn schema(name: &str) -> Schema {
    Schema {
        name: name.to_owned(),
        ..Schema::default()
    }
}

/// The schema and name, without quotes.
fn names(path: &str, default: &str) -> (String, String) {
    let bare = |name: &str| name.trim_matches(['"', '`']).replace('\u{1}', " ");
    match path.split_once('.') {
        Some((schema, name)) => (bare(schema), bare(name)),
        None => (bare(default), bare(path)),
    }
}

fn relation(path: &str, statement: &str, view: bool, default: &str) -> Relation {
    let list = statement.split_once('(').unwrap().1;
    let mut relation = Relation {
        name: names(path, default).1,
        ..Relation::default()
    };
    if view {
        relation.kind = RelationKind::View;
        let list = list.split_once(')').unwrap().0;
        relation.columns = list
            .split(',')
            .map(|name| RelationColumn {
                name: names(name.trim(), "").1,
                type_name: "text".to_owned(),
                nullable: true,
                ..RelationColumn::default()
            })
            .collect();
        return relation;
    }
    for part in parts(list) {
        let words: Vec<&str> = part.split_whitespace().collect();
        if words[0] == "primary" {
            relation.primary_key = Some(Key {
                name: None,
                columns: in_parentheses(&part),
            });
            continue;
        }
        let name = names(words[0], "").1;
        let end = words.iter().position(|word| {
            matches!(
                *word,
                "primary" | "not" | "references" | "default" | "unique" | "check" | "generated"
            )
        });
        relation.columns.push(RelationColumn {
            name: name.clone(),
            type_name: words[1..end.unwrap_or(words.len())].join(" "),
            nullable: !part.contains("not null") && !part.contains("primary key"),
            ..RelationColumn::default()
        });
        if part.contains("primary key") {
            relation.primary_key = Some(Key {
                name: None,
                columns: vec![name.clone()],
            });
        }
        if let Some((_, target)) = part.split_once("references ") {
            let path = target.split([' ', '(']).next().unwrap();
            let (target_schema, target_relation) = names(path, default);
            relation.foreign_keys.push(ForeignKey {
                columns: vec![name],
                target_schema,
                target_relation,
                target_columns: in_parentheses(target),
                ..ForeignKey::default()
            });
        }
    }
    relation
}

fn in_parentheses(text: &str) -> Vec<String> {
    let inner = text.split_once('(').unwrap().1.split_once(')').unwrap().0;
    inner
        .split(',')
        .map(|name| names(name.trim(), "").1)
        .collect()
}

/// Cuts at the commas outside of parentheses, up to the closing one.
fn parts(list: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut depth = 0;
    for char in list.chars() {
        match char {
            '(' => depth += 1,
            ')' if depth == 0 => break,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(String::new());
                continue;
            }
            _ => {}
        }
        parts.last_mut().unwrap().push(char);
    }
    parts.iter().map(|part| part.trim().to_owned()).collect()
}
