//! What an import would do, before anybody has looked at all rows.

use std::time::Duration;

use querent_core::catalog::{Catalog, Identity, Relation, RelationColumn, RelationKind};
use querent_protocol::{
    Client,
    methods::{
        CatalogParams, GetCatalog, GetStructure, Run, RunParams, StructureParams, TableName,
    },
};
use querent_sql::{
    Dialect, create_table, find_table,
    fit::{Field, Guess, Like, Reading},
    new_column, new_table, written_name, written_table,
};

use super::{
    Args, Failure,
    advice::{Change, better, in_shell},
    columns::{Map, Names, Outcome, Pair, mapped, pairs},
    rows::Rows,
};
use crate::{
    export::rows as count_rows,
    run::describe,
    terminal::{self, printable, quoted},
};

/// Everything that is known before the question.
pub struct Plan {
    pub schema: String,
    pub table: String,
    pub dialect: Dialect,
    /// The columns of the table that get values, with their names in the file.
    pub targets: Vec<Target>,
    /// Columns of the file without a name that seem to be empty.
    pub nameless: Vec<usize>,
    /// Columns of the file that are left out, and why, if it isn't the wish of the user.
    pub left_out: Vec<(String, Option<&'static str>)>,
    pub create: Option<String>,
    pub notes: Vec<String>,
}

pub struct Target {
    pub from: usize,
    /// In the file.
    pub given_name: String,
    pub column: RelationColumn,
    pub field: Field,
}

/// The table as it is now.
pub struct Known {
    pub catalog: Catalog,
    /// The structure from just before the catalog. Nothing if there is no such table.
    pub structure: Option<String>,
    /// How many rows it has, for people: `2 rows` or `about 1,200 rows`.
    pub rows: Option<String>,
}

/// How long to count the rows of the table.
const COUNTING: Duration = Duration::from_secs(2);

pub async fn catalog(client: &Client, connection: &str, refresh: bool) -> Result<Catalog, Failure> {
    let params = CatalogParams {
        connection: connection.to_owned(),
        refresh,
    };
    Ok(client.request::<GetCatalog>(params)?.await?)
}

/// The catalog as it is now, and the structure of the table from just before. If the import finds
/// the same structure later, what the catalog says about the table is still true.
pub async fn known(
    client: &Client,
    args: &Args,
    session: u64,
    dialect: Dialect,
) -> Result<Known, Failure> {
    let mut found = catalog(client, &args.connection, false).await?;
    if find_table(&found, &args.table, dialect).is_err() {
        found = catalog(client, &args.connection, true).await?;
    }
    let Ok((schema, relation)) = find_table(&found, &args.table, dialect) else {
        return Ok(Known {
            catalog: found,
            structure: None,
            rows: None,
        });
    };
    let estimate = relation.row_estimate;
    let written = written_table(schema, &relation.name, dialect);
    let is_table = !is_view(relation);
    let table = TableName {
        schema: schema.to_owned(),
        name: relation.name.clone(),
    };
    let params = StructureParams { session, table };
    let structure = client.request::<GetStructure>(params)?.await;
    let structure = structure.map_err(|error| describe(error, ""))?.structure;
    if structure.is_empty() {
        return Err(format!(
            "the database doesn't tell the columns of {}, so nobody could notice when they change",
            quoted(&args.table)
        )
        .into());
    }
    let found = catalog(client, &args.connection, true).await?;
    let rows = match is_table {
        true => count(client, session, &written, estimate).await,
        false => None,
    };
    Ok(Known {
        catalog: found,
        structure: Some(structure),
        rows,
    })
}

/// Counts for a moment. After that the estimate of the database has to do. Whatever goes wrong here
/// is no reason not to import.
async fn count(
    client: &Client,
    session: u64,
    table: &str,
    estimate: Option<u64>,
) -> Option<String> {
    let params = RunParams {
        // It only reads, whatever the table is called.
        confirmed: true,
        ..RunParams::new(session, format!("select count(*) from {table}"))
    };
    let mut answer = client.request::<Run>(params).ok()?;
    let counted = match tokio::time::timeout(COUNTING, &mut answer).await {
        Ok(counted) => counted.ok(),
        Err(_) => {
            answer.cancel();
            // The session is free only then. It can have been faster.
            answer.await.ok()
        }
    };
    let counted = counted.and_then(|counted| {
        let cell = counted.rows.first()?.first()?;
        cell.as_str()?.parse::<u64>().ok()
    });
    counted.map(count_rows).or_else(|| {
        let estimate = estimate.filter(|rows| *rows > 0)?;
        Some(format!("about {}", count_rows(estimate)))
    })
}

fn is_view(relation: &Relation) -> bool {
    matches!(
        relation.kind,
        RelationKind::View | RelationKind::MaterializedView
    )
}

impl Plan {
    pub fn written(&self) -> String {
        written_table(&self.schema, &self.table, self.dialect)
    }
}

/// A plan, or what the user has said about the file instead. The answers about columns go to
/// `answers`, so that nobody is asked twice.
pub fn plan_known(
    args: &Args,
    catalog: &Catalog,
    dialect: Dialect,
    rows: &mut Rows,
    answers: &mut Vec<Map>,
) -> Result<Option<Plan>, Failure> {
    let (schema, relation) = find_table(catalog, &args.table, dialect).map_err(|error| {
        let end = if error.ends_with('?') { "" } else { "." };
        format!("{error}{end} --create makes a new table from the file")
    })?;
    if is_view(relation) {
        return Err(format!(
            "`{}` is a view. Import into the table behind it",
            written_table(schema, &relation.name, dialect)
        )
        .into());
    }
    let can_ask = !args.yes && terminal::can_ask();
    let samples = rows.samples()?;
    let maps = [&args.map[..], answers].concat();
    let names = Names::of(rows, &samples, !args.no_header);
    let found = match pairs(&names, &maps, relation, can_ask)? {
        Outcome::NoHeader => return Ok(None),
        Outcome::Pairs(found) => found,
    };
    answers.extend(found.answers);
    let nameless: Vec<usize> = found
        .left_out
        .iter()
        .map(|(from, _)| *from)
        .filter(|from| rows.nameless[*from])
        .collect();
    let mut left_out = Vec::new();
    let mut targets = Vec::new();
    for (from, name) in rows.names.iter().enumerate() {
        let Some(Pair { to, .. }) = found.found.iter().find(|pair| pair.from == from) else {
            let why = found.left_out.iter().find(|(at, _)| *at == from);
            left_out.push((name.clone(), why.map(|(_, why)| *why)));
            continue;
        };
        let column = &relation.columns[*to];
        let why = if column.generated.is_some() {
            Some("the database computes it")
        } else if column.identity == Some(Identity::Always) && dialect == Dialect::Oracle {
            Some("the database numbers it itself")
        } else {
            None
        };
        if why.is_some() {
            left_out.push((name.clone(), why));
            continue;
        }
        targets.push(Target {
            from,
            given_name: name.clone(),
            field: Field::new(catalog, dialect, &column.type_name).map_err(|error| {
                let map = in_shell(&format!("{name}="));
                format!("`{}`: {error}. --map {map} leaves it out", column.name)
            })?,
            column: column.clone(),
        });
    }
    if targets.is_empty() {
        return Err("no column of the file goes into the table".into());
    }
    let notes = check_missing(relation, &targets)?;
    Ok(Some(Plan {
        schema: schema.to_owned(),
        table: relation.name.clone(),
        dialect,
        notes: notes
            .into_iter()
            .chain(note_numbers(schema, relation, &targets, dialect))
            .chain(note_parents(relation, &targets, dialect))
            .collect(),
        targets,
        nameless,
        left_out,
        create: None,
    }))
}

/// Columns that the file doesn't have, and whether the table can do without them.
fn check_missing(relation: &Relation, targets: &[Target]) -> Result<Vec<String>, Failure> {
    let missing = relation.columns.iter().filter(|column| {
        let is_there = targets
            .iter()
            .any(|target| target.column.name == column.name);
        !is_there && column.generated.is_none()
    });
    let (mut needed, mut others) = (Vec::new(), Vec::new());
    for column in missing {
        let name = printable(&column.name);
        if let Some(default) = &column.default {
            others.push(format!("`{name}` ({})", printable(default)));
        } else if column.identity.is_some() {
            others.push(format!("`{name}` (numbered by the database)"));
        } else if column.nullable {
            others.push(format!("`{name}` (null)"));
        } else {
            needed.push(format!("`{name}`"));
        }
    }
    // A trigger can give them a value.
    if !needed.is_empty() && relation.triggers.is_empty() {
        return Err(format!(
            "the table needs values that the file doesn't have: {}",
            needed.join(", ")
        )
        .into());
    }
    let mut notes = Vec::new();
    if !needed.is_empty() {
        notes.push(format!(
            "The table needs {}, which the file doesn't have. Only a trigger can help.",
            needed.join(", ")
        ));
    }
    if !others.is_empty() {
        notes.push(format!("Not in the file: {}.", others.join(", ")));
    }
    if !relation.triggers.is_empty() {
        let names = relation
            .triggers
            .iter()
            .map(|trigger| format!("`{}`", printable(&trigger.name)));
        let names: Vec<String> = names.collect();
        notes.push(format!(
            "The table has triggers, which run for each row: {}.",
            names.join(", ")
        ));
    }
    Ok(notes)
}

/// SQLite has foreign keys, and looks after them only when it is told to.
fn note_parents(relation: &Relation, targets: &[Target], dialect: Dialect) -> Option<String> {
    let mut columns = relation.foreign_keys.iter().flat_map(|key| &key.columns);
    let column = columns.find(|name| targets.iter().any(|target| target.column.name == **name));
    let column = column.filter(|_| dialect == Dialect::Sqlite)?;
    Some(format!(
        "SQLite doesn't look whether the rows exist that `{}` points to, unless the connection has \
         `foreign-keys = \"true\"`.",
        printable(column)
    ))
}

/// Two of these databases go on counting where they were.
fn note_numbers(
    schema: &str,
    relation: &Relation,
    targets: &[Target],
    dialect: Dialect,
) -> Option<String> {
    if !matches!(dialect, Dialect::Postgres | Dialect::Oracle) {
        return None;
    }
    let sequence = |column: &RelationColumn| {
        let default = column.default.clone().unwrap_or_default();
        let is_numbered = default.to_ascii_lowercase().contains("nextval");
        is_numbered.then_some(default)
    };
    let target = targets
        .iter()
        .find(|target| target.column.identity.is_some() || sequence(&target.column).is_some())?;
    let table = written_table(schema, &relation.name, dialect);
    let column = written_name(&target.column.name, dialect);
    let in_quotes = |text: &str| text.replace('\'', "''");
    let highest = format!("(select max({column}) from {table})");
    let way = match (dialect, sequence(&target.column)) {
        (Dialect::Postgres, Some(default)) if target.column.identity.is_none() => {
            // `nextval('shop.orders_id_seq'::regclass)`
            let name = default.split('\'').nth(1).unwrap_or_default().to_owned();
            format!("`select setval('{name}', {highest})`")
        }
        (Dialect::Postgres, _) => format!(
            "`select setval(pg_get_serial_sequence('{}', '{}'), {highest})`",
            in_quotes(&table),
            in_quotes(&target.column.name)
        ),
        (_, Some(default)) if target.column.identity.is_none() => {
            let name = default.trim().to_owned();
            let end = name.to_ascii_lowercase().rfind(".\"nextval\"");
            let end = end.or_else(|| name.to_ascii_lowercase().rfind(".nextval"));
            let name = &name[..end.unwrap_or(name.len())];
            format!("`alter sequence {name} restart start with` and the next free number")
        }
        _ => format!(
            "`alter table {table} modify {column} generated by default as identity (start with \
             limit value)`, with `on null` behind `default` if the column has it,"
        ),
    };
    Some(printable(&format!(
        "`{}` gets its numbers from the file. The database goes on counting where it was, so a \
         later row without a number can get one that is taken. {way} sets that right after the \
         import.",
        target.column.name
    )))
}

pub fn plan_new(
    args: &Args,
    catalog: &Catalog,
    dialect: Dialect,
    rows: &mut Rows,
    reading: &Reading,
) -> Result<Plan, Failure> {
    if let Ok((schema, relation)) = find_table(catalog, &args.table, dialect) {
        return Err(format!(
            "`{}` exists already. Leave out --create to import into it",
            written_table(schema, &relation.name, dialect)
        )
        .into());
    }
    let (schema, table) = new_table(&args.table, dialect)
        .ok_or_else(|| format!("{} is no name for a table", quoted(&args.table)))?;
    // It would go there anyway, and so everybody can see where.
    let schema = Some(schema)
        .filter(|schema| !schema.is_empty())
        .or_else(|| {
            // PostgreSQL looks at its own tables first, but makes none there.
            let is_own = |schema: &str| dialect == Dialect::Postgres && schema.starts_with("pg_");
            let mut schemas = catalog.default_schemas.iter();
            schemas.find(|schema| !is_own(schema)).cloned()
        })
        .unwrap_or_default();
    let mut guesses = rows.guesses();
    rows.again()?;
    while let Some(record) = rows.next()? {
        record.watch(&mut guesses, reading);
    }
    rows.again()?;
    let version: String = catalog
        .server
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    let version = version.parse().unwrap_or(0);
    let maps = mapped(&rows.names, &args.map)?;
    let (mut targets, mut left_out) = (Vec::new(), Vec::new());
    let mut lines: Vec<(String, String)> = Vec::new();
    for (from, ((name, map), guess)) in rows.names.iter().zip(maps).zip(&guesses).enumerate() {
        let column = match map {
            Some(Map { column: None, .. }) => {
                left_out.push((name.clone(), None));
                continue;
            }
            Some(Map {
                column: Some(column),
                ..
            }) => column,
            None if rows.nameless[from] => {
                if guess.count_all() > 0 {
                    let map = |column: &str| in_shell(&format!("{name}={column}"));
                    return Err(format!(
                        "column {} of the file has values, but no name. --map {} gives it one, and \
                         --map {} leaves it out",
                        from + 1,
                        map("column"),
                        map("")
                    )
                    .into());
                }
                left_out.push((name.clone(), Some("it has neither a name nor values")));
                continue;
            }
            None => new_column(name.trim(), dialect),
        };
        check_name(&column, name, from, dialect)?;
        let taken = |(other, _): &(String, String)| other.to_lowercase() == column.to_lowercase();
        if lines.iter().any(taken) {
            return Err(format!(
                "two columns would have the name {}. --map gives one of them another",
                quoted(&column)
            )
            .into());
        }
        let type_name = guess.type_name(dialect, version);
        targets.push(Target {
            from,
            given_name: name.clone(),
            field: Field::new(catalog, dialect, &type_name)?,
            column: RelationColumn {
                name: column.clone(),
                type_name: type_name.clone(),
                nullable: true,
                ..RelationColumn::default()
            },
        });
        lines.push((column, type_name));
    }
    if targets.is_empty() {
        return Err("the file has no columns".into());
    }
    let notes = why_texts(rows, reading, &targets, &guesses, dialect, version)?;
    Ok(Plan {
        create: Some(create_table(&schema, &table, &lines, dialect)),
        schema,
        table,
        dialect,
        targets,
        nameless: Vec::new(),
        left_out,
        notes,
    })
}

/// A note for each column that became a text although most of its values look like numbers or
/// dates, with the option that would change that.
fn why_texts(
    rows: &mut Rows,
    reading: &Reading,
    targets: &[Target],
    guesses: &[Guess],
    dialect: Dialect,
    version: u32,
) -> Result<Vec<String>, Failure> {
    let is_known = |guess: &Guess| guess.is_known(dialect, version);
    let odd: Vec<_> = targets
        .iter()
        .filter_map(|target| Some((target, guesses[target.from].odd(dialect, version)?)))
        .collect();
    if odd.is_empty() {
        return Ok(Vec::new());
    }
    let others = better(rows, reading)?;
    let mut notes = Vec::new();
    for (target, odd) in odd {
        let place = odd.line.map_or(String::new(), |line| {
            format!(" of {} {line}, where", rows.unit)
        });
        let mut note = match place.is_empty() {
            true => format!(
                "{} is a text, because {}.",
                quoted(&target.given_name),
                odd.text
            ),
            false => format!(
                "{} is a text because{place} {}.",
                quoted(&target.given_name),
                odd.text
            ),
        };
        let mut helps: Vec<(String, String)> = Vec::new();
        for (change, guesses_then) in &others {
            let is_of_kind = matches!(
                (change, odd.like),
                (Change::Numbers(_), Like::Numbers) | (Change::Dates(_), Like::Dates)
            );
            let then = &guesses_then[target.from];
            let option = super::advice::in_words(std::slice::from_ref(change), reading.numbers);
            if !is_of_kind {
                continue;
            } else if is_known(then) {
                let type_name = then.type_name(dialect, version);
                let worse = targets.iter().find(|other| {
                    is_known(&guesses[other.from]) && !is_known(&guesses_then[other.from])
                });
                match worse {
                    None => helps.push((option, type_name)),
                    Some(worse) => {
                        note += &format!(
                            " It would be a `{type_name}` {option}, but then {} would be a text.",
                            quoted(&worse.given_name)
                        );
                    }
                }
            } else if let Some(left) = then.odd(dialect, version)
                && left.line > odd.line
                && let Some(line) = left.line
            {
                note += &format!(
                    " It is one {option} too, because of {} {line}, where {}.",
                    rows.unit, left.text
                );
            }
        }
        if let Some((_, type_name)) = helps.first() {
            let options: Vec<&str> = helps.iter().map(|(option, _)| &**option).collect();
            note += &format!(" It is a `{type_name}` {}.", options.join(", or "));
        }
        notes.push(note);
    }
    Ok(notes)
}

/// A database cuts a name that is too long without a word, and two of them can become the same.
fn check_name(column: &str, name: &str, from: usize, dialect: Dialect) -> Result<(), Failure> {
    let most = match dialect {
        Dialect::Postgres => 63,
        Dialect::Mysql => 64,
        Dialect::Oracle => 128,
        Dialect::Sqlite => usize::MAX,
    };
    if column.is_empty() {
        return Err(format!(
            "column {} of the file has no name. --map {} gives it one",
            from + 1,
            in_shell(&format!("{name}=column"))
        )
        .into());
    } else if column.len() > most || column.contains(char::is_control) {
        return Err(format!(
            "{} can't be the name of a column here. --map gives it another",
            quoted(column)
        )
        .into());
    }
    Ok(())
}
