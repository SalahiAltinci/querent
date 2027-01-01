//! The catalog, from `information_schema`, with a fixed number of queries. A database of MySQL is
//! a schema here. The queries name no object of the caller and call only functions of the server,
//! which nobody can put their own in place of.

use std::collections::{BTreeMap, HashMap};

use querent_core::{
    Error,
    catalog::{
        Argument, ArgumentMode, Catalog, Check, ForeignKey, Identity, Index, IndexPart, Key,
        Relation, RelationColumn, RelationKind, Routine, RoutineKind, Schema, Sequence, Trigger,
    },
};

use crate::{
    grants,
    wire::{TextRow, Wire},
};

const SYSTEM: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];

/// A schema and a table in it.
type Table = (String, String);

/// The values of a row, with NULL as an empty text.
fn texts<const N: usize>(row: TextRow) -> [String; N] {
    let mut row = row.into_iter();
    std::array::from_fn(|_| row.next().flatten().unwrap_or_default())
}

fn some(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

/// MySQL keeps expressions with a backslash in front of each quote and backslash.
fn unescape(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            result.extend(chars.next());
        } else {
            result.push(c);
        }
    }
    result
}

struct Relations {
    all: BTreeMap<Table, Relation>,
}

impl Relations {
    fn of(&mut self, schema: String, table: String) -> Option<&mut Relation> {
        self.all.get_mut(&(schema, table))
    }
}

pub async fn load(wire: &mut Wire, agent: bool) -> Result<Catalog, Error> {
    let lines = grants::load(wire, agent).await?;
    let current = wire.query("select database()").await?;
    let current = current.into_iter().next().and_then(|row| {
        let [name] = texts(row);
        some(name)
    });

    // 0 on Linux as a rule: `Orders` and `orders` are two tables then.
    let names = wire.query("select @@lower_case_table_names").await?;
    let exact_names = names.into_iter().next().map(|row| {
        let [value] = texts(row);
        value == "0"
    });

    let mut schemas = BTreeMap::new();
    for row in wire
        .query("select schema_name from information_schema.schemata")
        .await?
    {
        let [name] = texts(row);
        let schema = Schema {
            system: SYSTEM.contains(&name.to_ascii_lowercase().as_str()),
            name: name.clone(),
            ..Default::default()
        };
        schemas.insert(name, schema);
    }

    let mut relations = Relations {
        all: BTreeMap::new(),
    };
    let tables = "select table_schema, table_name, table_type, table_rows, table_comment \
                  from information_schema.tables";
    for row in wire.query(tables).await? {
        let [schema, name, kind, rows, comment] = texts(row);
        if kind == "SEQUENCE" {
            if let Some(found) = schemas.get_mut(&schema) {
                found.sequences.push(Sequence {
                    name,
                    ..Default::default()
                });
            }
            continue;
        }
        let kind = if kind.ends_with("VIEW") {
            RelationKind::View
        } else {
            RelationKind::Table
        };
        let relation = Relation {
            name: name.clone(),
            kind,
            comment: some(comment).filter(|_| kind != RelationKind::View),
            row_estimate: rows.parse().ok(),
            ..Default::default()
        };
        relations.all.insert((schema, name), relation);
    }

    columns(wire, &mut relations).await?;
    indexes(wire, &mut relations).await?;
    foreign_keys(wire, &mut relations).await?;
    checks(wire, &mut relations).await?;
    triggers(wire, &mut relations).await?;
    routines(wire, &mut schemas).await?;

    for ((schema, _), relation) in relations.all {
        if let Some(schema) = schemas.get_mut(&schema) {
            schema.relations.push(relation);
        }
    }
    let server = if wire.mariadb { "MariaDB" } else { "MySQL" };
    Ok(Catalog {
        hidden_calls: Vec::new(),
        server: format!("{server} {}", wire.version),
        exact_names,
        default_schemas: current.into_iter().collect(),
        missing: grants::hidden(&lines),
        schemas: schemas.into_values().collect(),
    })
}

