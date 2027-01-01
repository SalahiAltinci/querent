//! Rows as the text of a file.

use querent_core::{Cell, Column, DatabaseKind, Row, ValueKind};
use querent_engine::export::{csv_value, json_names, json_value, quoted};
use querent_sql::fit::Field;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    /// Comma separated values
    Csv,
    /// Values with tabs between them, and `\t`, `\n` and `\\` for what a value has of these
    Tsv,
    /// One array with an object for each row
    Json,
    /// An object on each line
    Jsonl,
    /// Statements that insert the rows, for `psql`, `mysql`, `sqlplus` or `sqlite3`
    Insert,
}

/// Rows of one statement. More would only be slower to read for people.
const INSERTED_AT_ONCE: u64 = 500;

/// What a backslash means in MySQL, whether a 0 becomes the next number, and which moment a time is,
/// are settings of the session. As in the files of `mysqldump`, they are as before at the end.
const MYSQL_BEGIN: &str = "\
set @querent_sql_mode = @@sql_mode, @querent_time_zone = @@time_zone;
set sql_mode = 'STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO', time_zone = '+00:00';
";
const MYSQL_END: &str = "\
set sql_mode = @querent_sql_mode, time_zone = @querent_time_zone;
";

/// What the statements need for `Format::Insert`.
pub struct Inserts {
    /// Up to `values`.
    pub start: String,
    pub fields: Vec<Field>,
    /// Oracle takes several rows only since version 23.
    pub one_by_one: bool,
    pub is_mysql: bool,
}

