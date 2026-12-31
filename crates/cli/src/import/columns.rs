//! Which column of the file goes into which column of the table.

use std::io::{self, BufRead, Write};

use querent_core::catalog::{Relation, RelationColumn};

use crate::{
    Failure,
    terminal::{self, note, quoted},
};

/// `--map`: a name of the file, and a column or nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Map {
    pub name: String,
    pub column: Option<String>,
}

pub fn map(text: &str) -> Result<Map, String> {
    // Names in files have more of these than names of columns.
    let (name, column) = text
        .rsplit_once('=')
        .ok_or("write it as 'name in the file=column', or 'name in the file=' to leave it out")?;
    Ok(Map {
        name: name.to_owned(),
        column: Some(column.to_owned()).filter(|column| !column.is_empty()),
    })
}

/// A column of the file that goes into the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pair {
    /// In the file.
    pub from: usize,
    /// In the table.
    pub to: usize,
}

/// The columns of the file that have a name in `maps` go where that says.
pub fn mapped(names: &[String], maps: &[Map]) -> Result<Vec<Option<Map>>, Failure> {
    let mut found: Vec<Option<Map>> = vec![None; names.len()];
    for map in maps {
        let at = names.iter().position(|name| *name == map.name);
        let at = at.ok_or_else(|| {
            let known: Vec<String> = names.iter().map(|name| quoted(name)).collect();
            format!(
                "--map names {}, which the file doesn't have. It has {}",
                quoted(&map.name),
                known.join(", ")
            )
        })?;
        if found[at].replace(map.clone()).is_some() {
            return Err(format!("--map names {} twice", quoted(&map.name)).into());
        }
    }
    Ok(found)
}

/// The only one that a name can mean: with the same letters, or else with other capitals and
/// without blanks around it.
fn same_name(name: &str, columns: &[RelationColumn], names: &[String]) -> Option<usize> {
    if let Some(exact) = columns.iter().position(|column| column.name == name) {
        return Some(exact);
    }
    let fold = |name: &str| name.trim().to_lowercase();
    let wanted = fold(name);
    let mut same = (0..columns.len()).filter(|at| fold(&columns[*at].name) == wanted);
    let found = same.next().filter(|_| same.next().is_none())?;
    let mut twins = names.iter().filter(|other| fold(other) == wanted);
    (twins.next().is_some() && twins.next().is_none()).then_some(found)
}

