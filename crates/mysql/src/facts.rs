//! Whether a table is simple: a change of its rows then reaches no others than its keys say, runs
//! nothing but triggers, which are told, and can be undone. Generated columns, defaults and checks
//! can't call functions of people here. Only a default of MariaDB can set a sequence.

use querent_core::{
    Error,
    facts::{
        Change, Doubt, Facts, FollowUp, MissingRight, ObjectName, Question, Reference, TableFacts,
    },
};

use crate::{
    grants,
    wire::{TextRow, Wire},
};

/// Columns of `information_schema.tables` that were looked at for this file. A test fails when a
/// server has another one.
pub const KNOWN_COLUMNS: &str = "TABLE_CATALOG TABLE_SCHEMA TABLE_NAME TABLE_TYPE ENGINE VERSION \
    ROW_FORMAT TABLE_ROWS AVG_ROW_LENGTH DATA_LENGTH MAX_DATA_LENGTH INDEX_LENGTH DATA_FREE \
    AUTO_INCREMENT CREATE_TIME UPDATE_TIME CHECK_TIME TABLE_COLLATION CHECKSUM CREATE_OPTIONS \
    TABLE_COMMENT MAX_INDEX_LENGTH TEMPORARY";

const SYSTEM: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];

const HIDDEN: Doubt = "can have triggers that this login has no right to see";

/// A text for a query. The session has its usual quotes back while this runs.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
}

fn at(row: &TextRow, place: usize) -> &str {
    row.get(place)
        .and_then(Option::as_deref)
        .unwrap_or_default()
}

/// A transaction that has read a table keeps others from changing its definition until it ends. A
/// new trigger has to wait for that too.
pub async fn hold(wire: &mut Wire, tables: &[ObjectName]) -> Result<(), Error> {
    let quoted = |name: &str| format!("`{}`", name.replace('`', "``"));
    for table in tables {
        let schema = table.schema.as_deref();
        let schema = schema.map_or(String::new(), |schema| quoted(schema) + ".");
        let sql = format!("select 1 from {schema}{} limit 0", quoted(&table.name));
        // Without the right to read it, there is no lock. The facts say the rest.
        if let Err(error) = wire.query(&sql).await
            && wire.lost
        {
            return Err(error);
        }
    }
    Ok(())
}

struct Names {
    ignores_case: bool,
    /// Where names without a schema are looked for.
    schema: String,
}

impl Names {
    /// The server finds more than it means: some of its tables compare without capitals and marks
    /// although two tables can differ in nothing else.
    fn is_same(&self, one: &str, other: &str) -> bool {
        self.folded(one) == self.folded(other)
    }

    fn folded(&self, text: &str) -> String {
        match self.ignores_case {
            true => text.to_lowercase(),
            false => text.to_owned(),
        }
    }
}

pub async fn load(wire: &mut Wire, question: &Question) -> Result<Facts, Error> {
    let session = wire
        .query("select @@lower_case_table_names, database()")
        .await?;
    let session = session.first();
    let names = Names {
        ignores_case: session.is_none_or(|row| at(row, 0) != "0"),
        schema: session.map_or(String::new(), |row| at(row, 1).to_owned()),
    };
    let rights = grants::load(wire, false).await?;
    let mut tables = Vec::new();
    for name in &question.tables {
        tables.push(table(wire, name, &names, &rights).await?);
    }
    Ok(Facts {
        tables,
        // Nobody can define one.
        types: vec![Some("isn't a type that Querent knows"); question.types.len()],
        sequences: vec![false; question.sequences.len()],
        routines: routines(wire, &question.routines).await?,
        doubt: None,
        definition_doubt: None,
        ignores_case: names.ignores_case,
        new_schema: names.schema,
    })
}

/// Functions of somebody with one of these names. The server calls its own one when it has one, but
/// which it has depends on its version, and MariaDB lacks some of MySQL. Without a schema in front,
/// only those of the current one are meant. One that this login may not call isn't there.
async fn routines(wire: &mut Wire, names: &[String]) -> Result<Vec<String>, Error> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let list: Vec<String> = names.iter().map(|name| literal(name)).collect();
    let sql = format!(
        "select routine_name from information_schema.routines \
         where routine_schema = database() and routine_name in ({})",
        list.join(", ")
    );
    let rows = wire.query(&sql).await?;
    let is_there = |name: &&String| {
        let name = name.to_lowercase();
        rows.iter().any(|row| at(row, 0).to_lowercase() == name)
    };
    Ok(names.iter().filter(is_there).cloned().collect())
}

