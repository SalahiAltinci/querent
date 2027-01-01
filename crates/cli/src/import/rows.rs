//! The rows of a file in one of the formats. Nothing is made up here: a row with too few values, or
//! a quote where none can be, is an error with its line.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    path::Path,
};

use encoding_rs::Encoding;
use querent_sql::fit::{Given, Guess, Reading};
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
    /// Where it begins, or its number if the file has several on one line, see `Rows::unit`.
    pub line: u64,
    /// One for each name.
    pub values: Vec<Value>,
    /// From a JSON file, where a text and a number are two things.
    pub is_json: bool,
}

impl Record {
    pub fn watch(&self, guesses: &mut [Guess], reading: &Reading) {
        for (value, guess) in self.values.iter().zip(guesses) {
            if let Some(given) = value.given() {
                let is_text = self.is_json && matches!(value, Value::Text(_));
                guess.add(given, self.line, is_text, reading);
            }
        }
    }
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
    /// Lines in front of the header, such as a title.
    pub skip: u64,
    /// Somebody has looked at the names already and said where they go.
    pub has_maps: bool,
}

/// What programs write for null. As a text in a table it is hardly ever meant.
const NULLS: [&str; 5] = ["NULL", "null", "\\N", "(null)", "<null>"];

pub struct Rows {
    text: Text,
    format: Format,
    form: Form,
    pub separator: char,
    /// Of the columns. Without a header they are numbers from 1.
    pub names: Vec<String>,
    /// The columns whose header is empty. Their name is their number.
    pub nameless: Vec<bool>,
    /// What a place in the file is called: `line`, or `row` if a line of JSON has several.
    pub unit: &'static str,
    /// How often each column has one of `NULLS` as a text.
    pub null_words: Vec<BTreeMap<&'static str, u64>>,
    /// Rows so far.
    count: u64,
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

/// What stands above the names, as people write it into spreadsheets.
fn is_title(line: u64, texts: usize, count: usize, skip: u64) -> Failure {
    let what = match texts {
        1 => "has only one name".to_owned(),
        texts => format!("has names for only {texts} of {count} columns"),
    };
    format!(
        "line {line} {what}, as if it was a title. --skip {skip} leaves out what stands in front \
         of the names"
    )
    .into()
}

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
            nameless: Vec::new(),
            unit: "line",
            null_words: Vec::new(),
            count: 0,
            places: HashMap::new(),
            is_in_list: false,
            missing: Vec::new(),
            quoted: 0,
        };
        match format {
            Format::Csv | Format::Tsv => rows.read_header()?,
            // Any object can have a name that the ones before don't have.
            Format::Json | Format::Jsonl | Format::Insert => {
                let mut last = 0;
                while let Some((line, pairs)) = rows.object()? {
                    if line == last {
                        rows.unit = "row";
                    }
                    last = line;
                    for (name, _) in pairs {
                        if !rows.places.contains_key(&name) {
                            rows.places.insert(name.clone(), rows.names.len());
                            rows.names.push(name);
                        }
                    }
                }
            }
        }
        rows.nameless.resize(rows.names.len(), false);
        rows.again()?;
        Ok(rows)
    }

    /// Reads these texts as null from now on.
    pub fn add_null(&mut self, text: &str) {
        self.form.nulls.push(text.to_owned());
    }

    /// Whether texts can stand for null. JSON has a null of its own.
    pub fn has_nulls(&self) -> bool {
        matches!(self.format, Format::Csv | Format::Tsv)
    }

    /// One for each column.
    pub fn guesses(&self) -> Vec<Guess> {
        vec![Guess::default(); self.names.len()]
    }

    /// A few values of each column from the first rows, to recognize it by.
    pub fn samples(&mut self) -> Result<Vec<Vec<String>>, Failure> {
        let mut samples = vec![Vec::new(); self.names.len()];
        // Whatever is wrong with a row is told when all of them are read.
        for _ in 0..20 {
            let Ok(Some(record)) = self.next() else { break };
            for (found, value) in samples.iter_mut().zip(&record.values) {
                let text = value.given().map(|given| given.text()).unwrap_or_default();
                if found.len() < 3 && !text.is_empty() && !found.iter().any(|known| known == text) {
                    found.push(text.to_owned());
                }
            }
        }
        self.again()?;
        Ok(samples)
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
        self.count = 0;
        if matches!(self.format, Format::Csv | Format::Tsv) {
            self.skip_mark()?;
            self.skip_lines()?;
            if self.form.has_header {
                self.cells()?;
            }
        }
        self.quoted = 0;
        self.null_words = vec![BTreeMap::new(); self.names.len()];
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

    /// Whatever stands in them, also quotes.
    fn skip_lines(&mut self) -> Result<(), Failure> {
        for _ in 0..self.form.skip {
            loop {
                let (rest, is_over) = (self.text.rest(), self.text.is_over());
                let end = rest.find(['\n', '\r']);
                if let Some(end) = end
                    && let Some(length) = line_break(&rest[end..], is_over)
                {
                    self.text.used(end + length);
                    break;
                }
                if is_over {
                    let count = self.form.skip;
                    return Err(format!("the file has no more than {count} lines").into());
                }
                self.text.more()?;
            }
        }
        // Often there is an empty line between a title and the names.
        while self.form.skip > 0 {
            self.need(2)?;
            let (rest, is_over) = (self.text.rest(), self.text.is_over());
            match line_break(rest, is_over) {
                Some(length) if rest.starts_with(['\n', '\r']) => self.text.used(length),
                _ => break,
            }
        }
        Ok(())
    }

    fn read_header(&mut self) -> Result<(), Failure> {
        let said = self.skip_mark()?;
        self.skip_lines()?;
        if let Some(said) = said {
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
        let count = cells.len();
        let has_text = |cells: &[Value]| {
            let texts = cells.iter().filter(|cell| {
                let given = cell.given();
                given.is_some_and(|given| !given.text().trim().is_empty())
            });
            texts.count()
        };
        // `Customers 2026;;;` above the names, which only the lines below can tell from a file with
        // a separator at the end of each line.
        let texts = has_text(&cells);
        let is_mostly_empty = texts * 2 < count;
        if count > 1 && !self.form.has_maps && (texts == 1 || is_mostly_empty) {
            // What is above the names can have several lines.
            let far = if is_mostly_empty { 10 } else { 1 };
            let mut below = Vec::new();
            while below.len() < far
                && let Ok(Some((line, cells))) = self.cells()
            {
                below.push((line, has_text(&cells)));
            }
            let fuller = below
                .iter()
                .find(|(_, filled)| *filled > texts && filled * 2 > count)
                .or_else(|| {
                    below
                        .first()
                        .filter(|(_, filled)| texts == 1 && *filled > 1)
                });
            if let Some((names, _)) = fuller {
                // The line with `sep=` isn't counted.
                let skip = names - 1 - u64::from(said.is_some());
                return Err(is_title(line, texts, count, skip));
            }
        }
        let is_guess = self.form.separator.is_none() && said.is_none();
        if count == 1 && is_guess && !self.form.has_maps && self.is_wider_below()? {
            return Err(is_title(line, 1, 1, self.form.skip + 1));
        }
        for cell in cells {
            let name = match cell {
                Value::Text(text) | Value::Json(text) => text,
                Value::Null => String::new(),
            };
            if !name.trim().is_empty() && self.names.contains(&name) {
                return Err(format!(
                    "line {line} has two columns with the name {}",
                    crate::terminal::quoted(&name)
                )
                .into());
            }
            self.nameless.push(name.trim().is_empty());
            self.names.push(name);
        }
        for at in 0..count {
            if self.nameless[at] {
                let mut name = (at + 1).to_string();
                while self.names.contains(&name) {
                    name.insert(0, '#');
                }
                self.names[at] = name;
            }
        }
        Ok(())
    }

    /// Whether the two lines below the first one have the same separators, which that one doesn't.
    fn is_wider_below(&mut self) -> Result<bool, Failure> {
        const FAR: usize = 64 * 1024;
        while self.text.rest().len() < FAR
            && self.text.rest().matches('\n').count() < 2
            && !self.text.is_over()
        {
            self.text.more()?;
        }
        let mut lines = self
            .text
            .rest()
            .lines()
            .filter(|line| !line.trim().is_empty());
        let (Some(one), Some(two)) = (lines.next(), lines.next()) else {
            return Ok(false);
        };
        let count = |line: &str, separator: char| {
            // What stands in quotes separates nothing.
            let outside = line.split('"').step_by(2);
            outside.map(|part| part.matches(separator).count()).sum()
        };
        // A comma is what is taken for the separator anyway.
        Ok([';', '\t', '|'].into_iter().any(|separator| {
            let first: usize = count(one, separator);
            first > 0 && first == count(two, separator)
        }))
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
                    self.count += 1;
                    return Ok(Some(Record {
                        line,
                        values,
                        is_json: false,
                    }));
                }
                if is_blank && self.is_blank_to_the_end()? {
                    return Ok(None);
                }
                // The names came from a line with a single text in front of a wider table.
                if self.names.len() == 1 && self.count == 0 && self.form.has_header && !is_blank {
                    return Err(is_title(line - 1, 1, 1, self.form.skip + 1));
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
                self.count += 1;
                Ok(Some(Record {
                    line: if self.unit == "row" { self.count } else { line },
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
                    let cells = cells.into_iter().enumerate();
                    let cells = cells.map(|(at, cell)| self.value(at, cell, is_tsv));
                    return Ok(Some((line, cells.collect())));
                }
                Err((at, problem)) => {
                    self.text.used(at);
                    return Err(format!("line {}: {problem}", self.text.line).into());
                }
            }
        }
    }

    fn value(&mut self, at: usize, cell: Cell, is_tsv: bool) -> Value {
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
        // In quotes, somebody has meant the text.
        if !cell.is_quoted
            && let Some(word) = NULLS.iter().find(|word| **word == cell.text)
            && let Some(words) = self.null_words.get_mut(at)
        {
            *words.entry(word).or_default() += 1;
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
            error.starts_with("line 3 has a character that isn't UTF-8. Which of these is it"),
            "{error}"
        );
        let turkish = b"name\nJ\xfcrgen\nAy\xfee A\xf0ao\xf0lu\n";
        let error = read(turkish, None).unwrap_err();
        for line in [
            "line 2 has a character that isn't UTF-8. Which of these is line 3 as it should be?",
            "\n  --encoding windows-1252  Ayþe Aðaoðlu",
            "\n  --encoding windows-1254  Ayşe Ağaoğlu",
            "\n  --encoding macintosh     Ay˛e A",
        ] {
            assert!(error.contains(line), "{line}: {error}");
        }
        assert_eq!(
            read(turkish, Some("windows-1254")).unwrap()[2].1,
            "Ayşe Ağaoğlu"
        );
        // Where one can't tell them apart, all of them are named.
        let error = read(b"a\nJ\xfcrgen\n", None).unwrap_err();
        assert!(
            error.contains("Jürgen   (also windows-1254, windows-1250)"),
            "{error}"
        );
        // Line breaks of old programs for the Mac.
        let error = read(b"a\rJ\x9frgen Gro\xa7\r", None).unwrap_err();
        assert!(
            error.contains("--encoding macintosh     Jürgen Groß"),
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
    fn a_title_above_the_names_is_noticed_and_can_be_skipped() {
        let skip = |skip| Form { skip, ..form() };
        let read = |text: &str, form| read_with(text.as_bytes(), Format::Csv, None, form);
        for (text, count) in [
            ("Customers 2026;;\nid;name;x\n1;a;b\n", 1),
            ("Customers 2026\nid;name;x\n1;a;b\n", 1),
            ("\"All\"\r\nof \"them\r\nid;name;x\r\n1;a;b\r\n", 2),
            ("Customers 2026\r\n\r\nid;name;x\r\n1;a;b\r\n", 1),
        ] {
            if count == 1 {
                let error = read(text, form()).unwrap_err();
                assert!(error.contains("--skip 1 leaves out"), "{text}: {error}");
            }
            let line = count + 2 + u64::from(text.contains("\r\n\r\n"));
            let expected = rows(&[(0, "id|name|x"), (line, "1|a|b")]);
            assert_eq!(read(text, skip(count)).unwrap(), expected, "{text}");
        }
        // Several lines above the names, and one of them has two texts.
        let names = "id;name;x\n1;a;b\n";
        for (above, count, said) in [
            ("Customers 2026;;\n;;\n", 2, "line 1 has only one name,"),
            (
                "Customers 2026;;\n\nAll;;\n",
                3,
                "line 1 has only one name,",
            ),
            (
                "sep=;\nCustomers;;\nAll;;\n",
                2,
                "line 2 has only one name,",
            ),
        ] {
            let text = format!("{above}{names}");
            let error = read(&text, form()).unwrap_err();
            let skips = format!("--skip {count} leaves out");
            assert!(
                error.contains(said) && error.contains(&skips),
                "{text}: {error}"
            );
            assert_eq!(
                read(&text, skip(count)).unwrap()[0].1,
                "id|name|x",
                "{text}"
            );
        }
        let error = read("Customers;2026;;;\na;b;c;d;e\n1;2;3;4;5\n", form()).unwrap_err();
        assert!(
            error.contains(
                "line 1 has names for only 2 of 5 columns, as if it was a title. --skip 1 "
            ),
            "{error}"
        );
        // Nothing below is any fuller, so these are the names.
        assert_eq!(read("id;;\n1;;\n", form()).unwrap().len(), 2);
        assert_eq!(read("a;b;;;\n1;2;;;\n", form()).unwrap().len(), 2);
        // One column of texts is no title.
        let expected = rows(&[(0, "note"), (2, "a; b"), (3, "c; d")]);
        assert_eq!(
            read("note\n\"a; b\"\n\"c; d\"\n", form()).unwrap(),
            expected
        );
        // A separator at the end of each line, and names that somebody has said.
        let expected = rows(&[(0, "id|2"), (2, "1|∅")]);
        assert_eq!(read("id;\n1;\n", form()).unwrap(), expected);
        let mapped = Form {
            has_maps: true,
            ..form()
        };
        assert_eq!(read("id;\n1;x\n", mapped).unwrap()[1].1, "1|x");
        assert!(
            read("a\n", skip(3))
                .unwrap_err()
                .contains("no more than 3 lines")
        );
    }

    #[test]
    fn rows_of_json_on_one_line_have_numbers() {
        let one = "[{\"a\": 1}, {\"a\": 2}]";
        assert_eq!(
            read(one, Format::Json).unwrap(),
            rows(&[(0, "a"), (1, "1"), (2, "2")])
        );
        let several = "[\n{\"a\": 1},\n{\"a\": 2}]";
        assert_eq!(
            read(several, Format::Json).unwrap(),
            rows(&[(0, "a"), (2, "1"), (3, "2")])
        );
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
