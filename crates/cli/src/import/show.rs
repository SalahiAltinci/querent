//! What the user sees before the question. Everything fits into the width of the terminal.

use querent_sql::fit::{Numbers, Reading};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{
    Args,
    advice::{Advice, Change, command},
    look::Look,
    plan::Plan,
    rows::Rows,
};
use crate::{
    export::{Format, number, rows as count_rows, size},
    terminal::{self, note, note_wrapped, printable, quoted},
};

/// Columns with problems are shown up to this number.
const MOST_COLUMNS: usize = 20;
/// A sample needs this much to say anything.
const SAMPLE: usize = 12;
/// Names are cut in their middle down to this width.
const NAME: usize = 14;
/// A gap between two columns, ` │ `.
const GAP: usize = 3;

pub fn count_values(count: u64) -> String {
    match count {
        1 => "1 value".to_owned(),
        count => format!("{} values", number(count)),
    }
}

/// The first line of all, for a connection where a mistake is expensive.
pub fn production(connection: &str) {
    note!(
        "{}  {}\n",
        terminal::alarm("PRODUCTION"),
        printable(connection)
    );
}

/// Shows on stderr what would happen.
pub fn plan(
    args: &Args,
    format: Format,
    rows: &Rows,
    plan: &Plan,
    look: &Look,
    in_table: Option<&str>,
    open: &[String],
) {
    let kind = match format {
        Format::Csv => match rows.separator {
            '\t' => "CSV with tabs".to_owned(),
            separator => format!("CSV with `{separator}`"),
        },
        Format::Tsv => "TSV".to_owned(),
        Format::Json => "JSON".to_owned(),
        // `run` has refused the last one.
        Format::Jsonl | Format::Insert => "JSONL".to_owned(),
    };
    let there = match (&plan.create, in_table) {
        (Some(_), _) => ", a new table".to_owned(),
        (None, Some("0 rows")) => ", which is empty now".to_owned(),
        (None, Some(rows)) => format!(", which has {rows} now"),
        (None, None) => String::new(),
    };
    note_wrapped(&format!(
        "{} on `{}`{there}\nfrom {} ({kind}, {}, {})\n",
        printable(&plan.written()),
        args.connection,
        quoted(&args.file.display().to_string()),
        rows.encoding(),
        size(rows.size()),
    ));
    if let Some(create) = &plan.create {
        note_wrapped(&format!("{}\n", terminal::printable_lines(create)));
    }
    let shown: Vec<Shown> = plan
        .targets
        .iter()
        .zip(&look.first)
        .map(|(target, first)| Shown {
            name: printable(&target.given_name),
            column: printable(&target.column.name),
            type_name: short_type(&printable(&target.column.type_name)),
            sample: match first {
                None => "∅".to_owned(),
                Some((_, text)) if text.is_empty() => "''".to_owned(),
                Some((_, text)) => printable(text),
            },
        })
        .collect();
    note!("{}", table(&shown, terminal::columns()));
    let notes = notes(rows, plan, look, open);
    let has_notes = !notes.is_empty();
    for text in notes {
        let text = format!("- {text}");
        // The rows below the first one begin under its text.
        match terminal::width() {
            Some(width) => note!("{}", terminal::wrap_label(&text, width)),
            None => note!("{text}"),
        }
    }
    if has_notes {
        note!("");
    }
}