/// Nothing when this login sees the triggers of all tables of its database, or has none.
pub async fn missing_right(wire: &mut Wire) -> Result<Option<MissingRight>, Error> {
    let session = wire
        .query("select @@lower_case_table_names, database(), current_user()")
        .await?;
    let Some(session) = session.first() else {
        return Ok(None);
    };
    let (schema, login) = (at(session, 1), at(session, 2));
    let Some((user, host)) = login.rsplit_once('@').filter(|_| !schema.is_empty()) else {
        return Ok(None);
    };
    let names = Names {
        ignores_case: at(session, 0) != "0",
        schema: schema.to_owned(),
    };
    let rights = grants::load(wire, false).await?;
    let sql = format!(
        "select table_name from information_schema.tables \
         where table_schema = {} and table_type = 'BASE TABLE'",
        literal(schema)
    );
    let tables = wire.query(&sql).await?;
    let is_hidden = |table: &str| !sees_triggers(&rights, schema, table, &names);
    let is_missing = match tables.is_empty() {
        true => is_hidden(""),
        false => tables.iter().any(|row| is_hidden(at(row, 0))),
    };
    Ok(is_missing.then(|| MissingRight {
        name: "TRIGGER".to_owned(),
        grant: format!(
            "grant trigger on {}.* to {}@{}",
            place_in_grants(&rights, &names),
            literal(user),
            literal(host)
        ),
    }))
}

/// The database as the grants of this login write it already, which can be with `%` or a backslash.
/// The server takes only one of several that fit. So another way to write it could do nothing, or
/// take away what the old one gives. Without one, it is written so that no other database fits.
fn place_in_grants(rights: &[String], names: &Names) -> String {
    let quoted = |name: &str| format!("`{}`", name.replace('`', "``"));
    let letters = |text: &str| -> Vec<char> { names.folded(text).chars().collect() };
    let written = rights.iter().find_map(|line| {
        let (schema, table) = grants::parse(line)?.names()?;
        let schema = schema.filter(|_| table.is_none())?;
        let fits = names.is_same(&schema, &names.schema)
            || is_like(&letters(&schema), &letters(&names.schema));
        fits.then_some(schema)
    });
    quoted(&written.unwrap_or_else(|| {
        let letters = names.schema.chars();
        let escaped = letters.flat_map(|letter| {
            let is_special = matches!(letter, '_' | '%' | '\\');
            is_special.then_some('\\').into_iter().chain([letter])
        });
        escaped.collect()
    }))
}

