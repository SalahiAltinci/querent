//! Which column of the file goes into which column of the table.

use querent_core::catalog::{Relation, RelationColumn};
use querent_sql::likely_name;

use super::rows::Rows;
use crate::{
    Failure,
    connection::console::Reply,
    question::{self, Answer},
    terminal::{self, note, note_wrapped, quoted},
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

/// What `pairs` needs to know about the file.
pub struct Names<'a> {
    pub names: &'a [String],
    pub nameless: &'a [bool],
    /// A few values of each column.
    pub samples: &'a [Vec<String>],
    /// The names come from the first line.
    pub has_header: bool,
}

impl<'a> Names<'a> {
    pub fn of(rows: &'a Rows, samples: &'a [Vec<String>], has_header: bool) -> Self {
        Self {
            names: &rows.names,
            nameless: &rows.nameless,
            samples,
            has_header,
        }
    }

    fn name(&self, at: usize) -> String {
        if self.nameless[at] {
            format!("Column {} without a name", at + 1)
        } else {
            quoted(&self.names[at])
        }
    }

    /// `"3" (12.50, 99.90)`
    fn shown(&self, at: usize) -> String {
        let name = self.name(at);
        let values: Vec<String> = self.samples[at].iter().map(|text| short(text)).collect();
        if values.is_empty() {
            name
        } else {
            format!("{name} ({})", values.join(", "))
        }
    }
}

fn short(text: &str) -> String {
    let mut short: String = text.chars().take(20).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    terminal::printable(&short)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pairs {
    pub found: Vec<Pair>,
    /// What somebody has answered, for the next time.
    pub answers: Vec<Map>,
    /// Columns that nobody was asked about, and why they are left out.
    pub left_out: Vec<(usize, &'static str)>,
}

pub enum Outcome {
    Pairs(Pairs),
    /// The first line is a row, says the user.
    NoHeader,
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
    file: &Names,
    maps: &[Map],
    relation: &Relation,
    can_ask: bool,
) -> Result<Outcome, Failure> {
    let (names, columns) = (file.names, &relation.columns);
    let mut unknown = Vec::new();
    let mut pairs = Pairs::default();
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
            // Such as behind a separator at the end of each line. Whether it is empty to the end is
            // seen when all rows are read.
            None if file.nameless[from] && file.samples[from].is_empty() => {
                pairs
                    .left_out
                    .push((from, "it has neither a name nor values"));
                continue;
            }
            None if file.nameless[from] || !file.has_header => None,
            None => same_name(name, columns, names),
        };
        match to {
            Some(to) => pairs.found.push(Pair { from, to }),
            None => unknown.push(from),
        }
    }
    pairs.check_twins(names, columns)?;
    if unknown.is_empty() {
        return Ok(Outcome::Pairs(pairs));
    }
    let nothing_fits = pairs.found.is_empty()
        && maps.is_empty()
        && !unknown
            .iter()
            .any(|at| file.has_header && alike(&names[*at], columns).is_some());
    let free: Vec<usize> = (0..columns.len())
        .filter(|to| pairs.is_free(*to) && columns[*to].generated.is_none())
        .collect();
    // Then the columns can be in the order of the table.
    let in_order = nothing_fits && free.len() == unknown.len();
    if !can_ask {
        return Err(unknown_names(file, columns, &pairs, &unknown, nothing_fits, in_order).into());
    }
    if nothing_fits && file.has_header {
        let line: Vec<String> = names.iter().take(5).map(|name| quoted(name)).collect();
        let dots = if names.len() > 5 { ", …" } else { "" };
        let question = format!(
            "None of the names in the first line is a column of the table: {}{dots}. Is that line a \
             row already?",
            line.join(", ")
        );
        match question::confirm(&question, false)? {
            Answer::Yes => return Ok(Outcome::NoHeader),
            Answer::No => {}
            Answer::Left => return Err(left()),
        }
    }
    if in_order {
        note!("The file has as many columns as the table:");
        for (from, to) in unknown.iter().zip(&free) {
            note_wrapped(&format!(
                "  {} → {}",
                file.shown(*from),
                quoted(&columns[*to].name)
            ));
        }
        match question::confirm("Do they go into the table in this order?", false)? {
            Answer::Yes => {
                for (from, to) in unknown.into_iter().zip(free) {
                    pairs.add(from, Some(to), names, columns);
                }
                pairs.found.sort_by_key(|pair| pair.from);
                return Ok(Outcome::Pairs(pairs));
            }
            Answer::No => {}
            Answer::Left => return Err(left()),
        }
    }
    pairs.ask(file, columns, &unknown)?;
    pairs.found.sort_by_key(|pair| pair.from);
    Ok(Outcome::Pairs(pairs))
}