impl Format {
    /// By the end of the name of a file.
    pub fn of_file(name: &str) -> Option<Self> {
        let (_, end) = name.rsplit_once('.')?;
        Some(match end.to_ascii_lowercase().as_str() {
            "csv" => Self::Csv,
            "tsv" => Self::Tsv,
            "json" => Self::Json,
            "jsonl" | "ndjson" => Self::Jsonl,
            "sql" => Self::Insert,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub format: Format,
    pub separator: char,
    pub header: bool,
    pub byte_order_mark: bool,
    /// `1234,50`
    pub decimal_comma: bool,
    /// Texts that a spreadsheet would compute get a `'` in front.
    pub no_formulas: bool,
}

/// How the text of a value changes on its way into the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    None,
    /// `true` instead of `t`.
    Boolean,
    /// Oracle writes only the digits of bytes, and nobody could tell them from a number.
    Hex,
    /// MySQL shows a moment without its time zone, and `querent/read` lets it show all in UTC.
    Utc,
    /// The number was read as a longer one, to get all of its digits.
    Single,
}

struct Shown {
    json_name: String,
    kind: ValueKind,
    change: Change,
}

pub struct Writer {
    options: Options,
    columns: Vec<Shown>,
    names: Vec<String>,
    inserts: Option<Inserts>,
    /// Goes to the file, and is empty again after that.
    pub text: String,
    pub rows: u64,
    /// Texts that a spreadsheet would compute.
    pub formulas: u64,
    /// JSON values `null`, which nobody can tell from NULL in a JSON file.
    pub json_nulls: u64,
}

impl Writer {
    /// `singles` are the columns whose numbers were read as longer ones.
    pub fn new(
        options: Options,
        database: DatabaseKind,
        columns: &[Column],
        singles: &[usize],
        inserts: Option<Inserts>,
    ) -> Self {
        let json_names = json_names(columns);
        let shown = columns.iter().zip(json_names).enumerate();
        let mut writer = Self {
            options,
            inserts,
            names: columns.iter().map(|column| column.name.clone()).collect(),
            columns: shown
                .map(|(at, (column, json_name))| Shown {
                    json_name,
                    kind: match column.kind {
                        // There, JSON is a text like any other, and the file keeps it as it is.
                        ValueKind::Json if database == DatabaseKind::Sqlite => ValueKind::Text,
                        kind => kind,
                    },
                    change: match (column.kind, database) {
                        _ if singles.contains(&at) => Change::Single,
                        (ValueKind::Boolean, _) => Change::Boolean,
                        (_, DatabaseKind::Mysql) if column.type_name.starts_with("timestamp") => {
                            Change::Utc
                        }
                        (ValueKind::Binary, DatabaseKind::Oracle) => Change::Hex,
                        _ => Change::None,
                    },
                })
                .collect(),
            text: String::new(),
            rows: 0,
            formulas: 0,
            json_nulls: 0,
        };
        writer.begin();
        writer
    }

    fn begin(&mut self) {
        if self.options.byte_order_mark {
            self.text.push('\u{feff}');
        }
        match self.options.format {
            Format::Json => self.text.push('['),
            Format::Csv if self.options.header => {
                for (index, name) in self.names.iter().enumerate() {
                    if index > 0 {
                        self.text.push(self.options.separator);
                    }
                    // Excel takes a file that begins with these letters for another format.
                    if index == 0 && name.starts_with("ID") {
                        quoted(&mut self.text, name);
                    } else {
                        csv_value(&mut self.text, name, self.options.separator);
                    }
                }
                self.text.push('\n');
            }
            Format::Tsv if self.options.header => {
                for (index, name) in self.names.iter().enumerate() {
                    if index > 0 {
                        self.text.push('\t');
                    }
                    tab_value(&mut self.text, name);
                }
                self.text.push('\n');
            }
            Format::Insert => {
                if self
                    .inserts
                    .as_ref()
                    .is_some_and(|inserts| inserts.is_mysql)
                {
                    self.text.push_str(MYSQL_BEGIN);
                }
            }
            Format::Csv | Format::Tsv | Format::Jsonl => {}
        }
    }

    /// The error is for people: a value that this format has no place for.
    pub fn write(&mut self, rows: &[Row]) -> Result<(), String> {
        for row in rows {
            match self.options.format {
                Format::Csv | Format::Tsv => self.line(row),
                Format::Json => {
                    self.text
                        .push_str(if self.rows == 0 { "\n  {" } else { ",\n  {" });
                    self.object(row);
                }
                Format::Jsonl => {
                    self.text.push('{');
                    let start = self.text.len();
                    self.object(row);
                    // Only the blanks between the parts of a JSON value can hold these.
                    if self.text[start..self.text.len() - 1].contains(['\n', '\r']) {
                        let line = self.text.split_off(start).replace(['\n', '\r'], " ");
                        self.text += &line;
                    }
                    self.text.push('\n');
                }
                Format::Insert => self.insert(row)?,
            }
            self.rows += 1;
        }
        Ok(())
    }

    fn insert(&mut self, row: &Row) -> Result<(), String> {
        let Some(inserts) = &self.inserts else {
            return Ok(());
        };
        let (at_once, values) = if inserts.one_by_one {
            (1, " values ")
        } else {
            (INSERTED_AT_ONCE, " values\n")
        };
        let is_first = self.rows.is_multiple_of(at_once);
        if self.rows > 0 {
            self.text.push_str(if is_first { ";\n" } else { ",\n" });
        }
        if is_first {
            self.text.push_str(&inserts.start);
            self.text.push_str(values);
        }
        self.text.push('(');
        for (index, (cell, column)) in row.iter().zip(&self.columns).enumerate() {
            if index > 0 {
                self.text.push_str(", ");
                // SQL*Plus takes no longer lines than 2,499 characters.
                let line = self.text.rfind('\n').map_or(0, |at| at + 1);
                if inserts.one_by_one && self.text.len() - line > 1000 {
                    self.text.push('\n');
                }
            }
            let value = cell.as_str();
            let changed = value.and_then(|value| change(value, column.change));
            let literal = inserts.fields[index].literal(changed.as_deref().or(value));
            self.text.push_str(&literal.map_err(|problem| {
                format!("row {}, `{}`: {problem}", self.rows + 1, self.names[index])
            })?);
        }
        self.text.push(')');
        Ok(())
    }

    pub fn end(&mut self) {
        if self.options.format == Format::Insert && self.rows > 0 {
            self.text.push_str(";\n");
        }
        if self
            .inserts
            .as_ref()
            .is_some_and(|inserts| inserts.is_mysql)
        {
            self.text.push_str(MYSQL_END);
        }
        if self.options.format == Format::Json {
            self.text
                .push_str(if self.rows == 0 { "]\n" } else { "\n]\n" });
        }
    }

    fn line(&mut self, row: &Row) {
        let is_tsv = self.options.format == Format::Tsv;
        for (index, (cell, column)) in row.iter().zip(&self.columns).enumerate() {
            if index > 0 {
                self.text
                    .push(if is_tsv { '\t' } else { self.options.separator });
            }
            let Some(value) = cell.as_str() else {
                if is_tsv {
                    self.text.push_str("\\N");
                }
                continue;
            };
            let changed = change(value, column.change);
            let mut value = changed.as_deref().unwrap_or(value);
            let safe;
            if matches!(column.kind, ValueKind::Text | ValueKind::Json) && is_formula(value) {
                self.formulas += 1;
                if self.options.no_formulas {
                    safe = format!("'{value}");
                    value = &safe;
                }
            } else if self.options.decimal_comma && column.kind == ValueKind::Number {
                safe = value.replace('.', ",");
                value = &safe;
            }
            if is_tsv {
                tab_value(&mut self.text, value);
            } else {
                csv_value(&mut self.text, value, self.options.separator);
            }
        }
        self.text.push('\n');
    }

    /// The inside of an object, and its end.
    fn object(&mut self, row: &Row) {
        for (index, (cell, column)) in row.iter().zip(&self.columns).enumerate() {
            if index > 0 {
                self.text.push_str(", ");
            }
            self.text.push_str(&column.json_name);
            self.text.push_str(": ");
            let value = cell.as_str();
            if column.kind == ValueKind::Json && value.is_some_and(|value| value.trim() == "null") {
                self.json_nulls += 1;
            }
            match value.and_then(|value| change(value, column.change)) {
                Some(changed) => json_value(&mut self.text, &Cell::Text(changed), column.kind),
                None => json_value(&mut self.text, cell, column.kind),
            }
        }
        self.text.push('}');
    }
}

fn change(value: &str, change: Change) -> Option<String> {
    match (change, value) {
        (Change::Boolean, "t") => Some("true".to_owned()),
        (Change::Boolean, "f") => Some("false".to_owned()),
        (Change::Boolean, "TRUE" | "FALSE") => Some(value.to_ascii_lowercase()),
        (Change::Hex, _) => Some(format!("0x{value}")),
        (Change::Utc, _) => Some(format!("{value}+00:00")),
        // The shortest text that gives the same number again.
        (Change::Single, _) => {
            let number = value.parse::<f64>().ok()? as f32;
            let plain = format!("{number}");
            Some(if plain.len() > 20 {
                format!("{number:e}")
            } else {
                plain
            })
        }
        (Change::None | Change::Boolean, _) => None,
    }
}

/// Whether a spreadsheet would compute this text when it opens a CSV file. A number with a sign is
/// harmless, and so is a telephone number such as `+49 (0)30 1234-5`.
fn is_formula(value: &str) -> bool {
    let is_number = value.strip_prefix(['+', '-']).is_some_and(|rest| {
        rest.chars()
            .all(|c| c.is_ascii_digit() || " ()-/.".contains(c))
    });
    !is_number
        && value.starts_with(['=', '+', '-', '@', '\t', '\r'])
        && value.len() > 1
        && value.parse::<f64>().is_err()
}

/// The same escapes as `copy ... to stdout` of PostgreSQL.
fn tab_value(text: &mut String, value: &str) {
    if !value.contains(['\\', '\t', '\n', '\r']) {
        text.push_str(value);
        return;
    }
    for char in value.chars() {
        match char {
            '\\' => text.push_str("\\\\"),
            '\t' => text.push_str("\\t"),
            '\n' => text.push_str("\\n"),
            '\r' => text.push_str("\\r"),
            char => text.push(char),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

    use super::*;

    fn column(name: &str, kind: ValueKind) -> Column {
        Column {
            name: name.to_owned(),
            type_name: String::new(),
            kind,
            source: None,
        }
    }

    fn text(value: &str) -> Cell {
        Cell::Text(value.to_owned())
    }

    fn written(
        options: Options,
        database: DatabaseKind,
        columns: &[Column],
        rows: &[Row],
    ) -> String {
        let mut writer = Writer::new(options, database, columns, &[], None);
        writer.write(rows).unwrap();
        writer.end();
        writer.text
    }

    fn options(format: Format) -> Options {
        Options {
            format,
            separator: ',',
            header: true,
            byte_order_mark: false,
            decimal_comma: false,
            no_formulas: false,
        }
    }

    #[test]
    fn each_format_keeps_null_and_an_empty_text_apart() {
        let columns = [
            column("ID", ValueKind::Number),
            column("a;b", ValueKind::Text),
            column("ok", ValueKind::Boolean),
        ];
        let rows = [
            vec![text("1.50"), text(""), text("t")],
            vec![Cell::Null, Cell::Null, text("f")],
            vec![text("NaN"), text("x\ty\"\n\\N"), Cell::Null],
        ];
        let write = |options| written(options, DatabaseKind::Postgres, &columns, &rows);
        assert_eq!(
            write(options(Format::Csv)),
            "\"ID\",a;b,ok\n1.50,\"\",true\n,,false\nNaN,\"x\ty\"\"\n\\N\",\n"
        );
        assert_eq!(
            write(Options {
                separator: ';',
                byte_order_mark: true,
                header: false,
                ..options(Format::Csv)
            }),
            "\u{feff}1.50;\"\";true\n;;false\nNaN;\"x\ty\"\"\n\\N\";\n"
        );
        assert_eq!(
            write(options(Format::Tsv)),
            "ID\ta;b\tok\n1.50\t\ttrue\n\\N\t\\N\tfalse\nNaN\tx\\ty\"\\n\\\\N\t\\N\n"
        );
        assert_eq!(
            write(options(Format::Json)),
            "[\n  {\"ID\": 1.50, \"a;b\": \"\", \"ok\": true},\
             \n  {\"ID\": null, \"a;b\": null, \"ok\": false},\
             \n  {\"ID\": \"NaN\", \"a;b\": \"x\\ty\\\"\\n\\\\N\", \"ok\": null}\n]\n"
        );
        let lines = write(options(Format::Jsonl));
        assert_eq!(lines.lines().count(), 3);
        assert!(lines.starts_with("{\"ID\": 1.50, "));
        for format in [Format::Json, Format::Jsonl] {
            let nothing = written(options(format), DatabaseKind::Postgres, &columns, &[]);
            assert_eq!(nothing, if format == Format::Json { "[]\n" } else { "" });
        }
    }

    #[test]
    fn json_inside_of_a_line_stays_on_it() {
        let columns = [column("x", ValueKind::Json)];
        let rows = [vec![text("{\"a\":\n [1]}")], vec![text("null")]];
        let lines = written(
            options(Format::Jsonl),
            DatabaseKind::Postgres,
            &columns,
            &rows,
        );
        assert_eq!(lines, "{\"x\": {\"a\":  [1]}}\n{\"x\": null}\n");
        let lines = written(
            options(Format::Jsonl),
            DatabaseKind::Sqlite,
            &columns,
            &rows,
        );
        assert_eq!(
            lines,
            "{\"x\": \"{\\\"a\\\":\\n [1]}\"}\n{\"x\": \"null\"}\n"
        );
    }

    #[test]
    fn formulas_are_only_changed_on_request() {
        let columns = [column("x", ValueKind::Text), column("n", ValueKind::Number)];
        let rows = [
            vec![text("=1+1"), text("-5")],
            vec![text("-5"), text("-6")],
            vec![text("@SUM(A1)"), text("7")],
            vec![text("-"), text("8")],
        ];
        for (no_formulas, expected) in [
            (false, "x,n\n=1+1,-5\n-5,-6\n@SUM(A1),7\n-,8\n"),
            (true, "x,n\n'=1+1,-5\n-5,-6\n'@SUM(A1),7\n-,8\n"),
        ] {
            let options = Options {
                no_formulas,
                ..options(Format::Csv)
            };
            let mut writer = Writer::new(options, DatabaseKind::Mysql, &columns, &[], None);
            writer.write(&rows).unwrap();
            assert_eq!(writer.text, expected);
            assert_eq!(writer.formulas, 2);
        }
    }

    #[test]
    fn a_telephone_number_is_no_formula() {
        for harmless in ["+49 (0)30 1234-5", "-", "+1/2.3", "-12", "-1e5", "a=1"] {
            assert!(!is_formula(harmless), "{harmless}");
        }
        for formula in [
            "=1",
            "@SUM(A1)",
            "+A1",
            "-1+cmd|' /C calc'!A0",
            "=1-2",
            "+1,5",
        ] {
            assert!(is_formula(formula), "{formula}");
        }
    }

    #[test]
    fn a_decimal_comma_is_only_for_numbers() {
        let columns = [
            column("n", ValueKind::Number),
            column("version", ValueKind::Text),
        ];
        let rows = [
            vec![text("-1234.50"), text("1.5")],
            vec![text("7"), Cell::Null],
        ];
        for (format, separator, expected) in [
            (Format::Csv, ';', "n;version\n-1234,50;1.5\n7;\n"),
            (Format::Csv, ',', "n,version\n\"-1234,50\",1.5\n7,\n"),
            (Format::Tsv, ',', "n\tversion\n-1234,50\t1.5\n7\t\\N\n"),
        ] {
            let options = Options {
                decimal_comma: true,
                separator,
                ..options(format)
            };
            let file = written(options, DatabaseKind::Postgres, &columns, &rows);
            assert_eq!(file, expected);
        }
    }

    #[test]
    fn numbers_that_were_read_longer_get_their_digits_back() {
        for (read, number) in [
            ("0.10000000149011612", "0.1"),
            ("16777216", "16777216"),
            ("3.4028234663852886e38", "3.4028235e38"),
            ("-1.401298464324817e-45", "-1e-45"),
        ] {
            assert_eq!(change(read, Change::Single).as_deref(), Some(number));
        }
        assert_eq!(change("0A", Change::Hex).as_deref(), Some("0x0A"));
    }
}