async fn columns(wire: &mut Wire, relations: &mut Relations) -> Result<(), Error> {
    let mariadb = wire.mariadb;
    let query = "select table_schema, table_name, column_name, column_type, is_nullable, \
                 column_default, extra, column_comment, generation_expression \
                 from information_schema.columns order by ordinal_position";
    for row in wire.query(query).await? {
        // NULL and an empty text are two different defaults.
        let default = row.get(5).cloned().flatten();
        let [
            schema,
            table,
            name,
            kind,
            nullable,
            _,
            extra,
            comment,
            generated,
        ] = texts(row);
        let Some(relation) = relations.of(schema, table) else {
            continue;
        };
        // A view has columns with defaults of zero, which mean nothing.
        let default = default.filter(|_| relation.kind != RelationKind::View);
        let extra = extra.to_ascii_lowercase();
        let expression = |text: String| if mariadb { text } else { unescape(&text) };
        let generated = some(generated).map(expression);
        let default = default.and_then(|default| {
            if mariadb {
                // Already as SQL.
                (default != "NULL").then_some(default)
            } else if extra.contains("default_generated") {
                Some(unescape(&default))
            } else {
                Some(literal(&kind, default))
            }
        });
        relation.columns.push(RelationColumn {
            name,
            nullable: nullable == "YES",
            default: default.filter(|_| generated.is_none()),
            identity: extra
                .contains("auto_increment")
                .then_some(Identity::ByDefault),
            generated,
            comment: some(comment),
            type_name: kind,
        });
    }
    Ok(())
}

/// MySQL gives a constant default without quotes.
fn literal(kind: &str, value: String) -> String {
    let number = ["int", "decimal", "float", "double", "year", "bit"];
    let name = kind.split(['(', ' ']).next().unwrap_or_default();
    if number.iter().any(|end| name.ends_with(end)) {
        value
    } else {
        format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
    }
}

async fn indexes(wire: &mut Wire, relations: &mut Relations) -> Result<(), Error> {
    // MariaDB has no indexes over expressions.
    let expression = if wire.mariadb { "null" } else { "expression" };
    let query = format!(
        "select table_schema, table_name, index_name, non_unique, column_name, index_type, \
         {expression} from information_schema.statistics \
         order by table_schema, table_name, index_name, seq_in_index"
    );
    for row in wire.query(&query).await? {
        let [schema, table, name, many, column, method, expression] = texts(row);
        let Some(relation) = relations.of(schema, table) else {
            continue;
        };
        let part = if column.is_empty() {
            IndexPart::Expression(unescape(&expression))
        } else {
            IndexPart::Column(column)
        };
        match relation.indexes.last_mut() {
            Some(index) if index.name == name => index.parts.push(part),
            _ => relation.indexes.push(Index {
                name,
                unique: many == "0",
                parts: vec![part],
                method: some(method.to_ascii_lowercase()),
                condition: None,
            }),
        }
    }
    for relation in relations.all.values_mut() {
        for index in relation.indexes.iter().filter(|index| index.unique) {
            let columns: Option<Vec<String>> = index
                .parts
                .iter()
                .map(|part| match part {
                    IndexPart::Column(column) => Some(column.clone()),
                    IndexPart::Expression(_) => None,
                })
                .collect();
            let Some(columns) = columns else { continue };
            let key = Key {
                name: Some(index.name.clone()),
                columns,
            };
            if index.name == "PRIMARY" {
                relation.primary_key = Some(key);
            } else {
                relation.unique_keys.push(key);
            }
        }
    }
    Ok(())
}

async fn foreign_keys(wire: &mut Wire, relations: &mut Relations) -> Result<(), Error> {
    let rules = "select constraint_schema, table_name, constraint_name, update_rule, delete_rule \
                 from information_schema.referential_constraints";
    let mut actions = HashMap::new();
    for row in wire.query(rules).await? {
        let [schema, table, name, update, delete] = texts(row);
        actions.insert((schema, table, name), (update, delete));
    }
    let query = "select table_schema, table_name, constraint_name, column_name, \
                 referenced_table_schema, referenced_table_name, referenced_column_name \
                 from information_schema.key_column_usage \
                 where referenced_table_name is not null \
                 order by table_schema, table_name, constraint_name, ordinal_position";
    // What the server does anyway isn't worth a word.
    let action =
        |rule: &str| (!matches!(rule, "" | "NO ACTION" | "RESTRICT")).then(|| rule.to_owned());
    for row in wire.query(query).await? {
        let [
            schema,
            table,
            name,
            column,
            target_schema,
            target,
            target_column,
        ] = texts(row);
        let rules = actions.get(&(schema.clone(), table.clone(), name.clone()));
        let Some(relation) = relations.of(schema, table) else {
            continue;
        };
        match relation.foreign_keys.last_mut() {
            Some(key) if key.name.as_deref() == Some(&name) => {
                key.columns.push(column);
                key.target_columns.push(target_column);
            }
            _ => relation.foreign_keys.push(ForeignKey {
                name: Some(name),
                columns: vec![column],
                target_schema,
                target_relation: target,
                target_columns: vec![target_column],
                on_update: rules.and_then(|(update, _)| action(update)),
                on_delete: rules.and_then(|(_, delete)| action(delete)),
            }),
        }
    }
    Ok(())
}