fn left() -> Failure {
    "cancelled. Nothing was imported".into()
}

/// The error for a script, with what it has to say.
fn unknown_names(
    file: &Names,
    columns: &[RelationColumn],
    pairs: &Pairs,
    unknown: &[usize],
    nothing_fits: bool,
    in_order: bool,
) -> String {
    let names = file.names;
    let mut text = if nothing_fits && file.has_header {
        "none of the names in the first line is a column of the table. If that line is a row \
         already, say --no-header. Otherwise, say where each column goes:"
            .to_owned()
    } else if !file.has_header {
        "without a header, somebody has to say where each column goes:".to_owned()
    } else {
        let shown: Vec<String> = unknown.iter().map(|at| file.name(*at)).collect();
        format!(
            "the table has no column of the same name for: {}",
            shown.join(", ")
        )
    };
    let free: Vec<&str> = (0..columns.len())
        .filter(|to| pairs.is_free(*to) && columns[*to].generated.is_none())
        .map(|to| &*columns[to].name)
        .collect();
    for (place, at) in unknown.iter().enumerate() {
        let likely = alike(&names[*at], columns).filter(|to| file.has_header && pairs.is_free(*to));
        let column = match likely {
            Some(to) => &*columns[to].name,
            None if free.is_empty() => "",
            None if in_order => free[place],
            None => "column",
        };
        let map = format!("{}={column}", names[*at]);
        text += &format!("\n  --map {}", super::advice::in_shell(&map));
    }
    if in_order {
        text += "\nThis is the order of the table.";
    }
    text + "\nWith nothing behind the =, the column of the file is left out."
}

impl Pairs {
    fn is_free(&self, to: usize) -> bool {
        !self.found.iter().any(|pair| pair.to == to)
    }

    fn check_twins(&self, names: &[String], columns: &[RelationColumn]) -> Result<(), Failure> {
        for (at, pair) in self.found.iter().enumerate() {
            if let Some(other) = self.found[..at].iter().find(|other| other.to == pair.to) {
                return Err(format!(
                    "{} and {} of the file would both go into {}",
                    quoted(&names[other.from]),
                    quoted(&names[pair.from]),
                    quoted(&columns[pair.to].name)
                )
                .into());
            }
        }
        Ok(())
    }

    fn add(
        &mut self,
        from: usize,
        to: Option<usize>,
        names: &[String],
        columns: &[RelationColumn],
    ) {
        if let Some(to) = to {
            self.found.push(Pair { from, to });
        }
        self.answers.push(Map {
            name: names[from].clone(),
            column: to.map(|to| columns[to].name.clone()),
        });
    }

    /// One question for each column. Up goes back to the one before.
    fn ask(
        &mut self,
        file: &Names,
        columns: &[RelationColumn],
        unknown: &[usize],
    ) -> Result<(), Failure> {
        let names = file.names;
        let free = |pairs: &Self| -> Vec<usize> {
            (0..columns.len())
                .filter(|to| pairs.is_free(*to) && columns[*to].generated.is_none())
                .collect()
        };
        let is_open = !free(self).is_empty();
        if is_open {
            let list = |all: Vec<usize>| {
                let names: Vec<String> = all.iter().map(|to| quoted(&columns[*to].name)).collect();
                names.join(", ")
            };
            note_wrapped(&format!(
                "Columns of the table without one in the file: {}.\nEnter leaves a column of the \
                 file out, Up goes back, Esc ends this.",
                list(free(self))
            ));
        }
        let mut console = question::console()?;
        let mut at = 0;
        while let Some(&from) = unknown.get(at) {
            // Nothing is left that it could go into.
            if free(self).is_empty() {
                self.left_out
                    .push((from, "every column of the table has one already"));
                self.answers.push(Map {
                    name: names[from].clone(),
                    column: None,
                });
                at += 1;
                continue;
            }
            let shown = file.shown(from);
            let likely =
                alike(&names[from], columns).filter(|to| file.has_header && self.is_free(*to));
            if let Some(to) = likely {
                let question = format!("Does {shown} go into {}?", quoted(&columns[to].name));
                match console.confirm(&question, true)? {
                    Some(Some(true)) => {
                        self.add(from, Some(to), names, columns);
                        at += 1;
                        continue;
                    }
                    Some(Some(false)) => {}
                    Some(None) => return Err(left()),
                    None => {
                        self.back(&mut at, names);
                        continue;
                    }
                }
            }
            let judge = |answer: &str| self.judge(answer.trim(), columns, names);
            match console.ask(&format!("{shown} goes into"), |_| None, judge)? {
                Reply::Answer(to) => {
                    self.add(from, to, names, columns);
                    at += 1;
                }
                Reply::Back => self.back(&mut at, names),
                Reply::Leave => return Err(left()),
            }
        }
        Ok(())
    }

