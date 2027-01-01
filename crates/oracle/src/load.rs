//! Writes rows into a table with one `insert` that runs once for each row, all in one request.
//! The values travel as texts, and the statement names the form that each of them has.

use querent_core::{Converted, Error, ErrorKind, LoadError, LoadRow, LoadTarget};

use crate::{
    call::{self, Bind, BoundColumn, Many},
    capabilities,
    column::Travel,
    error,
    server::{Server, Whose},
};

/// Longer texts can only go into the types for large values.
const LONGEST_SHORT: usize = 4000;

/// `to_number` has no way to say what the point means, so the session has to know.
pub const FOR_FILES: &str = "alter session set nls_numeric_characters = '.,'";

struct Column {
    /// Its place in the rows.
    at: usize,
    written: String,
    /// What the statement makes of the text, with `?` for it.
    form: &'static str,
    /// Hexadecimal digits that travel as bytes.
    is_bytes: bool,
    longest: usize,
}

/// A time with a zone travels as two values: the moment, and the zone that it is kept in. A region
/// alone has two moments for the same time once a year. Oracle takes a variable there only in
/// parentheses.
const WITH_ZONE: &str = "to_timestamp_tz(?, 'SYYYY-MM-DD HH24:MI:SS.FF TZH:TZM') at time zone (?)";

fn form(type_name: &str) -> &'static str {
    let name = type_name.to_ascii_uppercase();
    let is = |start: &str| name.starts_with(start);
    if name == "DATE" {
        "to_date(?, 'SYYYY-MM-DD HH24:MI:SS')"
    } else if is("TIMESTAMP") && name.contains("ZONE") {
        WITH_ZONE
    } else if is("TIMESTAMP") {
        "to_timestamp(?, 'SYYYY-MM-DD HH24:MI:SS.FF')"
    } else if is("INTERVAL DAY") {
        "to_dsinterval(?)"
    } else if is("INTERVAL YEAR") {
        "to_yminterval(?)"
    } else if is("BINARY_FLOAT") {
        "to_binary_float(?)"
    } else if is("BINARY_DOUBLE") {
        "to_binary_double(?)"
    } else if is("BOOLEAN") {
        "to_boolean(?)"
    } else if is("NUMBER") || is("FLOAT") {
        "to_number(?)"
    } else {
        "?"
    }
}

/// What a column of this type makes of a value. `cast` does the same as `insert`, except that it
/// cuts the seconds of an interval, which `insert` rounds.
fn as_stored(form: &str, type_name: &str) -> String {
    let digits = type_name
        .to_ascii_uppercase()
        .split_once("TO SECOND(")
        .and_then(|(_, rest)| rest.trim_end_matches(')').parse::<usize>().ok());
    match digits {
        Some(digits) if digits < 9 => {
            let half = format!("0.{}5", "0".repeat(digits));
            format!(
                "(select cast(v + case when v < interval '0' second \
                 then interval '-{half}' second(2,9) else interval '{half}' second(2,9) end \
                 as {type_name}) from (select {form} v from sys.dual))"
            )
        }
        _ => format!("cast({form} as {type_name})"),
    }
}

/// `2024-01-31 12:00:00 +01:00 EUROPE/BERLIN` as the moment and its zone.
fn moment_and_zone(value: &str) -> (&str, &str) {
    match value.rsplit_once(' ') {
        // An offset alone is a zone too.
        Some((_, zone)) if zone.starts_with(['+', '-']) => (value, zone),
        Some((moment, region)) => (moment, region),
        None => (value, "+00:00"),
    }
}

/// Puts the numbers of its values into a form.
fn numbered(form: &str, next: &mut usize) -> String {
    let mut text = String::new();
    for (at, part) in form.split('?').enumerate() {
        if at > 0 {
            text += &format!(":{next}");
            *next += 1;
        }
        text += part;
    }
    text
}

