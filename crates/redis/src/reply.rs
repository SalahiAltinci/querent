//! Makes a table of an answer, row by row while it is read.

use querent_core::{Cell, Column, Error, Limits, Notice, Output, Row, ValueKind, text};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    sync::{mpsc, watch},
};

use crate::{
    agents::upper,
    connect::Stream,
    error::{lost, protocol, server},
    resp::{self, Budget, Head, Text, Value},
};

const BATCH_ROWS: usize = 500;
/// How many types are asked for at once.
const TYPES: usize = 500;
const BATCH_BYTES: usize = 512 * 1024;
/// What is kept of an answer that comes as lines of text, such as `info`.
const LINES: usize = 1 << 20;

type Reader = BufReader<Box<dyn Stream>>;

/// How the elements of a list become rows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    Plain,
    /// Two columns of this name, whether the server sends pairs or one after the other.
    Pairs(&'static str, &'static str),
    /// A cursor, then a list.
    Scan(Option<(&'static str, &'static str)>),
    /// The same with the names of keys, which get their types next to them.
    Keys,
}

pub fn shape(arguments: &[Vec<u8>]) -> Shape {
    let name = arguments.first().map(|a| upper(a)).unwrap_or_default();
    let has = |option: &str| {
        arguments[1.min(arguments.len())..]
            .iter()
            .any(|a| a.eq_ignore_ascii_case(option.as_bytes()))
    };
    const MEMBER: (&str, &str) = ("member", "score");
    const FIELD: (&str, &str) = ("field", "value");
    match name.as_str() {
        "HGETALL" => Shape::Pairs(FIELD.0, FIELD.1),
        "CONFIG" => Shape::Pairs("name", "value"),
        "HRANDFIELD" if has("WITHVALUES") => Shape::Pairs(FIELD.0, FIELD.1),
        "ZPOPMIN" | "ZPOPMAX" => Shape::Pairs(MEMBER.0, MEMBER.1),
        _ if name.starts_with('Z') && has("WITHSCORES") => Shape::Pairs(MEMBER.0, MEMBER.1),
        "SCAN" => Shape::Keys,
        "SSCAN" => Shape::Scan(None),
        "HSCAN" if !has("NOVALUES") => Shape::Scan(Some(FIELD)),
        "HSCAN" => Shape::Scan(None),
        "ZSCAN" => Shape::Scan(Some(MEMBER)),
        _ => Shape::Plain,
    }
}

/// A string as `redis-cli` shows one that isn't plain text: in quotes, with escapes.
pub fn escaped(bytes: &[u8]) -> String {
    let mut text = String::from("\"");
    for &byte in bytes {
        match byte {
            b'"' => text.push_str("\\\""),
            b'\\' => text.push_str("\\\\"),
            b'\n' => text.push_str("\\n"),
            b'\r' => text.push_str("\\r"),
            b'\t' => text.push_str("\\t"),
            0x07 => text.push_str("\\a"),
            0x08 => text.push_str("\\b"),
            0x20..=0x7e => text.push(char::from(byte)),
            _ => text.push_str(&format!("\\x{byte:02x}")),
        }
    }
    text.push('"');
    text
}

