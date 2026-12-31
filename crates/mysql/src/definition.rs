//! SQL that would create an object again, as `show create` writes it.

use querent_core::{
    Error, ErrorKind,
    catalog::{ObjectKind, ObjectPath},
};

use crate::wire::Wire;

fn quoted(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn not_found(object: &ObjectPath) -> Error {
    Error::new(
        ErrorKind::NotFound,
        format!("there is no {}.{} of this kind", object.schema, object.name),
    )
}

/// One column of the first row of a `show create` statement.
async fn show(
    wire: &mut Wire,
    what: &str,
    object: &ObjectPath,
    name: &str,
    column: usize,
) -> Result<String, Error> {
    let full = format!("{}.{}", quoted(&object.schema), quoted(name));
    let rows = wire
        .query(&format!("show create {what} {full}"))
        .await
        .map_err(|error| match error.code.as_deref() {
            Some("1049" | "1146" | "1305" | "1360" | "4089") => not_found(object),
            _ => error,
        })?;
    let row = rows.into_iter().next().ok_or_else(|| not_found(object))?;
    row.into_iter().nth(column).flatten().ok_or_else(|| {
        Error::new(
            ErrorKind::Statement,
            format!("the database doesn't show this user how {full} is made"),
        )
        .hint("Its source needs the `SHOW_ROUTINE` right, or `SELECT` on `*.*`.")
    })
}

pub async fn load(wire: &mut Wire, object: &ObjectPath) -> Result<String, Error> {
    let name = &object.name;
    // A zero byte would end the name in the server's eyes, and it can't be part of one.
    if name.contains('\0') || object.schema.contains('\0') {
        return Err(not_found(object));
    }
    let text = match object.kind {
        // The same for views.
        ObjectKind::Relation => show(wire, "table", object, name, 1).await?,
        ObjectKind::Sequence if wire.mariadb => show(wire, "sequence", object, name, 1).await?,
        ObjectKind::Routine => {
            let kind = match object.signature.as_deref() {
                Some("procedure") => "procedure",
                _ => "function",
            };
            show(wire, kind, object, name, 2).await?
        }
        ObjectKind::Trigger => show(wire, "trigger", object, name, 2).await?,
        // It has no statement of its own, but a line in the one of its table.
        ObjectKind::Index => {
            let table = object
                .relation
                .as_deref()
                .ok_or_else(|| not_found(object))?;
            let whole = show(wire, "table", object, table, 1).await?;
            let start = if name == "PRIMARY" {
                "PRIMARY KEY ".to_owned()
            } else {
                format!("KEY {} ", quoted(name))
            };
            let line = whole
                .lines()
                .map(|line| line.trim().trim_end_matches(','))
                .find(|line| {
                    let line = ["UNIQUE ", "FULLTEXT ", "SPATIAL "]
                        .iter()
                        .find_map(|kind| line.strip_prefix(kind))
                        .unwrap_or(line);
                    line.starts_with(&start)
                })
                .ok_or_else(|| not_found(object))?;
            format!(
                "alter table {}.{} add {line}",
                quoted(&object.schema),
                quoted(table)
            )
        }
        ObjectKind::Sequence | ObjectKind::Type => return Err(not_found(object)),
    };
    Ok(format!("{};\n", text.trim_end().trim_end_matches(';')))
}