pub async fn load(
    server: &mut Server,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<u64, LoadError> {
    check_characters(server, target, rows).await?;
    let longest = |at: usize| {
        let values = rows.iter().filter_map(|row| row.get(at)?.as_deref());
        values.map(str::len).max().unwrap_or(0)
    };
    let mut columns: Vec<Column> = target
        .columns
        .iter()
        .enumerate()
        .map(|(at, column)| {
            let name = column.type_name.to_ascii_uppercase();
            let is_bytes = name.starts_with("RAW") || name == "BLOB" || name == "LONG RAW";
            Column {
                at,
                written: column.written.clone(),
                form: form(&column.type_name),
                is_bytes,
                longest: longest(at) / if is_bytes { 2 } else { 1 },
            }
        })
        .collect();
    // The server wants the long values behind all others.
    columns.sort_by_key(|column| column.longest > LONGEST_SHORT);
    let names: Vec<&str> = columns.iter().map(|c| c.written.as_str()).collect();
    let mut next = 1;
    let values: Vec<String> = columns
        .iter()
        .map(|column| numbered(column.form, &mut next))
        .collect();
    let text = format!(
        "insert into {} ({}) values ({})",
        target.table,
        names.join(", "),
        values.join(", ")
    );
    let bound: Vec<BoundColumn> = columns
        .iter()
        .flat_map(|column| {
            let bound = bound(column);
            std::iter::repeat_n(bound, column.form.matches('?').count())
        })
        .collect();
    let mut packed = Vec::with_capacity(rows.len());
    for (number, row) in rows.iter().enumerate() {
        let mut values = Vec::with_capacity(columns.len());
        for column in &columns {
            let value = row.get(column.at).and_then(Option::as_deref);
            if column.form == WITH_ZONE {
                let parts = value.map(moment_and_zone);
                let bytes = |text: &str| text.as_bytes().to_vec();
                values.push(parts.map(|(moment, _)| bytes(moment)));
                values.push(parts.map(|(_, zone)| bytes(zone)));
                continue;
            }
            values.push(match value {
                Some(digits) if column.is_bytes => {
                    Some(bytes(digits).ok_or_else(|| LoadError {
                        row: Some(number),
                        column: Some(target.columns[column.at].name.clone()),
                        error: Box::new(Error::new(
                            ErrorKind::Statement,
                            "these are no hexadecimal digits",
                        )),
                    })?)
                }
                value => value.map(|value| value.as_bytes().to_vec()),
            });
        }
        packed.push(values);
    }
    let request = call::execute_many(
        server.wire.fields,
        &Many {
            text: &text,
            columns: &bound,
            rows: &packed,
        },
    );
    let done = server.try_simple(Whose::Caller, &request).await?;
    server.close_later(done.cursor);
    let Some(failure) = &done.error else {
        return Ok(done.rows);
    };
    let column = name_in(&failure.text);
    let error = server.judge(error::plain(failure)).await;
    // The rows before it are in the table.
    let row = usize::try_from(done.rows)
        .ok()
        .filter(|row| *row < rows.len());
    Err(LoadError {
        error: Box::new(error),
        row,
        column,
    })
}

fn bound(column: &Column) -> BoundColumn {
    BoundColumn {
        travel: match (column.is_bytes, column.longest > LONGEST_SHORT) {
            (false, false) => Travel::VARCHAR,
            (false, true) => Travel::LONG,
            (true, false) => Travel::RAW,
            (true, true) => Travel::LONG_RAW,
        },
        size: column.longest.max(1) as u64,
    }
}

/// See `Session::structure`.
pub async fn structure(
    server: &mut Server,
    target: &LoadTarget,
    lock: bool,
) -> Result<String, Error> {
    if lock {
        // What an `insert` takes too. It keeps everybody from changing the columns.
        let lock = format!("lock table {} in row exclusive mode", target.table);
        server.command(Whose::Caller, &lock).await?;
    }
    let schema = match target.schema.as_str() {
        "" => server.schema.clone(),
        schema => schema.to_owned(),
    };
    let (mut schema, mut name) = (schema, target.name.clone());
    // A synonym can stand for another one.
    for _ in 0..5 {
        let found = columns_of(server, &schema, &name).await?;
        if !found.is_empty() {
            return Ok(format!("{schema}.{name}\n{found}"));
        }
        let behind = server
            .ask(
                "select table_owner, table_name from sys.all_synonyms \
                 where owner = :1 and synonym_name = :2 and db_link is null",
                &[Bind::Text(&schema), Bind::Text(&name)],
            )
            .await?;
        match behind.into_iter().next().as_deref() {
            Some([Some(owner), Some(table)]) => (schema, name) = (owner.clone(), table.clone()),
            _ => break,
        }
    }
    Ok(String::new())
}

async fn columns_of(server: &mut Server, schema: &str, name: &str) -> Result<String, Error> {
    let rows = server
        .ask(
            "select column_id, column_name, data_type, data_type_owner, data_length, \
             data_precision, data_scale, char_length, char_used, nullable, virtual_column, \
             identity_column from sys.all_tab_cols where owner = :1 and table_name = :2 \
             order by internal_column_id",
            &[Bind::Text(schema), Bind::Text(name)],
        )
        .await?;
    Ok(rows.iter().map(|row| format!("{row:?}\n")).collect())
}

/// Values that go into one question.
const ASKED_AT_ONCE: usize = 100;

/// See `Session::convert`. Only for the types whose values can change on their way.
pub async fn convert(
    server: &mut Server,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
    let mut converted: Vec<Vec<Option<Converted>>> =
        rows.iter().map(|row| vec![None; row.len()]).collect();
    for (at, column) in target.columns.iter().enumerate() {
        let is_json = column.type_name.eq_ignore_ascii_case("json");
        let form = match form(&column.type_name) {
            _ if is_json => "json_serialize(json(?) returning clob)".to_owned(),
            // Its digits are known to fit, and `cast` doesn't take this.
            WITH_ZONE => WITH_ZONE.to_owned(),
            form => as_stored(form, &column.type_name),
        };
        // Longer texts can't be a value of a question. Nobody can compare them then.
        let short = |row: &LoadRow| row[at].clone().filter(|value| value.len() <= LONGEST_SHORT);
        // Without any value, the question is whether the statement works at all.
        if rows.iter().flatten().all(Option::is_none) {
            let text = format!("select {} from sys.dual", form.replace('?', "null"));
            server.ask(&text, &[]).await?;
            continue;
        }
        let values: Vec<(usize, String)> = rows
            .iter()
            .enumerate()
            .filter_map(|(number, row)| Some((number, short(row)?)))
            .collect();
        for values in values.chunks(ASKED_AT_ONCE) {
            let mut next = 1;
            let mut binds = Vec::new();
            let mut parts = Vec::new();
            for (number, value) in values {
                parts.push(format!(
                    "select {number}, {} from sys.dual",
                    numbered(&form, &mut next)
                ));
                if form.contains(WITH_ZONE) {
                    let (moment, zone) = moment_and_zone(value);
                    binds.extend([Bind::Text(moment), Bind::Text(zone)]);
                } else {
                    binds.push(Bind::Text(value));
                }
            }
            let found = server.ask(&parts.join(" union all "), &binds).await;
            let found = found.map_err(|error| LoadError {
                column: Some(column.name.clone()),
                row: match values {
                    [(number, _)] => Some(*number),
                    _ => None,
                },
                error: Box::new(error),
            })?;
            for row in found {
                let mut row = row.into_iter();
                let number = row.next().flatten().and_then(|n| n.parse::<usize>().ok());
                if let Some(place) = number.and_then(|number| converted.get_mut(number)) {
                    place[at] = Some(Converted {
                        stored: row.next().flatten(),
                        unlimited: None,
                    });
                }
            }
        }
    }
    Ok(converted)
}

/// From `value too large for column "SHOP"."ORDERS"."NOTE" (actual: 30, maximum: 20)`.
fn name_in(text: &str) -> Option<String> {
    let mut parts = text.lines().next()?.split("\".\"");
    let (_, table, column) = (parts.next()?, parts.next()?, parts.next()?);
    let (name, _) = column.split_once('"')?;
    (!table.contains('"')).then(|| name.to_owned())
}

fn bytes(digits: &str) -> Option<Vec<u8>> {
    let digits = digits.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    let digit = |byte: u8| char::from(byte).to_digit(16);
    digits
        .chunks(2)
        .map(|pair| u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?).ok())
        .collect()
}

