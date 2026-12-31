//! The rows of a file in one of the formats. Nothing is made up here: a row with too few values, or
//! a quote where none can be, is an error with its line.

use std::{collections::HashMap, fmt, path::Path};

use encoding_rs::Encoding;
use querent_sql::fit::Given;
use serde::{
    Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::value::RawValue;

use super::text::Text;
use crate::{Failure, export::Format};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Text(String),
    /// Anything but a text or null in a JSON file, as it stands there.
    Json(String),
}

impl Value {
    pub fn given(&self) -> Option<Given<'_>> {
        match self {
            Self::Null => None,
            Self::Text(text) => Some(Given::Text(text)),
            Self::Json(text) => Some(Given::Json(text)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Where it begins.
    pub line: u64,
    /// One for each name.
    pub values: Vec<Value>,
    /// From a JSON file, where a text and a number are two things.
    pub is_json: bool,
}

/// How the file has to be read.
#[derive(Debug, Clone, Default)]
pub struct Form {
    /// Looked for in the first line when nobody has said it.
    pub separator: Option<char>,
    pub has_header: bool,
    /// Texts that stand for null.
    pub nulls: Vec<String>,
    /// Nothing between two separators is an empty text and not null.
    pub empty_is_text: bool,
}

pub struct Rows {
    text: Text,
    format: Format,
    form: Form,
    pub separator: char,
    /// Of the columns. Without a header they are numbers from 1.
    pub names: Vec<String>,
    places: HashMap<String, usize>,
    /// Where the rows begin.
    is_in_list: bool,
    /// How often a JSON object lacks one of the names.
    pub missing: Vec<u64>,
    /// Values of TSV in quotes, which only other programs write.
    pub quoted: u64,
}

/// A row as it was read, before anybody has counted its values.
type Cells = Vec<Value>;
/// The names and values of a JSON object.
type Object = Vec<(String, Value)>;

impl Rows {
    pub fn open(
        path: &Path,
        format: Format,
        encoding: Option<&'static Encoding>,
        form: Form,
    ) -> Result<Self, Failure> {
        let mut rows = Self {
            text: Text::open(path, encoding)?,
            format,
            separator: form.separator.unwrap_or(','),
            form,
            names: Vec::new(),
            places: HashMap::new(),
            is_in_list: false,
            missing: Vec::new(),
            quoted: 0,
        };
        match format {
            Format::Csv | Format::Tsv => rows.read_header()?,
            // Any object can have a name that the ones before don't have.
            Format::Json | Format::Jsonl | Format::Insert => {
                while let Some((_, pairs)) = rows.object()? {
                    for (name, _) in pairs {
                        if !rows.places.contains_key(&name) {
                            rows.places.insert(name.clone(), rows.names.len());
                            rows.names.push(name);
                        }
                    }
                }
            }
        }
        rows.again()?;
        Ok(rows)
    }

    pub fn encoding(&self) -> &'static str {
        self.text.encoding()
    }

    /// Read so far, and all, in bytes.
    pub fn progress(&self) -> (u64, u64) {
        (self.text.bytes, self.text.length)
    }

    pub fn size(&self) -> u64 {
        self.text.length
    }

    pub fn mark(&self) -> (u64, u64) {
        self.text.mark()
    }

    /// Back to the first row.
    pub fn again(&mut self) -> Result<(), Failure> {
        self.text.again()?;
        self.is_in_list = false;
        self.missing = vec![0; self.names.len()];
        self.quoted = 0;
        if matches!(self.format, Format::Csv | Format::Tsv) {
            self.skip_mark()?;
            if self.form.has_header {
                self.cells()?;
            }
        }
        Ok(())
    }

    /// Excel reads, and some programs write, the separator in a line of its own.
    fn skip_mark(&mut self) -> Result<Option<char>, Failure> {
        self.need(8)?;
        let rest = self.text.rest();
        if self.format != Format::Csv || !rest.starts_with("sep=") {
            return Ok(None);
        }
        let mut chars = rest["sep=".len()..].chars();
        let separator = chars.next();
        let behind = chars.as_str();
        let ending = ["\r\n", "\n", "\r"]
            .into_iter()
            .find(|end| behind.starts_with(end));
        let Some((separator, ending)) = separator.zip(ending) else {
            return Ok(None);
        };
        self.text
            .used("sep=".len() + separator.len_utf8() + ending.len());
        Ok(Some(separator))
    }

    fn read_header(&mut self) -> Result<(), Failure> {
        if let Some(said) = self.skip_mark()? {
            self.separator = said;
        } else if self.format == Format::Csv && self.form.separator.is_none() {
            self.separator = self.look_for_separator()?;
        }
        let first = self.cells()?;
        let Some((line, cells)) = first else {
            return Err("the file is empty".into());
        };
        if !self.form.has_header {
            self.names = (1..=cells.len()).map(|number| number.to_string()).collect();
            return Ok(());
        }
        for cell in cells {
            let name = match cell {
                Value::Text(text) | Value::Json(text) => text,
                Value::Null => String::new(),
            };
            if !name.is_empty() && self.names.contains(&name) {
                return Err(format!(
                    "line {line} has two columns with the name {}",
                    crate::terminal::quoted(&name)
                )
                .into());
            }
            self.names.push(name);
        }
        Ok(())
    }

    /// The only one of the usual separators that the first line has outside of quotes.
    fn look_for_separator(&mut self) -> Result<char, Failure> {
        let mut found: Vec<char> = Vec::new();
        loop {
            found.clear();
            let mut in_quotes = false;
            let mut is_whole = false;
            for char in self.text.rest().chars() {
                match char {
                    '"' => in_quotes = !in_quotes,
                    '\n' | '\r' if !in_quotes => {
                        is_whole = true;
                        break;
                    }
                    ',' | ';' | '\t' | '|' if !in_quotes && !found.contains(&char) => {
                        found.push(char);
                    }
                    _ => {}
                }
            }
            if is_whole || self.text.is_over() {
                break;
            }
            self.text.more()?;
        }
        match found[..] {
            [] => Ok(','),
            [one] => Ok(one),
            _ => Err(
                "the first line has more than one character that can stand between values. \
                 --separator says which one it is"
                    .into(),
            ),
        }
    }

    /// Makes sure that this many bytes are there, if the file has them.
    fn need(&mut self, length: usize) -> Result<(), Failure> {
        while self.text.rest().len() < length && !self.text.is_over() {
            self.text.more()?;
        }
        Ok(())
    }

    /// The next row, or nothing behind the last one.
    pub fn next(&mut self) -> Result<Option<Record>, Failure> {
        match self.format {
            Format::Csv | Format::Tsv => {
                let Some((line, values)) = self.cells()? else {
                    return Ok(None);
                };
                let is_blank = values == [Value::Null] || values == [Value::Text(String::new())];
                if values.len() == self.names.len() {
                    return Ok(Some(Record {
                        line,
                        values,
                        is_json: false,
                    }));
                }
                if is_blank && self.is_blank_to_the_end()? {
                    return Ok(None);
                }
                Err(if is_blank {
                    format!("line {line} is empty, and there are more rows behind it")
                } else {
                    let count = |count: usize| match count {
                        1 => "1 value".to_owned(),
                        count => format!("{count} values"),
                    };
                    format!(
                        "line {line} has {} instead of {}",
                        count(values.len()),
                        self.names.len()
                    )
                }
                .into())
            }
            Format::Json | Format::Jsonl | Format::Insert => {
                let Some((line, pairs)) = self.object()? else {
                    return Ok(None);
                };
                let mut values: Vec<Option<Value>> = vec![None; self.names.len()];
                for (name, value) in pairs {
                    let place = self.places.get(&name).copied();
                    let place = place.ok_or("the file has changed in the meantime")?;
                    if values[place].replace(value).is_some() {
                        return Err(format!(
                            "the object in line {line} has {} twice",
                            crate::terminal::quoted(&name)
                        )
                        .into());
                    }
                }
                let values = values.into_iter().enumerate().map(|(at, value)| {
                    value.unwrap_or_else(|| {
                        self.missing[at] += 1;
                        Value::Null
                    })
                });
                Ok(Some(Record {
                    line,
                    values: values.collect(),
                    is_json: true,
                }))
            }
        }
    }

    /// Whether nothing but blank lines follows.
    fn is_blank_to_the_end(&mut self) -> Result<bool, Failure> {
        loop {
            let rest = self.text.rest();
            if rest.contains(|c| !matches!(c, '\n' | '\r')) {
                return Ok(false);
            }
            if self.text.is_over() {
                let length = rest.len();
                self.text.used(length);
                return Ok(true);
            }
            self.text.more()?;
        }
    }

    fn cells(&mut self) -> Result<Option<(u64, Cells)>, Failure> {
        loop {
            let line = self.text.line;
            let (rest, is_over) = (self.text.rest(), self.text.is_over());
            if rest.is_empty() && is_over {
                return Ok(None);
            }
            let found = if self.format == Format::Tsv {
                tabs(rest, is_over)
            } else {
                separated(rest, self.separator, is_over)
            };
            match found {
                Ok(None) => self.text.more()?,
                Ok(Some((length, cells))) => {
                    self.text.used(length);
                    let is_tsv = self.format == Format::Tsv;
                    let cells = cells.into_iter().map(|cell| self.value(cell, is_tsv));
                    return Ok(Some((line, cells.collect())));
                }
                Err((at, problem)) => {
                    self.text.used(at);
                    return Err(format!("line {}: {problem}", self.text.line).into());
                }
            }
        }
    }

    fn value(&mut self, cell: Cell, is_tsv: bool) -> Value {
        if cell.is_null || (!cell.is_quoted && self.form.nulls.contains(&cell.text)) {
            return Value::Null;
        }
        if is_tsv {
            self.quoted += u64::from(
                cell.text.len() > 1 && cell.text.starts_with('"') && cell.text.ends_with('"'),
            );
        } else if cell.text.is_empty() && !cell.is_quoted && !self.form.empty_is_text {
            return Value::Null;
        }
        Value::Text(cell.text)
    }

    /// The next object of a list, or of a text that has one behind the other.
    fn object(&mut self) -> Result<Option<(u64, Object)>, Failure> {
        let is_blank = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
        let mut has_comma = false;
        loop {
            let rest = self.text.rest();
            let blanks = rest.len() - rest.trim_start_matches(is_blank).len();
            self.text.used(blanks);
            let line = self.text.line;
            let Some(first) = self.text.rest().chars().next() else {
                if !self.text.is_over() {
                    self.text.more()?;
                    continue;
                }
                if self.is_in_list {
                    return Err("the file ends in the middle of its list".into());
                }
                return Ok(None);
            };
            match first {
                '[' if !self.is_in_list && self.format == Format::Json => {
                    self.is_in_list = true;
                    self.text.used(1);
                    continue;
                }
                ',' if self.is_in_list && !has_comma => {
                    has_comma = true;
                    self.text.used(1);
                    continue;
                }
                ']' if self.is_in_list && !has_comma => {
                    self.is_in_list = false;
                    self.text.used(1);
                    loop {
                        if !self.text.rest().trim_start_matches(is_blank).is_empty() {
                            return Err(format!(
                                "there is something behind the list, near line {}",
                                self.text.line
                            )
                            .into());
                        }
                        if self.text.is_over() {
                            let length = self.text.rest().len();
                            self.text.used(length);
                            return Ok(None);
                        }
                        self.text.more()?;
                    }
                }
                '{' => {}
                _ => {
                    return Err(format!(
                        "line {line}: each row has to be an object, such as {{\"id\": 1}}"
                    )
                    .into());
                }
            }
            loop {
                if let Some(length) = end_of_object(self.text.rest()) {
                    let object = &self.text.rest()[..length];
                    let mut deserializer = serde_json::Deserializer::from_str(object);
                    let pairs = deserializer.deserialize_map(Pairs).map_err(|error| {
                        let line = line + error.line() as u64 - 1;
                        format!("line {line} is not valid JSON: {}", what(&error))
                    })?;
                    self.text.used(length);
                    return Ok(Some((line, pairs)));
                }
                if self.text.is_over() {
                    return Err(format!("the object in line {line} has no end").into());
                }
                self.text.more()?;
            }
        }
    }
}

/// Without the place, which counts from the beginning of the object.
fn what(error: &serde_json::Error) -> String {
    let text = error.to_string();
    match text.rsplit_once(" at line ") {
        Some((text, _)) => text.to_owned(),
        None => text,
    }
}

/// The names and values of an object, in their order and also when a name comes twice.
struct Pairs;

impl<'de> Visitor<'de> for Pairs {
    type Value = Vec<(String, Value)>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut pairs = Vec::new();
        while let Some((name, raw)) = map.next_entry::<String, &RawValue>()? {
            let raw = raw.get();
            let value = if raw == "null" {
                Value::Null
            } else if raw.starts_with('"') {
                Value::Text(serde_json::from_str(raw).map_err(serde::de::Error::custom)?)
            } else {
                Value::Json(raw.to_owned())
            };
            pairs.push((name, value));
        }
        Ok(pairs)
    }
}