async fn table(
    wire: &mut Wire,
    name: &ObjectName,
    names: &Names,
    rights: &[String],
) -> Result<Option<TableFacts>, Error> {
    let schema = name.schema.as_deref().unwrap_or(&names.schema);
    let place = (literal(schema), literal(&name.name));
    let sql = format!(
        "select table_schema, table_name, table_type, engine from information_schema.tables \
         where table_schema = {} and table_name = {}",
        place.0, place.1
    );
    let is_it = |row: &TextRow, schema_at: usize, name_at: usize| {
        names.is_same(at(row, schema_at), schema) && names.is_same(at(row, name_at), &name.name)
    };
    let found = wire.query(&sql).await?;
    let Some(found) = found.into_iter().find(|row| is_it(row, 0, 1)) else {
        return Ok(None);
    };
    let (kind, engine) = (at(&found, 2).to_owned(), at(&found, 3).to_owned());
    let is_view = kind.ends_with("VIEW");
    let is_innodb = engine.eq_ignore_ascii_case("innodb");
    let mut table = TableFacts {
        schema: at(&found, 0).to_owned(),
        name: at(&found, 1).to_owned(),
        keeps_changes: !is_view && !is_innodb,
        ..TableFacts::default()
    };
    table.doubt = if SYSTEM.contains(&&*schema.to_lowercase()) {
        Some("belongs to the database itself")
    } else if is_view {
        Some("is a view")
    } else if !is_innodb {
        Some("has an engine that can't undo a change, or keeps its rows elsewhere")
    } else if kind != "BASE TABLE" {
        Some("isn't an ordinary table")
    } else if !sees_triggers(rights, &table.schema, &table.name, names) {
        Some(HIDDEN)
    } else {
        None
    };

    let sql = format!(
        "select table_schema, table_name, column_name, extra, column_default \
         from information_schema.columns \
         where table_schema = {} and table_name = {} order by ordinal_position",
        place.0, place.1
    );
    let rows = wire.query(&sql).await?;
    for row in rows.iter().filter(|row| is_it(row, 0, 1)) {
        let (name, extra) = (at(row, 2).to_owned(), at(row, 3).to_lowercase());
        // `DEFAULT_GENERATED` is only a default.
        let computed = ["virtual", "stored", "persistent", "on update"];
        if computed.iter().any(|word| extra.contains(word)) {
            table.also_change.push(name.clone());
        }
        table.columns.push(name);
        if wire.mariadb && at(row, 4).to_lowercase().contains("setval(") {
            table.doubt = table.doubt.or(Some("has a default that sets a sequence"));
        }
    }

    let sql = format!(
        "select event_object_schema, event_object_table, event_manipulation \
         from information_schema.triggers \
         where event_object_schema = {} and event_object_table = {}",
        place.0, place.1
    );
    for row in wire
        .query(&sql)
        .await?
        .iter()
        .filter(|row| is_it(row, 0, 1))
    {
        let kind = match at(row, 2) {
            "INSERT" => Change::Insert,
            "UPDATE" => Change::Update,
            "DELETE" => Change::Delete,
            // MariaDB can have one trigger for several kinds since version 12.
            _ => {
                table.doubt = table.doubt.or(Some("has triggers of a new kind"));
                continue;
            }
        };
        if !table.triggers.contains(&kind) {
            table.triggers.push(kind);
        }
    }
    table.referred_by = references(wire, &place, |row| is_it(row, 2, 3)).await?;
    Ok(Some(table))
}

/// The keys that lead to a table. Those of tables that this login may not read aren't there, and
/// the server doesn't tell.
async fn references(
    wire: &mut Wire,
    place: &(String, String),
    is_it: impl Fn(&TextRow) -> bool,
) -> Result<Vec<Reference>, Error> {
    let sql = format!(
        "select k.table_schema, k.table_name, k.referenced_table_schema, k.referenced_table_name, \
             k.constraint_name, k.column_name, k.referenced_column_name, r.delete_rule, \
             r.update_rule \
         from information_schema.key_column_usage k \
         left join information_schema.referential_constraints r \
             on r.constraint_schema = k.constraint_schema \
             and r.constraint_name = k.constraint_name and r.table_name = k.table_name \
         where k.referenced_table_schema = {} and k.referenced_table_name = {} \
         order by 1, 2, 5, k.ordinal_position",
        place.0, place.1
    );
    let follow_up = |rule: &str| match rule {
        "NO ACTION" | "RESTRICT" => FollowUp::Nothing,
        "CASCADE" => FollowUp::Cascade,
        _ => FollowUp::Set,
    };
    let mut found: Vec<(String, Reference)> = Vec::new();
    for row in wire.query(&sql).await?.iter().filter(|row| is_it(row)) {
        let (schema, name, key) = (at(row, 0), at(row, 1), at(row, 4));
        let is_last = |(last, one): &(String, Reference)| {
            last == key && one.schema == schema && one.name == name
        };
        if !found.last().is_some_and(is_last) {
            let new = Reference {
                schema: schema.to_owned(),
                name: name.to_owned(),
                on_delete: follow_up(at(row, 7)),
                on_update: follow_up(at(row, 8)),
                ..Reference::default()
            };
            found.push((key.to_owned(), new));
        }
        if let Some((_, one)) = found.last_mut() {
            one.columns.push(at(row, 5).to_owned());
            one.target_columns.push(at(row, 6).to_owned());
        }
    }
    Ok(found.into_iter().map(|(_, one)| one).collect())
}