/// The text of a string, if it is one that can be shown as it is.
fn plain(text: &Text) -> Option<&str> {
    let readable = |s: &str| !s.chars().any(|c| c.is_control() && !"\n\r\t".contains(c));
    let valid = match std::str::from_utf8(&text.bytes) {
        Ok(valid) => valid,
        // Cut in the middle of a character.
        Err(error) if text.is_cut() && error.error_len().is_none() => {
            std::str::from_utf8(&text.bytes[..error.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    readable(valid).then_some(valid)
}

/// Inside of a list or map, where strings need quotes to be told apart.
fn nested(value: &Value, into: &mut String) {
    let list = |into: &mut String, items: &[Value]| {
        for (at, item) in items.iter().enumerate() {
            if at > 0 {
                into.push_str(", ");
            }
            nested(item, into);
        }
    };
    match value {
        Value::Null => into.push_str("null"),
        Value::Integer(number) => into.push_str(&number.to_string()),
        Value::Number(number) => into.push_str(number),
        Value::Status(status) => into.push_str(status),
        Value::Error(error) => {
            into.push_str("(error) ");
            into.push_str(error);
        }
        Value::Text(string) | Value::Verbatim(string) => match plain(string) {
            Some(plain) => {
                let quoted = plain
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
                    .replace('\t', "\\t");
                into.push_str(&format!("\"{quoted}\""));
            }
            None => into.push_str(&escaped(&string.bytes)),
        },
        Value::Array(items) => {
            into.push('[');
            list(into, items);
            into.push(']');
        }
        Value::Map(entries) => {
            into.push('{');
            for (at, (key, value)) in entries.iter().enumerate() {
                if at > 0 {
                    into.push_str(", ");
                }
                nested(key, into);
                into.push_str(": ");
                nested(value, into);
            }
            into.push('}');
        }
        Value::More(_) => into.push('…'),
    }
}

/// How many characters of a list or map are not in what [`nested`] shows.
fn missing(value: &Value) -> usize {
    match value {
        Value::Text(string) | Value::Verbatim(string) => string.missing(),
        Value::Array(items) => items.iter().map(missing).fold(0, usize::saturating_add),
        Value::Map(entries) => entries
            .iter()
            .map(|(key, value)| missing(key).saturating_add(missing(value)))
            .fold(0, usize::saturating_add),
        // The `…` and what separates it are shown.
        Value::More(length) => length.saturating_sub(3),
        _ => 0,
    }
}

/// A cell whose text is only a part of the value, which has `length` characters in all.
fn cut(shown: &str, limit: usize, length: usize) -> Cell {
    Cell::Cut {
        start: shown.chars().take(limit).collect(),
        length,
    }
}

fn cell(value: &Value, limit: usize) -> Cell {
    match value {
        Value::Null => Cell::Null,
        Value::Text(string) | Value::Verbatim(string) => match plain(string) {
            Some(shown) if string.is_cut() => cut(shown, limit, string.characters),
            Some(shown) => Cell::text(shown, limit),
            // What isn't text is as long as its bytes, however long the escapes are.
            None => {
                let shown = escaped(&string.bytes);
                if string.is_cut() || shown.len() > limit {
                    // Without the closing quote: the value goes on.
                    cut(&shown[..shown.len() - 1], limit, string.size)
                } else {
                    Cell::Text(shown)
                }
            }
        },
        Value::Status(status) => Cell::text(status, limit),
        Value::Error(error) => Cell::text(&format!("(error) {error}"), limit),
        other => {
            let mut shown = String::new();
            nested(other, &mut shown);
            match missing(other) {
                0 => Cell::text(&shown, limit),
                missing => cut(&shown, limit, shown.chars().count().saturating_add(missing)),
            }
        }
    }
}

fn type_of(value: Option<&Value>) -> (&'static str, ValueKind) {
    match value {
        Some(Value::Integer(_)) => ("integer", ValueKind::Number),
        Some(Value::Number(_)) => ("double", ValueKind::Number),
        Some(Value::Status(_)) => ("status", ValueKind::Text),
        Some(Value::Array(_)) => ("list", ValueKind::Other),
        Some(Value::Map(_)) => ("map", ValueKind::Other),
        Some(Value::Error(_)) => ("error", ValueKind::Text),
        _ => ("string", ValueKind::Text),
    }
}

fn column(name: &str, value: Option<&Value>) -> Column {
    let (type_name, kind) = type_of(value);
    Column {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        kind,
        source: None,
    }
}

/// Sends rows while the caller takes them, and reads the answer to its end all the same.
pub struct Table<'a> {
    pub reader: &'a mut Reader,
    pub limits: Limits,
    pub output: &'a mpsc::Sender<Output>,
    pub cancelled: watch::Receiver<bool>,
    /// Whether a cancel leaves out the rest of the rows. Not for a command that may write:
    /// its answer can be all that is left of what it has removed.
    pub stoppable: bool,
    pub open: bool,
    pub sent: usize,
    pub truncated: bool,
    /// Which elements of a list are errors, counted from 1, and the first of them. Only for `exec`,
    /// whose commands can fail one by one, so there every element is read.
    pub failures: Option<(Vec<usize>, String)>,
    batch: Vec<Row>,
    bytes: usize,
}

impl<'a> Table<'a> {
    pub fn new(
        reader: &'a mut Reader,
        limits: Limits,
        output: &'a mpsc::Sender<Output>,
        cancelled: watch::Receiver<bool>,
    ) -> Self {
        Self {
            reader,
            limits,
            output,
            cancelled,
            stoppable: true,
            open: true,
            sent: 0,
            truncated: false,
            failures: None,
            batch: Vec::new(),
            bytes: 0,
        }
    }

    fn budget(&self) -> Budget {
        Budget {
            bytes: self.limits.cell.saturating_mul(4).saturating_add(8),
            values: self.limits.cell.min(10_000) + 2,
        }
    }

    async fn value(&mut self, head: Head, budget: Budget) -> Result<Value, Error> {
        let mut budget = budget;
        resp::value(self.reader, head, &mut budget, 0).await
    }

    async fn next(&mut self) -> Result<Value, Error> {
        let head = resp::head(self.reader).await?;
        let budget = self.budget();
        self.value(head, budget).await
    }

    fn takes_more(&self) -> bool {
        let cancelled = self.stoppable && *self.cancelled.borrow();
        self.open && self.sent < self.limits.rows && !cancelled
    }

    async fn columns(&mut self, columns: Vec<Column>) {
        self.open &= self.output.send(Output::Columns(columns)).await.is_ok();
    }

    async fn row(&mut self, row: &[&Value]) {
        if !self.takes_more() {
            self.truncated = true;
            return;
        }
        let row: Row = row.iter().map(|v| cell(v, self.limits.cell)).collect();
        self.bytes += row
            .iter()
            .map(|c| c.as_str().map_or(0, str::len) + 8)
            .sum::<usize>();
        self.batch.push(row);
        self.sent += 1;
        if self.batch.len() >= BATCH_ROWS || self.bytes >= BATCH_BYTES {
            self.flush().await;
        }
    }

    pub async fn flush(&mut self) {
        if self.open && !self.batch.is_empty() {
            let batch = std::mem::take(&mut self.batch);
            self.open = self.output.send(Output::Rows(batch)).await.is_ok();
            self.bytes = 0;
        }
    }

    pub async fn notice(&mut self, message: String) {
        let notice = Notice {
            severity: "NOTICE".to_owned(),
            code: None,
            message,
            detail: None,
            hint: None,
        };
        self.open &= self.output.send(Output::Notice(notice)).await.is_ok();
    }

    /// Rows of one column, for `count` elements that follow.
    async fn list(&mut self, count: usize) -> Result<(), Error> {
        if count == 0 {
            self.columns(vec![column("value", None)]).await;
        }
        for at in 0..count {
            if at > 0 && self.failures.is_none() && !self.takes_more() {
                self.truncated = true;
                return resp::skip(self.reader, count - at).await.map(drop);
            }
            let value = self.next().await?;
            if let (Some((failed, first)), Value::Error(message)) = (&mut self.failures, &value) {
                if failed.is_empty() {
                    first.clone_from(message);
                }
                failed.push(at + 1);
            }
            if at == 0 {
                self.columns(vec![column("value", Some(&value))]).await;
            }
            self.row(&[&value]).await;
        }
        Ok(())
    }

    /// The names of `count` keys follow. Asks for the type of each, which `scan` doesn't tell.
    async fn keys(&mut self, count: usize) -> Result<(), Error> {
        let mut keys = Vec::new();
        for at in 0..count {
            if !self.takes_more() || keys.len() >= self.limits.rows {
                self.truncated = true;
                resp::skip(self.reader, count - at).await?;
                break;
            }
            keys.push(self.next().await?);
        }
        self.columns(vec![column("key", None), column("type", None)])
            .await;
        for part in keys.chunks(TYPES) {
            if !self.takes_more() {
                self.truncated = true;
                break;
            }
            let mut questions = Vec::new();
            for key in part {
                questions.extend(match key {
                    Value::Text(key) if !key.is_cut() => resp::encode(&[&b"TYPE"[..], &key.bytes]),
                    // There is no key with half a name, and each needs an answer.
                    _ => resp::encode(&[&b"TYPE"[..], b""]),
                });
            }
            self.reader.write_all(&questions).await.map_err(lost)?;
            self.reader.flush().await.map_err(lost)?;
            for key in part {
                let kind = match self.next().await? {
                    // The key has just gone, or the login may not ask.
                    Value::Status(kind) if kind != "none" => Value::Status(kind),
                    _ => Value::Null,
                };
                self.row(&[key, &kind]).await;
            }
        }
        Ok(())
    }

    /// Two columns. `count` elements follow, which are pairs, or else come one after the other.
    async fn pairs(&mut self, count: usize, names: (&str, &str)) -> Result<(), Error> {
        let mut at = 0;
        let mut first = true;
        while at < count {
            if !first && !self.takes_more() {
                self.truncated = true;
                return resp::skip(self.reader, count - at).await.map(drop);
            }
            let value = self.next().await?;
            at += 1;
            let (left, right) = match value {
                Value::Array(mut pair) if pair.len() == 2 => {
                    let right = pair.pop().unwrap_or(Value::Null);
                    (pair.pop().unwrap_or(Value::Null), right)
                }
                left if at < count => {
                    at += 1;
                    (left, self.next().await?)
                }
                left => (left, Value::Null),
            };
            if std::mem::take(&mut first) {
                self.columns(vec![
                    column(names.0, Some(&left)),
                    column(names.1, Some(&right)),
                ])
                .await;
            }
            self.row(&[&left, &right]).await;
        }
        if first {
            self.columns(vec![column(names.0, None), column(names.1, None)])
                .await;
        }
        Ok(())
    }

    /// The whole answer, whose first line has been read. An error reply is returned as error.
    pub async fn answer(&mut self, head: Head, shape: Shape) -> Result<(), Error> {
        match head {
            Head::Error(message) => return Err(server(&message)),
            Head::BlobError(_) => {
                let budget = self.budget();
                let value = self.value(head, budget).await?;
                let Value::Error(message) = value else {
                    return Err(protocol("an error that is none"));
                };
                return Err(server(&message));
            }
            Head::Array(count) => match shape {
                Shape::Scan(_) | Shape::Keys if count == 2 => {
                    let cursor = self.next().await?;
                    let Head::Array(items) = resp::head(self.reader).await? else {
                        return Err(protocol("a scan without a list"));
                    };
                    match shape {
                        Shape::Scan(Some(names)) => self.pairs(items, names).await?,
                        Shape::Keys => self.keys(items).await?,
                        _ => self.list(items).await?,
                    }
                    let cursor = cursor.as_str().unwrap_or_default().to_owned();
                    let message = if cursor == "0" {
                        "the scan is complete".to_owned()
                    } else {
                        format!("there is more: scan again with the cursor {cursor}")
                    };
                    self.flush().await;
                    self.notice(message).await;
                }
                Shape::Pairs(left, right) => self.pairs(count, (left, right)).await?,
                _ => self.list(count).await?,
            },
            Head::Map(count) => {
                let names = match shape {
                    Shape::Pairs(left, right) => (left, right),
                    _ => ("key", "value"),
                };
                self.pairs(count.saturating_mul(2), names).await?;
            }
            Head::Verbatim(_) => {
                let budget = Budget {
                    bytes: LINES,
                    values: 1,
                };
                let value = self.value(head, budget).await?;
                let Value::Verbatim(string) = value else {
                    return Err(protocol("a text that is none"));
                };
                self.columns(vec![column("value", None)]).await;
                self.truncated |= string.is_cut();
                let lines = String::from_utf8_lossy(&string.bytes);
                for line in lines.lines() {
                    let line = Value::Status(text::escape(line, |c| c == '\0', |_| "\\0".into()));
                    self.row(&[&line]).await;
                }
            }
            head => {
                let budget = self.budget();
                let value = self.value(head, budget).await?;
                self.columns(vec![column("value", Some(&value))]).await;
                self.row(&[&value]).await;
            }
        }
        self.flush().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_no_plain_text_is_shown_as_redis_cli_shows_it() {
        assert_eq!(escaped(b"a\"\\\n\x00\xff"), r#""a\"\\\n\x00\xff""#);
        let string = |bytes: &[u8]| {
            Value::Text(Text {
                bytes: bytes.to_vec(),
                characters: String::from_utf8_lossy(bytes).chars().count(),
                size: bytes.len(),
            })
        };
        assert_eq!(cell(&string("ä\nb".as_bytes()), 10), Cell::text("ä\nb", 10));
        assert_eq!(cell(&string(b"\x01"), 10), Cell::text(r#""\x01""#, 10));
        let list = Value::Array(vec![string(b"a b"), Value::Integer(1), Value::Null]);
        assert_eq!(cell(&list, 100), Cell::text(r#"["a b", 1, null]"#, 100));
    }

    /// Reads an answer as a table does, with its budget, and makes a cell of it.
    async fn read_cell(bytes: &[u8], limit: usize) -> Cell {
        let mut reader = tokio::io::BufReader::new(bytes);
        let mut budget = Budget {
            bytes: limit * 4 + 8,
            values: limit + 2,
        };
        let head = resp::head(&mut reader).await.unwrap();
        let value = resp::value(&mut reader, head, &mut budget, 0).await;
        cell(&value.unwrap(), limit)
    }

    #[tokio::test]
    async fn a_cut_value_says_how_long_the_whole_one_is() {
        let length = |cell| match cell {
            Cell::Cut { length, .. } => length,
            other => panic!("not cut: {other:?}"),
        };
        let mut binary = b"$1000000\r\n".to_vec();
        binary.resize(binary.len() + 1_000_000, 0);
        binary.extend_from_slice(b"\r\n");
        assert_eq!(length(read_cell(&binary, 50).await), 1_000_000);
        // `["abcdefgh", "abcdefgh", ...]`
        let items = 1000;
        let list = format!("*{items}\r\n{}", "$8\r\nabcdefgh\r\n".repeat(items));
        let whole = items * 12;
        assert_eq!(length(read_cell(list.as_bytes(), 50).await), whole);
        // A long string inside of a list.
        let list = format!("*1\r\n$5000\r\n{}\r\n", "y".repeat(5000));
        assert_eq!(length(read_cell(list.as_bytes(), 50).await), 5004);
    }
}