/// Behind the bracket that closes the one at the beginning.
fn end_of_object(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut in_text = false;
    let mut bytes = text.bytes().enumerate();
    while let Some((at, byte)) = bytes.next() {
        match byte {
            b'\\' if in_text => {
                bytes.next();
            }
            b'"' => in_text = !in_text,
            _ if in_text => {}
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Default)]
struct Cell {
    text: String,
    is_quoted: bool,
    is_null: bool,
}

/// The length of a row with its line break and its values, nothing when more of the text is needed,
/// or a place and what is wrong there.
type Found = Result<Option<(usize, Vec<Cell>)>, (usize, String)>;

/// A line break at the beginning of a text. `None` when only more of the text can tell.
fn line_break(rest: &str, is_over: bool) -> Option<usize> {
    if rest.starts_with("\r\n") {
        Some(2)
    } else if rest.starts_with('\n') {
        Some(1)
    } else if rest.starts_with('\r') {
        (rest.len() > 1 || is_over).then_some(1)
    } else {
        Some(0)
    }
}

fn separated(text: &str, separator: char, is_over: bool) -> Found {
    let mut cells = Vec::new();
    let mut at = 0;
    loop {
        let mut cell = Cell::default();
        if text[at..].starts_with('"') {
            cell.is_quoted = true;
            let start = at;
            at += 1;
            loop {
                let Some(length) = text[at..].find('"') else {
                    return if is_over {
                        Err((start, "the quote that opens here has no end".to_owned()))
                    } else {
                        Ok(None)
                    };
                };
                cell.text.push_str(&text[at..at + length]);
                at += length + 1;
                if text[at..].starts_with('"') {
                    cell.text.push('"');
                    at += 1;
                } else {
                    break;
                }
            }
            // The next piece can begin with the second one of two quotes.
            if at == text.len() && !is_over {
                return Ok(None);
            }
        } else {
            let rest = &text[at..];
            let end = rest.find([separator, '\n', '\r', '"']);
            let Some(end) = end.or(is_over.then_some(rest.len())) else {
                return Ok(None);
            };
            if rest[end..].starts_with('"') {
                let problem = "a quote stands in the middle of a value. A value with quotes has to \
                               stand in quotes itself, with each of its own written twice";
                return Err((at + end, problem.to_owned()));
            }
            cell.text.push_str(&rest[..end]);
            at += end;
        }
        cells.push(cell);
        let rest = &text[at..];
        if rest.is_empty() {
            return Ok(Some((at, cells)));
        } else if rest.starts_with(separator) {
            at += separator.len_utf8();
            // The last value of the file can be nothing at all.
            continue;
        }
        match line_break(rest, is_over) {
            None => return Ok(None),
            Some(0) => {
                let problem = "there is something between the end of a quote and the next value";
                return Err((at, problem.to_owned()));
            }
            Some(length) => return Ok(Some((at + length, cells))),
        }
    }
}

fn tabs(text: &str, is_over: bool) -> Found {
    let Some(end) = text.find(['\n', '\r']).or(is_over.then_some(text.len())) else {
        return Ok(None);
    };
    let Some(length) = line_break(&text[end..], is_over) else {
        return Ok(None);
    };
    let mut cells = Vec::new();
    for part in text[..end].split('\t') {
        if part == "\\N" {
            cells.push(Cell {
                is_null: true,
                ..Cell::default()
            });
            continue;
        }
        let mut cell = Cell::default();
        let mut chars = part.chars();
        while let Some(char) = chars.next() {
            if char != '\\' {
                cell.text.push(char);
                continue;
            }
            cell.text.push(match chars.next() {
                Some('\\') => '\\',
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                _ => {
                    let problem = "a \\ stands only in front of t, n, r, N or another \\. If this \
                                   file is from a spreadsheet, use --format csv --separator tab";
                    return Err((0, problem.to_owned()));
                }
            });
        }
        cells.push(cell);
    }
    Ok(Some((end + length, cells)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

    use proptest::prelude::*;
    use querent_core::{Cell, Column, Row, ValueKind};

    use super::*;

    fn form() -> Form {
        Form {
            has_header: true,
            ..Form::default()
        }
    }

    fn read_with(
        bytes: &[u8],
        format: Format,
        encoding: Option<&str>,
        form: Form,
    ) -> Result<Vec<(u64, String)>, String> {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("x");
        std::fs::write(&path, bytes).unwrap();
        let encoding = encoding.map(|name| Encoding::for_label(name.as_bytes()).unwrap());
        let mut rows = Rows::open(&path, format, encoding, form).map_err(|e| e.to_string())?;
        let mut found = vec![(0, rows.names.join("|"))];
        let all = |rows: &mut Rows| {
            let mut found = Vec::new();
            while let Some(record) = rows.next().map_err(|error| error.to_string())? {
                let values = record.values.iter().map(|value| match value {
                    Value::Null => "∅",
                    Value::Text(text) | Value::Json(text) => text,
                });
                found.push((record.line, values.collect::<Vec<_>>().join("|")));
            }
            Ok::<_, String>(found)
        };
        let first = all(&mut rows)?;
        let mark = rows.mark();
        rows.again().unwrap();
        // The second time is the same.
        assert_eq!(all(&mut rows)?, first);
        assert_eq!(rows.mark(), mark);
        found.extend(first);
        Ok(found)
    }

    fn read(text: &str, format: Format) -> Result<Vec<(u64, String)>, String> {
        read_with(text.as_bytes(), format, None, form())
    }

    fn rows(expected: &[(u64, &str)]) -> Vec<(u64, String)> {
        expected
            .iter()
            .map(|(line, text)| (*line, (*text).to_owned()))
            .collect()
    }

    #[test]
    fn csv_from_a_spreadsheet_is_read_as_it_was_meant() {
        let text = "\u{feff}id;First Name;\"a;b\"\r\n1;\"Ada \"\"L\"\"\";\"two\r\nlines\"\r\n2;;\"\"\r\n3;x;y";
        assert_eq!(
            read(text, Format::Csv).unwrap(),
            rows(&[
                (0, "id|First Name|a;b"),
                (2, "1|Ada \"L\"|two\r\nlines"),
                (4, "2|∅|"),
                (5, "3|x|y")
            ])
        );
        let text = "sep=|\nid|x\n1|,;\n\n\n";
        assert_eq!(
            read(text, Format::Csv).unwrap(),
            rows(&[(0, "id|x"), (3, "1|,;")])
        );
        // Line breaks of old programs for the Mac.
        assert_eq!(
            read("a,b\r1,2\r3,\r", Format::Csv).unwrap(),
            rows(&[(0, "a|b"), (2, "1|2"), (3, "3|∅")])
        );
        assert_eq!(read("a,b", Format::Csv).unwrap(), rows(&[(0, "a|b")]));
        // With one column, an empty line is a row.
        assert_eq!(
            read("a\n1\n\n\"\"\n", Format::Csv).unwrap(),
            rows(&[(0, "a"), (2, "1"), (3, "∅"), (4, "")])
        );
    }

    #[test]
    fn what_is_wrong_with_a_file_is_told_with_its_line() {
        for (text, expected) in [
            ("a,b\n1,2\n3\n", "line 3 has 1 value instead of 2"),
            ("a,b\n1,2,3\n", "line 2 has 3 values instead of 2"),
            ("a,b\n\n1,2\n", "line 2 is empty"),
            ("a,b\n1,x\"y\n", "line 2: a quote stands in the middle"),
            (
                "a,b\n1,2\n1,\"x\n2,y\n",
                "line 3: the quote that opens here has no end",
            ),
            ("a,b\n1,\"x\"y\n", "line 2: there is something between"),
            ("a,b;c\n1,2\n", "--separator"),
            ("a,a\n1,2\n", "two columns with the name \"a\""),
            ("", "the file is empty"),
        ] {
            let error = read(text, Format::Csv).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
        for (text, expected) in [
            ("a\tb\nC:\\dir\t1\n", "line 2: a \\ stands only"),
            ("a\tb\n1\n", "line 2 has 1 value"),
        ] {
            let error = read(text, Format::Tsv).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
        for (text, expected) in [
            ("[{\"a\": 1}\n, {\"a\": x}]", "line 2 is not valid JSON"),
            ("[{\"a\": 1}", "in the middle of its list"),
            ("[{\"a\": 1},]", "each row has to be an object"),
            ("[1]", "each row has to be an object"),
            ("[{\"a\": 1, \"a\": 2}]", "\"a\" twice"),
            ("[{\"a\": 1}] x", "behind the list"),
            ("{\"a\": 1", "has no end"),
        ] {
            let error = read(text, Format::Json).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn tsv_and_json_keep_what_was_exported() {
        assert_eq!(
            read("a\tb\n\\N\tx\\ty\\\\\\n\n\t\\\\N\n", Format::Tsv).unwrap(),
            rows(&[(0, "a|b"), (2, "∅|x\ty\\\n"), (3, "|\\N")])
        );
        let json = "[\n {\"a\": 1.50, \"b\": null},\n {\"b\": \"x\\\"}\", \"c\": {\"d\": [1, \"]\"]}}\n]\n";
        let expected = rows(&[
            (0, "a|b|c"),
            (2, "1.50|∅|∅"),
            (3, "∅|x\"}|{\"d\": [1, \"]\"]}"),
        ]);
        assert_eq!(read(json, Format::Json).unwrap(), expected);
        let lines = "{\"a\": 1.50, \"b\": null}\n{\"b\": \"x\\\"}\", \"c\": {\"d\": [1, \"]\"]}}\n";
        let found = read(lines, Format::Jsonl).unwrap();
        assert_eq!(
            found[1..].iter().map(|(_, row)| row).collect::<Vec<_>>(),
            expected[1..].iter().map(|(_, row)| row).collect::<Vec<_>>()
        );
        assert_eq!(read("[]", Format::Json).unwrap(), rows(&[(0, "")]));
    }

    #[test]
    fn a_file_can_have_another_encoding_and_every_mistake_in_it_is_found() {
        let read = |bytes: &[u8], encoding| read_with(bytes, Format::Csv, encoding, form());
        let expected = rows(&[(0, "a|ş"), (2, "é|€")]);
        let utf16 = |text: &str, big: bool, mark: bool| {
            let mark = if mark { "\u{feff}" } else { "" };
            let units = format!("{mark}{text}");
            let units = units.encode_utf16();
            units
                .flat_map(|unit| {
                    if big {
                        unit.to_be_bytes()
                    } else {
                        unit.to_le_bytes()
                    }
                })
                .collect::<Vec<u8>>()
        };
        let text = "a,ş\né,€\n";
        for big in [true, false] {
            assert_eq!(read(&utf16(text, big, true), None).unwrap(), expected);
        }
        assert_eq!(
            read(&utf16(text, false, false), Some("utf-16le")).unwrap(),
            expected
        );
        let error = read(&utf16(text, false, false), None).unwrap_err();
        assert!(error.contains("--encoding utf-16le"), "{error}");
        assert_eq!(
            read(b"a,\xfe\n\xe9,\x80\n", Some("windows-1254")).unwrap(),
            expected
        );
        let error = read(b"a,b\n1,2\n1,\xe9\n", None).unwrap_err();
        assert!(
            error.starts_with("line 3 has a character that isn't UTF-8"),
            "{error}"
        );
        let error = read(b"a,b\n1,\x81\n", Some("windows-1252")).unwrap_err();
        assert!(
            error.starts_with("line 2 has a character that isn't windows-1252"),
            "{error}"
        );
        let error = read(b"\xef\xbb\xbfa,b\n", Some("windows-1252")).unwrap_err();
        assert!(error.contains("Leave out --encoding"), "{error}");
        assert!(read(b"PK\x03\x04", None).unwrap_err().contains("Excel"));
    }

    #[test]
    fn rows_are_the_same_wherever_the_file_is_cut_into_pieces() {
        // The pieces have 256 KB, and these rows shift against them.
        let mut text = "id,text\r\n".to_owned();
        let mut expected = Vec::new();
        for number in 0..60_000_u64 {
            text += &format!("{number},\"a \"\"{number}\"\"\r\n\u{1f600}\"\r\n");
            expected.push((
                2 + number * 2,
                format!("{number}|a \"{number}\"\r\n\u{1f600}"),
            ));
        }
        let found = read(&text, Format::Csv).unwrap();
        assert_eq!(found[1..], expected[..]);
        let long = "x".repeat(3_000_000);
        let found = read(&format!("a,b\n1,\"{long}\"\n2,y\n"), Format::Csv).unwrap();
        assert_eq!(found[1].1.len(), long.len() + 2);
        assert_eq!(found[2], (3, "2|y".to_owned()));
    }

    #[test]
    fn what_means_null_can_be_said() {
        let form = Form {
            nulls: vec!["NULL".to_owned(), "0000-00-00".to_owned()],
            empty_is_text: true,
            ..form()
        };
        let text = "a,b,c\nNULL,\"NULL\",\n0000-00-00,x,\"\"\n";
        let found = read_with(text.as_bytes(), Format::Csv, None, form).unwrap();
        assert_eq!(found[1..], rows(&[(2, "∅|NULL|"), (3, "∅|x|")])[..]);
    }

    proptest! {
        /// What the export writes comes back as it was, whatever is in it.
        #[test]
        fn any_text_survives_every_format(
            rows in prop::collection::vec(prop::collection::vec(prop::option::of(
                "[a\"',;\\\\\\t\r\n=ü\u{1f600} N{}\\[\\]]{0,8}"), 2), 1..6),
        ) {
            let columns = ["a", "b\"\n"].map(|name| Column {
                name: name.to_owned(),
                type_name: "text".to_owned(),
                kind: ValueKind::Text,
                source: None,
            });
            let cells: Vec<Row> = rows
                .iter()
                .map(|row| row.iter().map(|value| match value {
                    None => Cell::Null,
                    Some(text) => Cell::Text(text.clone()),
                }).collect())
                .collect();
            for format in [Format::Csv, Format::Tsv, Format::Json, Format::Jsonl] {
                let text = crate::export::written(format, &columns, &cells);
                let folder = tempfile::tempdir().unwrap();
                let path = folder.path().join("x");
                std::fs::write(&path, text).unwrap();
                let form = Form { separator: Some(','), ..form() };
                let mut read = Rows::open(&path, format, None, form).unwrap();
                for row in &rows {
                    let found = read.next().unwrap().unwrap().values;
                    let found: Vec<Option<String>> = found.into_iter().map(|value| match value {
                        Value::Null => None,
                        Value::Text(text) | Value::Json(text) => Some(text),
                    }).collect();
                    prop_assert_eq!(&found, row);
                }
                prop_assert!(read.next().unwrap().is_none());
            }
        }

        /// Files can come from anywhere. PROPTEST_CASES makes it many of them, in the virtual machine.
        #[test]
        fn no_file_crashes_the_reader(
            bytes in prop::collection::vec(prop_oneof![
                any::<u8>(), prop::sample::select(b"\"\\,;\t\r\n[]{}:null0 sep=".to_vec())], 0..200),
        ) {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("x");
            std::fs::write(&path, &bytes).unwrap();
            for format in [Format::Csv, Format::Tsv, Format::Json, Format::Jsonl] {
                for encoding in [None, Some(encoding_rs::WINDOWS_1252), Some(encoding_rs::UTF_16LE)] {
                    let Ok(mut rows) = Rows::open(&path, format, encoding, form()) else {
                        continue;
                    };
                    for _ in 0..=bytes.len() {
                        match rows.next() {
                            Ok(Some(row)) => prop_assert_eq!(row.values.len(), rows.names.len()),
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
            }
        }
    }
}