fn notes(rows: &Rows, plan: &Plan, look: &Look, open: &[String]) -> Vec<String> {
    let mut notes = Vec::new();
    let wished: Vec<String> = plan
        .left_out
        .iter()
        .filter(|(_, why)| why.is_none())
        .map(|(name, _)| quoted(name))
        .collect();
    if !wished.is_empty() {
        notes.push(format!("Left out of the file: {}.", wished.join(", ")));
    }
    for (name, why) in &plan.left_out {
        if let Some(why) = why {
            let at = rows.names.iter().position(|known| known == name);
            let name = match at.filter(|at| rows.nameless[*at]) {
                Some(at) => format!("Column {}", at + 1),
                None => quoted(name),
            };
            notes.push(format!("{name} of the file is left out: {why}."));
        }
    }
    notes.extend(plan.notes.iter().cloned());
    for (at, missing) in rows.missing.iter().enumerate() {
        if *missing > 0 && plan.targets.iter().any(|target| target.from == at) {
            notes.push(format!(
                "{} is missing in {}, and null there.",
                quoted(&rows.names[at]),
                count_rows(*missing)
            ));
        }
    }
    if look.blank > 0 {
        notes.push(format!("{} without any value.", count_rows(look.blank)));
    }
    if rows.quoted > 0 {
        notes.push(format!(
            "{} in quotes, which become a part of it. If the file is from a spreadsheet, use \
             --format csv --separator tab.",
            count_values(rows.quoted)
        ));
    }
    for target in &plan.targets {
        // What doesn't fit has its own line about it.
        if look.groups.keys().any(|(from, _)| *from == target.from) {
            continue;
        }
        for (word, count) in &rows.null_words[target.from] {
            let times = match count {
                1 => "once".to_owned(),
                count => format!("{} times", number(*count)),
            };
            notes.push(format!(
                "{} has the text `{word}` {times}. --null {} makes it null.",
                quoted(&target.given_name),
                super::advice::in_shell(word)
            ));
        }
    }
    for ((at, note), count) in &look.notes {
        notes.push(format!(
            "{}: {}.",
            quoted(&plan.targets[*at].given_name),
            note.words(&number(*count))
        ));
    }
    // Otherwise the file is read again first, perhaps in another way.
    if look.groups.is_empty() {
        notes.extend(thousands(plan, look));
    }
    notes.extend(open.iter().cloned());
    notes
}

/// For numbers such as `1.234`, which are 1234 in a file from Germany or Turkey. They fit as they
/// are, so nothing else would say it.
fn thousands(plan: &Plan, look: &Look) -> Vec<String> {
    let name = |at: usize| quoted(&plan.targets[at].given_name);
    let clear = look.points.iter().enumerate();
    let clear = clear.filter_map(|(at, points)| Some((at, points.clear.as_ref()?)));
    let clear: Vec<(usize, &String)> = clear.collect();
    let mut notes = Vec::new();
    for (at, points) in look.points.iter().enumerate() {
        let (Some(value), None) = (&points.double, &points.clear) else {
            continue;
        };
        let (Some(small), Some(large)) = (
            Numbers::Point.read(value),
            Numbers::DecimalComma.read(value),
        ) else {
            continue;
        };
        let way = match clear.first() {
            None => "add --decimal-comma".to_owned(),
            Some((other, clear)) => format!(
                "the file needs --decimal-comma, but then `{clear}` in {} is no number",
                name(*other)
            ),
        };
        notes.push(format!(
            "{}: `{value}` goes in as {small}, and all of its numbers with a point look like that. \
             If {large} is meant, {way}.",
            name(at)
        ));
    }
    notes
}

/// What doesn't fit, by column, and what helps.
pub fn problems(rows: &Rows, look: &Look, advice: &Advice) {
    let sure = match look.has_more_problems {
        true => "at least ",
        false => "",
    };
    // Whatever the database had to say comes without a number of rows.
    let of = match look.bad_rows {
        0 => String::new(),
        bad => format!(", in {sure}{} of {}", number(bad), count_rows(look.rows)),
    };
    note_wrapped(&format!("What doesn't fit{of}:"));
    let mut columns: Vec<usize> = look.groups.keys().map(|(from, _)| *from).collect();
    columns.dedup();
    let more = columns.len().saturating_sub(MOST_COLUMNS);
    for from in columns.into_iter().take(MOST_COLUMNS) {
        let mut groups: Vec<_> = look
            .groups
            .iter()
            .filter(|((found, _), _)| *found == from)
            .map(|(_, group)| group)
            .collect();
        groups.sort_by_key(|group| group.examples.first().map(|(line, _)| *line));
        let count: u64 = groups.iter().map(|group| group.count).sum();
        note_wrapped(&format!(
            "  {}, {sure}{}:",
            quoted(&rows.names[from]),
            count_values(count)
        ));
        let helps = advice.helps.get(&from);
        // With a way out, one of each kind is enough.
        let most = if helps.is_some() { 1 } else { usize::MAX };
        let mut shown = 0;
        for group in &groups {
            for (line, text) in group.examples.iter().take(most) {
                shown += 1;
                note_wrapped(&format!("    {} {line}: {}", rows.unit, printable(text)));
            }
        }
        if count > shown {
            note!("    and {} more", number(count - shown));
        }
        for help in helps.into_iter().flatten() {
            note_wrapped(&format!("    {}", printable(help)));
        }
    }
    if more > 0 {
        note!("  and {more} more columns");
    }
    note!("");
}