/// The name of a database in a grant can have `%` and `_`, which stand for others.
fn is_like(pattern: &[char], text: &[char]) -> bool {
    match pattern {
        [] => text.is_empty(),
        ['%', rest @ ..] => (0..=text.len()).any(|at| is_like(rest, &text[at..])),
        ['\\', wanted, rest @ ..] => text
            .split_first()
            .is_some_and(|(first, text)| first == wanted && is_like(rest, text)),
        [wanted, rest @ ..] => text.split_first().is_some_and(|(first, text)| {
            (*wanted == '_' || first == wanted) && is_like(rest, text)
        }),
    }
}

/// Whether the server shows every trigger of this table. It hides them without a word from a login
/// that has no right `TRIGGER` there.
fn sees_triggers(rights: &[String], schema: &str, table: &str, names: &Names) -> bool {
    let has_it = |privileges: &[String]| {
        let mut privileges = privileges.iter();
        privileges.any(|one| matches!(&**one, "TRIGGER" | "ALL PRIVILEGES" | "ALL"))
    };
    let letters = |text: &str| -> Vec<char> { names.folded(text).chars().collect() };
    let (mut everywhere, mut here) = (false, false);
    // Of several names of databases that fit, the server takes one, and it isn't easy to say which.
    let mut for_schema = Vec::new();
    for line in rights {
        let taken = line
            .strip_prefix("REVOKE ")
            .map(|rest| format!("GRANT {}", rest.replacen(" FROM ", " TO ", 1)));
        let Some(grant) = grants::parse(taken.as_deref().unwrap_or(line)) else {
            continue;
        };
        let Some((of_schema, of_table)) = grant.names() else {
            continue;
        };
        let fits = of_schema.as_ref().is_none_or(|pattern| {
            pattern == schema || is_like(&letters(pattern), &letters(schema))
        });
        if taken.is_some() {
            if fits && has_it(&grant.privileges) {
                return false;
            }
            continue;
        }
        match (of_schema, of_table) {
            (None, _) => everywhere |= has_it(&grant.privileges),
            (Some(_), None) if fits => for_schema.push(has_it(&grant.privileges)),
            (Some(name), Some(of_table)) => {
                here |= names.is_same(&name, schema)
                    && names.is_same(&of_table, table)
                    && has_it(&grant.privileges);
            }
            _ => {}
        }
    }
    everywhere || here || !for_schema.is_empty() && for_schema.iter().all(|has| *has)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_triggers_are_known_from_the_rights_on_exactly_this_table() {
        let names = Names {
            ignores_case: false,
            schema: "shop".to_owned(),
        };
        let sees = |lines: &[&str]| {
            let lines: Vec<String> = lines.iter().map(|one| (*one).to_owned()).collect();
            sees_triggers(&lines, "shop", "orders", &names)
        };
        for lines in [
            &["GRANT SELECT, TRIGGER ON *.* TO `a`@`%`"][..],
            &["GRANT ALL PRIVILEGES ON `shop`.* TO `a`@`%`"],
            &["GRANT ALL PRIVILEGES ON `sh%`.* TO `a`@`%` WITH GRANT OPTION"],
            &[
                "GRANT USAGE ON *.* TO `a`@`%`",
                "GRANT TRIGGER ON `shop`.`orders` TO `a`@`%`",
            ],
            &[
                "GRANT TRIGGER ON `s_op`.* TO `a`@`%`",
                "REVOKE TRIGGER ON `mysql`.* FROM `a`@`%`",
            ],
        ] {
            assert!(sees(lines), "{lines:?}");
        }
        for lines in [
            &["GRANT SELECT ON *.* TO `a`@`%`"][..],
            &["GRANT TRIGGER ON `shop`.`other` TO `a`@`%`"],
            &["GRANT TRIGGER ON `Shop`.* TO `a`@`%`"],
            &["GRANT TRIGGER ON `sh\\%`.* TO `a`@`%`"],
            &[
                "GRANT TRIGGER ON `sh%`.* TO `a`@`%`",
                "GRANT SELECT ON `shop`.* TO `a`@`%`",
            ],
            &[
                "GRANT TRIGGER ON *.* TO `a`@`%`",
                "REVOKE TRIGGER ON `shop`.* FROM `a`@`%`",
            ],
            &["GRANT TRIGGER ON PROCEDURE `shop`.`orders` TO `a`@`%`"],
            &[],
        ] {
            assert!(!sees(lines), "{lines:?}");
        }
    }
}