/// Only for a question: `First Name` and `first_name`.
fn alike(name: &str, columns: &[RelationColumn]) -> Option<usize> {
    let bare = |name: &str| -> String {
        let letters = name.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    let wanted = bare(name);
    let mut same = (0..columns.len()).filter(|at| bare(&columns[*at].name) == wanted);
    same.next()
        .filter(|_| same.next().is_none() && !wanted.is_empty())
}

/// Finds a column for each name. What has none is asked, or refused when nobody is there.
pub fn pairs(
    names: &[String],
    maps: &[Map],
    relation: &Relation,
    can_ask: bool,
) -> Result<Vec<Pair>, Failure> {
    let columns = &relation.columns;
    let mut unknown = Vec::new();
    let mut found: Vec<Pair> = Vec::new();
    for (from, (name, map)) in names.iter().zip(mapped(names, maps)?).enumerate() {
        let to = match map {
            Some(Map { column: None, .. }) => continue,
            Some(Map {
                column: Some(column),
                ..
            }) => {
                let at = columns.iter().position(|known| known.name == column);
                Some(at.ok_or_else(|| {
                    format!(
                        "--map names a column {}, which the table doesn't have",
                        quoted(&column)
                    )
                })?)
            }
            None => same_name(name, columns, names),
        };
        match to {
            Some(to) => found.push(Pair { from, to }),
            None => unknown.push(from),
        }
    }
    let is_free = |found: &[Pair], to: usize| !found.iter().any(|pair| pair.to == to);
    if !unknown.is_empty() && !can_ask {
        let mut text = "the table has no column of the same name for: ".to_owned();
        let shown: Vec<String> = unknown.iter().map(|at| quoted(&names[*at])).collect();
        text += &shown.join(", ");
        for at in &unknown {
            let column = alike(&names[*at], columns).filter(|to| is_free(&found, *to));
            let column = column.map_or("column", |to| &columns[to].name);
            text += &format!("\n  --map '{}={column}'", names[*at].replace('\'', "'\\''"));
        }
        text += "\nWith nothing behind the =, the column of the file is left out.";
        return Err(text.into());
    }
    if !unknown.is_empty() {
        let free: Vec<String> = (0..columns.len())
            .filter(|to| is_free(&found, *to) && columns[*to].generated.is_none())
            .map(|to| columns[to].name.clone())
            .collect();
        note!(
            "Columns of the table without one in the file: {}",
            match free.is_empty() {
                true => "none".to_owned(),
                false => free
                    .iter()
                    .map(|name| quoted(name))
                    .collect::<Vec<_>>()
                    .join(", "),
            }
        );
    }
    for from in unknown {
        let likely = alike(&names[from], columns).filter(|to| is_free(&found, *to));
        if let Some(to) = ask(&names[from], columns, likely)? {
            found.push(Pair { from, to });
        }
    }
    found.sort_by_key(|pair| pair.from);
    for (at, pair) in found.iter().enumerate() {
        if let Some(other) = found[..at].iter().find(|other| other.to == pair.to) {
            return Err(format!(
                "{} and {} of the file would both go into {}",
                quoted(&names[other.from]),
                quoted(&names[pair.from]),
                quoted(&columns[pair.to].name)
            )
            .into());
        }
    }
    Ok(found)
}

/// Which column a name of the file means. Enter leaves it out, and nothing is taken for granted.
fn ask(name: &str, columns: &[RelationColumn], likely: Option<usize>) -> io::Result<Option<usize>> {
    if let Some(to) = likely
        && terminal::confirm(&format!(
            "Does {} of the file go into {}?",
            quoted(name),
            quoted(&columns[to].name)
        ))?
    {
        return Ok(Some(to));
    }
    loop {
        terminal::write_as_is(&format!(
            "Column of the table for {}, or Enter to leave it out: ",
            quoted(name)
        ));
        let mut answer = Vec::new();
        if io::stdin().lock().read_until(b'\n', &mut answer)? == 0 {
            return Err(terminal::end_of_input());
        }
        io::stderr().flush()?;
        let answer = String::from_utf8_lossy(&answer).trim().to_owned();
        if answer.is_empty() {
            return Ok(None);
        }
        if let Some(to) = columns.iter().position(|column| column.name == answer) {
            return Ok(Some(to));
        }
        note!("The table has no column {}.", quoted(&answer));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

    use super::*;

    fn relation(names: &[&str]) -> Relation {
        Relation {
            columns: names
                .iter()
                .map(|name| RelationColumn {
                    name: (*name).to_owned(),
                    ..RelationColumn::default()
                })
                .collect(),
            ..Relation::default()
        }
    }

    fn found(names: &[&str], maps: &[&str], table: &[&str]) -> Result<Vec<(usize, usize)>, String> {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let maps: Vec<Map> = maps.iter().map(|text| map(text).unwrap()).collect();
        let found = pairs(&names, &maps, &relation(table), false);
        found
            .map(|pairs| pairs.iter().map(|pair| (pair.from, pair.to)).collect())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn columns_are_matched_by_their_names_and_never_by_a_guess() {
        let table = ["id", "Name", "first_name", "a", "A"];
        assert_eq!(
            found(&["ID", " name", "a"], &[], &table),
            Ok(vec![(0, 0), (1, 1), (2, 3)])
        );
        // Two could be meant.
        assert!(found(&["Ä", "x"], &[], &["ä", "Ä ", "x"]).is_err());
        assert!(found(&["id", "ID"], &[], &["Id"]).is_err());
        let error = found(&["First Name", "it's"], &[], &table).unwrap_err();
        assert!(error.contains("--map 'First Name=first_name'"), "{error}");
        assert!(error.contains("--map 'it'\\''s=column'"), "{error}");
        assert_eq!(
            found(
                &["First Name", "x", "id"],
                &["First Name=first_name", "x="],
                &table
            ),
            Ok(vec![(0, 2), (2, 0)])
        );
        assert!(
            found(&["x"], &["y=id"], &table)
                .unwrap_err()
                .contains("doesn't have")
        );
        assert!(
            found(&["x"], &["x=y"], &table)
                .unwrap_err()
                .contains("doesn't have")
        );
        let error = found(&["id", "x"], &["x=id"], &table).unwrap_err();
        assert!(error.contains("both go into"), "{error}");
        assert_eq!(map("a=b=c").unwrap().name, "a=b");
        assert!(map("a").is_err());
    }
}