/// A database that doesn't store Unicode would put another character in the place of one that it
/// doesn't have, without a word.
async fn check_characters(
    server: &mut Server,
    target: &LoadTarget,
    rows: &[LoadRow],
) -> Result<(), LoadError> {
    if server.wire.charset == capabilities::UTF8 {
        return Ok(());
    }
    for (number, row) in rows.iter().enumerate() {
        for (value, column) in row.iter().zip(&target.columns) {
            let new = value.iter().flat_map(|value| value.chars());
            let new: String = new
                .filter(|c| !c.is_ascii() && !server.stored_characters.contains(c))
                .collect();
            if new.is_empty() {
                continue;
            }
            if let Some(bad) = server.first_not_stored(&new).await? {
                return Err(LoadError {
                    row: Some(number),
                    column: Some(column.name.clone()),
                    error: Box::new(Error::new(
                        ErrorKind::Statement,
                        format!("this database can't store the character `{bad}`"),
                    )),
                });
            }
            server.stored_characters.extend(new.chars());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_with_a_region_keeps_its_offset() {
        for (value, moment, zone) in [
            (
                "2024-10-27 02:30:00 +02:00 EUROPE/BERLIN",
                "2024-10-27 02:30:00 +02:00",
                "EUROPE/BERLIN",
            ),
            (
                "2024-01-01 00:00:00 -05:30",
                "2024-01-01 00:00:00 -05:30",
                "-05:30",
            ),
        ] {
            assert_eq!(moment_and_zone(value), (moment, zone));
        }
        let mut next = 3;
        assert_eq!(numbered("f(?) at ?", &mut next), "f(:3) at :4");
        assert_eq!(next, 5);
    }

    #[test]
    fn the_column_of_an_error_is_read_from_its_message() {
        for (text, name) in [
            (
                "ORA-12899: value too large for column \"SHOP\".\"T\".\"NOTE\" (actual: 3, maximum: 2)",
                Some("NOTE"),
            ),
            (
                "ORA-01400: cannot insert NULL into (\"SHOP\".\"T\".\"Order No\")\nHelp: x",
                Some("Order No"),
            ),
            ("ORA-00001: unique constraint (SHOP.PK) violated", None),
        ] {
            assert_eq!(name_in(text).as_deref(), name);
        }
    }
}