async fn checks(wire: &mut Wire, relations: &mut Relations) -> Result<(), Error> {
    // Only MariaDB says which table a check belongs to, and there two can have the same name.
    let query = if wire.mariadb {
        "select constraint_schema, table_name, constraint_name, check_clause \
         from information_schema.check_constraints order by constraint_name"
    } else {
        "select t.table_schema, t.table_name, t.constraint_name, \
         concat(c.check_clause, if(t.enforced = 'YES', '', ' not enforced')) \
         from information_schema.table_constraints t \
         join information_schema.check_constraints c \
         on c.constraint_schema = t.constraint_schema and c.constraint_name = t.constraint_name \
         where t.constraint_type = 'CHECK' order by t.constraint_name"
    };
    let mariadb = wire.mariadb;
    for row in wire.query(query).await? {
        let [schema, table, name, clause] = texts(row);
        if let Some(relation) = relations.of(schema, table) {
            relation.checks.push(Check {
                name: Some(name),
                expression: if mariadb { clause } else { unescape(&clause) },
            });
        }
    }
    Ok(())
}

async fn triggers(wire: &mut Wire, relations: &mut Relations) -> Result<(), Error> {
    let query = "select event_object_schema, event_object_table, trigger_name, action_timing, \
                 event_manipulation, action_statement from information_schema.triggers \
                 order by trigger_name";
    for row in wire.query(query).await? {
        let [schema, table, name, timing, event, body] = texts(row);
        if let Some(relation) = relations.of(schema, table) {
            relation.triggers.push(Trigger {
                name,
                action: format!("{timing} {event} FOR EACH ROW {body}"),
            });
        }
    }
    Ok(())
}

async fn routines(wire: &mut Wire, schemas: &mut BTreeMap<String, Schema>) -> Result<(), Error> {
    let parameters = "select specific_schema, specific_name, routine_type, parameter_mode, \
                      parameter_name, dtd_identifier from information_schema.parameters \
                      where ordinal_position > 0 order by ordinal_position";
    let mut arguments: HashMap<(String, String, String), Vec<Argument>> = HashMap::new();
    for row in wire.query(parameters).await? {
        let [schema, routine, kind, mode, name, type_name] = texts(row);
        arguments
            .entry((schema, routine, kind))
            .or_default()
            .push(Argument {
                name: some(name),
                type_name,
                mode: match mode.as_str() {
                    "OUT" => ArgumentMode::Out,
                    "INOUT" => ArgumentMode::InOut,
                    _ => ArgumentMode::In,
                },
                has_default: false,
            });
    }
    let query = "select routine_schema, routine_name, routine_type, dtd_identifier, \
                 routine_comment from information_schema.routines order by routine_name";
    for row in wire.query(query).await? {
        let [schema, name, kind, returns, comment] = texts(row);
        let Some(found) = schemas.get_mut(&schema) else {
            continue;
        };
        let routine_kind = match kind.as_str() {
            "FUNCTION" => RoutineKind::Function,
            "PROCEDURE" => RoutineKind::Procedure,
            _ => continue,
        };
        found.routines.push(Routine {
            package: None,
            arguments: arguments
                .remove(&(schema, name.clone(), kind.clone()))
                .unwrap_or_default(),
            name,
            kind: routine_kind,
            returns: some(returns).filter(|_| routine_kind == RoutineKind::Function),
            // A function and a procedure can have the same name.
            signature: kind.to_ascii_lowercase(),
            comment: some(comment),
        });
    }
    Ok(())
}