/// The commands that would read the file as it is meant. Nothing is broken here, so that they can
/// be copied.
pub fn commands(typed: &[String], said: &[Change], advice: &Advice) {
    let choices = advice.choices();
    if said.is_empty() && choices.iter().all(Vec::is_empty) {
        return;
    }
    let what = match choices.len() {
        1 => "ry again with:",
        _ => "ry again with the one that is meant:",
    };
    note_wrapped(&match advice.leaves_some {
        true => format!("Correct the other values in the file, and then t{what}"),
        false => format!("T{what}"),
    });
    let width = terminal::columns();
    for more in choices {
        let all = [said, &more].concat();
        note!("{}", printable_command(&command(typed, &all, width)));
    }
    note!("");
}

fn printable_command(command: &str) -> String {
    terminal::printable_lines(command)
}

/// Whether the two options that say how numbers are written are as the file needs them.
pub fn question(changes: &[Change], reading: &Reading) -> String {
    format!(
        "Read the file again {}?",
        super::advice::in_words(changes, reading.numbers)
    )
}

/// Names of PostgreSQL that everybody writes shorter.
fn short_type(name: &str) -> String {
    let mut short = name.to_owned();
    for (long, other) in [
        ("character varying", "varchar"),
        ("bit varying", "varbit"),
        ("character(", "char("),
        ("double precision", "double"),
        (" without time zone", ""),
        ("integer", "int"),
    ] {
        short = short.replace(long, other);
    }
    // `timestamp(3) with time zone`
    if let Some(rest) = short.strip_suffix(" with time zone") {
        let (name, places) = rest.split_once('(').unwrap_or((rest, ""));
        let open = if places.is_empty() { "" } else { "(" };
        short = format!("{name}tz{open}{places}");
    }
    let lower = short.to_ascii_lowercase();
    if (lower.starts_with("enum(") || lower.starts_with("set(")) && short.width() > 16 {
        let end = short.find('(').unwrap_or(0);
        short.truncate(end);
        short += "(…)";
    }
    short
}

/// A column of the plan. Nothing in it can move the cursor any more.
#[derive(Debug, Clone)]
struct Shown {
    name: String,
    column: String,
    type_name: String,
    sample: String,
}

/// The columns with a value of each, one below the other: a file can have more of them than a
/// terminal is wide.
fn table(shown: &[Shown], width: usize) -> String {
    let same = |shown: &Shown| shown.name.trim().to_lowercase() == shown.column.to_lowercase();
    let is_same = shown.iter().all(same);
    let longest = |text: &dyn Fn(&Shown) -> usize| shown.iter().map(text).max().unwrap_or(0);
    // Never less than what stands above them.
    let names = longest(&|shown| shown.name.width()).max("File".len());
    let columns = longest(&|shown| shown.column.width()).max("Column".len());
    let types = longest(&|shown| shown.type_name.width()).max("Type".len());
    let samples = longest(&|shown| shown.sample.width());
    let count = if is_same { 2 } else { 3 };
    // Long names get shorter until there is room for the samples.
    let mut limit = names.max(columns).max(types).max(NAME);
    let room = |limit: usize| {
        let first = if is_same { columns } else { names };
        let second = if is_same { 0 } else { columns };
        let used = first.min(limit) + second.min(limit) + types.min(limit) + count * GAP;
        width.checked_sub(used)
    };
    let needed = samples.clamp("First value".len(), SAMPLE);
    while limit > NAME && room(limit).is_none_or(|room| room < needed) {
        limit -= 1;
    }
    let Some(room) = room(limit).filter(|room| *room >= needed) else {
        return list(shown, width);
    };
    let mut lines: Vec<Vec<String>> = Vec::new();
    lines.push(if is_same {
        vec![
            "Column".to_owned(),
            "Type".to_owned(),
            "First value".to_owned(),
        ]
    } else {
        vec![
            "File".to_owned(),
            "Table".to_owned(),
            "Type".to_owned(),
            "First value".to_owned(),
        ]
    });
    for shown in shown {
        let mut line = vec![middle(&shown.column, limit)];
        if !is_same {
            line.insert(0, middle(&shown.name, limit));
        }
        line.push(start(&shown.type_name, limit));
        line.push(start(&shown.sample, room.min(60)));
        lines.push(line);
    }
    let widths: Vec<usize> = (0..=count)
        .map(|at| lines.iter().map(|line| line[at].width()).max().unwrap_or(0))
        .collect();
    lines.insert(1, widths.iter().map(|width| "─".repeat(*width)).collect());
    let lines = lines.iter().map(|line| {
        let cells = line.iter().zip(&widths).map(|(cell, width)| {
            let space = " ".repeat(width.saturating_sub(cell.width()));
            format!("{cell}{space}")
        });
        let cells: Vec<String> = cells.collect();
        cells.join(" │ ").trim_end().to_owned()
    });
    lines.map(|line| line + "\n").collect()
}