    /// Takes the last answer back.
    fn back(&mut self, at: &mut usize, names: &[String]) {
        let Some(last) = self.answers.pop() else {
            return;
        };
        *at -= 1;
        self.found.retain(|pair| names[pair.from] != last.name);
        self.left_out.retain(|(from, _)| names[*from] != last.name);
    }

    fn judge(
        &self,
        answer: &str,
        columns: &[RelationColumn],
        names: &[String],
    ) -> Result<Option<usize>, String> {
        if answer.is_empty() {
            return Ok(None);
        }
        let known = |column: &RelationColumn| column.name.to_lowercase() == answer.to_lowercase();
        let exact = columns.iter().position(|column| column.name == answer);
        let mut folded = (0..columns.len()).filter(|at| known(&columns[*at]));
        let to = exact.or_else(|| folded.next().filter(|_| folded.next().is_none()));
        let Some(to) = to else {
            let names = columns.iter().map(|column| &*column.name);
            let hint = likely_name(answer, names).map_or(String::new(), |name| {
                format!(". Did you mean {}?", quoted(name))
            });
            return Err(format!("the table has no column {}{hint}", quoted(answer)));
        };
        let name = quoted(&columns[to].name);
        if columns[to].generated.is_some() {
            return Err(format!("the database computes {name} itself"));
        }
        match self.found.iter().find(|pair| pair.to == to) {
            Some(pair) => Err(format!(
                "{} goes into {name} already",
                quoted(&names[pair.from])
            )),
            None => Ok(Some(to)),
        }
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
        let file = Names {
            names: &names,
            nameless: &vec![false; names.len()],
            samples: &vec![vec!["x".to_owned()]; names.len()],
            has_header: true,
        };
        match pairs(&file, &maps, &relation(table), false) {
            Ok(Outcome::Pairs(pairs)) => {
                let found = pairs.found.iter();
                Ok(found.map(|pair| (pair.from, pair.to)).collect())
            }
            Ok(Outcome::NoHeader) => unreachable!("nobody was asked"),
            Err(error) => Err(error.to_string()),
        }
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

    #[test]
    fn a_file_without_names_is_told_so_and_gets_the_order_of_the_table() {
        let error = found(&["Ada", "12.50"], &[], &["name", "amount"]).unwrap_err();
        for part in [
            "none of the names in the first line",
            "say --no-header",
            "--map Ada=name\n",
            "--map 12.50=amount\n",
            "the order of the table",
        ] {
            assert!(error.contains(part), "{part}: {error}");
        }
        let error = found(&["Ada", "12.50"], &[], &["name", "amount", "x"]).unwrap_err();
        assert!(error.contains("--map Ada=column\n"), "{error}");
        // Nothing is left for it.
        let error = found(&["name", "x"], &[], &["name"]).unwrap_err();
        assert!(error.contains("--map x=\n"), "{error}");
    }

    #[test]
    fn an_answer_that_cannot_be_is_refused_at_once() {
        let table = relation(&["name", "city", "CITY", "Note"]).columns;
        let names = ["Kunde", "Ort"].map(str::to_owned);
        let mut pairs = Pairs::default();
        pairs.add(0, Some(0), &names, &table);
        let judge = |pairs: &Pairs, answer| pairs.judge(answer, &table, &names);
        assert_eq!(judge(&pairs, ""), Ok(None));
        assert_eq!(judge(&pairs, "city"), Ok(Some(1)));
        assert_eq!(judge(&pairs, "note"), Ok(Some(3)));
        let error = judge(&pairs, "name").unwrap_err();
        assert_eq!(error, "\"Kunde\" goes into \"name\" already");
        let error = judge(&pairs, "naem").unwrap_err();
        assert!(error.ends_with("Did you mean \"name\"?"), "{error}");
        assert!(judge(&pairs, "City").is_err());
        let mut at = 1;
        pairs.back(&mut at, &names);
        assert_eq!((at, &pairs), (0, &Pairs::default()));
        assert_eq!(judge(&pairs, "name"), Ok(Some(0)));
    }
}