/// For a narrow terminal: each column has its lines.
fn list(shown: &[Shown], width: usize) -> String {
    let mut text = String::new();
    for shown in shown {
        let is_same = shown.name.trim().to_lowercase() == shown.column.to_lowercase();
        if is_same {
            text += &middle(&shown.column, width);
        } else {
            let half = width.saturating_sub(GAP) / 2;
            text += &format!(
                "{} → {}",
                middle(&shown.name, half),
                middle(&shown.column, half)
            );
        }
        let room = width.saturating_sub(2);
        text += &format!("\n  {}\n", start(&shown.type_name, room));
        text += &format!("  {}\n", start(&shown.sample, room));
    }
    text
}

/// The start of a text that is too wide.
fn start(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut short = String::new();
    for char in text.chars() {
        if short.width() + char.width().unwrap_or(0) + 1 > width {
            break;
        }
        short.push(char);
    }
    short + "…"
}

/// Both ends of a name that is too wide: `address_line_1` and `address_line_2` differ at the end.
fn middle(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut end = String::new();
    for char in text.chars().rev() {
        if end.width() + char.width().unwrap_or(0) + 1 > width.div_ceil(2) {
            break;
        }
        end.insert(0, char);
    }
    let room = width.saturating_sub(end.width());
    start(text, room) + &end
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn shown(name: &str, column: &str, type_name: &str, sample: &str) -> Shown {
        Shown {
            name: name.to_owned(),
            column: column.to_owned(),
            type_name: short_type(type_name),
            sample: sample.to_owned(),
        }
    }

    #[test]
    fn the_plan_fits_into_the_terminal() {
        let customers = [
            shown("id", "id", "integer", "1"),
            shown("full_name", "full_name", "text", "Björn Schröder"),
            shown(
                "mail",
                "mail",
                "character varying(80)",
                "bjoern@example.com",
            ),
            shown(
                "seen",
                "seen",
                "timestamp with time zone",
                "2026-08-01 10:30:00+00",
            ),
        ];
        let expected = "\
Column    │ Type        │ First value
───────── │ ─────────── │ ──────────────────────
id        │ int         │ 1
full_name │ text        │ Björn Schröder
mail      │ varchar(80) │ bjoern@example.com
seen      │ timestamptz │ 2026-08-01 10:30:00+00
";
        assert_eq!(table(&customers, 80), expected);
        assert_eq!(table(&customers, 120), expected);
        let expected = "\
id
  int
  1
full_name
  text
  Björn Schröder
";
        assert_eq!(table(&customers[..2], 20), expected);
        let renamed = [
            shown("Kunde", "name", "text", "Ada"),
            shown("the_first_line_of_the_address_1", "a", "text", "∅"),
        ];
        let expected = "\
File           │ Table │ Type │ First value
────────────── │ ───── │ ──── │ ───────────
Kunde          │ name  │ text │ Ada
the_fir…ress_1 │ a     │ text │ ∅
";
        assert_eq!(table(&renamed, 44), expected);
    }

    #[test]
    fn types_are_as_short_as_people_write_them() {
        for (long, short) in [
            ("timestamp(3) with time zone", "timestamptz(3)"),
            ("timestamp without time zone", "timestamp"),
            ("character varying(40)", "varchar(40)"),
            ("enum('small','medium','large')", "enum(…)"),
            ("TIMESTAMP(6)", "TIMESTAMP(6)"),
            ("numeric(10,2)", "numeric(10,2)"),
        ] {
            assert_eq!(short_type(long), short);
        }
    }

    proptest! {
        #[test]
        fn no_line_of_a_plan_is_wider_than_the_terminal(
            columns in prop::collection::vec(("[a-z_漢é]{1,40}", "[a-z_漢]{1,40}",
                "[a-z()]{1,40}", "[a-z 漢]{0,90}"), 1..6),
            width in 20usize..200,
        ) {
            let columns: Vec<Shown> = columns
                .iter()
                .map(|(name, column, type_name, sample)| shown(name, column, type_name, sample))
                .collect();
            for line in table(&columns, width).lines() {
                prop_assert!(line.width() <= width, "{width}: {line}");
            }
        }
    }
}
