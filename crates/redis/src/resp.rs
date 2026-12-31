//! The protocol of Redis, versions 2 and 3, read piece by piece: of a long string only the
//! beginning is kept, and the elements of a long list are handled one at a time.

use querent_core::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

use crate::error::{lost, protocol};

/// The longest line of a status or an error.
const LINE: usize = 64 * 1024;
const DEPTH: usize = 32;

/// The first line of a value. Elements and the bytes of strings follow it.
#[derive(Debug, PartialEq, Eq)]
pub enum Head {
    Status(String),
    Error(String),
    Integer(i64),
    /// Also a big number and a boolean, as text.
    Number(String),
    Null,
    /// The bytes of a string follow.
    Text(usize),
    /// A text with a format in front, such as `txt:`. Also follows.
    Verbatim(usize),
    BlobError(usize),
    /// Also a set.
    Array(usize),
    /// Pairs of key and value, this many.
    Map(usize),
}

/// A string, of which maybe only the beginning was kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub bytes: Vec<u8>,
    /// The characters in all of it, counted as in UTF-8.
    pub characters: usize,
}

impl Text {
    pub fn is_cut(&self) -> bool {
        characters(&self.bytes) < self.characters
    }
}

fn characters(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&byte| byte & 0xc0 != 0x80).count()
}

async fn line(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<String, Error> {
    let mut bytes = Vec::new();
    let mut limited = reader.take(LINE as u64 + 2);
    limited.read_until(b'\n', &mut bytes).await.map_err(lost)?;
    if bytes.pop() != Some(b'\n') {
        return Err(match bytes.len() {
            0..LINE => lost("it was closed"),
            _ => protocol("a line without an end"),
        });
    }
    if bytes.pop() != Some(b'\r') {
        return Err(protocol("a line that ends without a carriage return"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The next value. Attributes and messages that the server pushes by itself are skipped.
pub async fn head(reader: &mut (impl AsyncBufRead + Unpin + Send)) -> Result<Head, Error> {
    loop {
        let line = line(reader).await?;
        let mut rest = line.chars();
        let Some(mark) = rest.next() else {
            return Err(protocol("an empty line"));
        };
        let rest = rest.as_str();
        let length = || {
            rest.parse::<i64>()
                .map_err(|_| protocol("a length that is no number"))
        };
        let size = |length: i64| usize::try_from(length).map_err(|_| protocol("a length below -1"));
        return Ok(match mark {
            '+' => Head::Status(rest.to_owned()),
            '-' => Head::Error(rest.to_owned()),
            ':' => Head::Integer(length()?),
            ',' | '(' => Head::Number(rest.to_owned()),
            '#' => Head::Number((rest == "t").to_string()),
            '_' => Head::Null,
            '$' | '*' if rest == "-1" => Head::Null,
            '$' => Head::Text(size(length()?)?),
            '=' => Head::Verbatim(size(length()?)?),
            '!' => Head::BlobError(size(length()?)?),
            '*' | '~' => Head::Array(size(length()?)?),
            '%' => Head::Map(size(length()?)?),
            '|' => {
                let count = size(length()?)?.saturating_mul(2);
                skip(reader, count).await?;
                continue;
            }
            '>' => {
                let count = size(length()?)?;
                skip(reader, count).await?;
                continue;
            }
            _ => return Err(protocol("a line with an unknown first character")),
        });
    }
}

/// The bytes of a string whose head has been read, keeping at most `keep` of them.
pub async fn text(
    reader: &mut (impl AsyncBufRead + Unpin),
    length: usize,
    keep: usize,
) -> Result<Text, Error> {
    let mut left = length;
    let mut bytes = Vec::with_capacity(length.min(keep).min(LINE));
    let mut total = 0;
    while left > 0 {
        let buffer = reader.fill_buf().await.map_err(lost)?;
        if buffer.is_empty() {
            return Err(lost("it was closed"));
        }
        let part = &buffer[..buffer.len().min(left)];
        total += characters(part);
        let room = keep.saturating_sub(bytes.len()).min(part.len());
        bytes.extend_from_slice(&part[..room]);
        let used = part.len();
        reader.consume(used);
        left -= used;
    }
    let mut end = [0; 2];
    reader.read_exact(&mut end).await.map_err(lost)?;
    if end != *b"\r\n" {
        return Err(protocol("a string that is longer than it says"));
    }
    Ok(Text {
        bytes,
        characters: total,
    })
}

/// Reads this many values and forgets them.
pub async fn skip(
    reader: &mut (impl AsyncBufRead + Unpin + Send),
    count: usize,
) -> Result<(), Error> {
    let mut left = count;
    while left > 0 {
        left -= 1;
        match head_without_extras(reader).await? {
            Head::Text(length) | Head::Verbatim(length) | Head::BlobError(length) => {
                text(reader, length, 0).await?;
            }
            Head::Array(more) => left = left.saturating_add(more),
            Head::Map(more) => left = left.saturating_add(more.saturating_mul(2)),
            _ => {}
        }
    }
    Ok(())
}

/// For [`skip`], which [`head`] calls for what it leaves out.
fn head_without_extras<'a, R: AsyncBufRead + Unpin + Send>(
    reader: &'a mut R,
) -> std::pin::Pin<Box<dyn Future<Output = Result<Head, Error>> + Send + 'a>> {
    Box::pin(head(reader))
}

/// A whole value, as far as the budget reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Status(String),
    Error(String),
    Integer(i64),
    Number(String),
    Null,
    Text(Text),
    Verbatim(Text),
    Array(Vec<Value>),
    Map(Vec<(Value, Value)>),
    /// What didn't fit.
    More,
}

impl Value {
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// A short text of the server, whole.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Status(text) | Self::Number(text) => Some(text),
            Self::Text(text) | Self::Verbatim(text) => std::str::from_utf8(&text.bytes).ok(),
            _ => None,
        }
    }
}

/// How much of a value is kept: so many bytes of its strings, and so many values in all.
pub struct Budget {
    pub bytes: usize,
    pub values: usize,
}

/// Reads the value that begins with `head`.
pub fn value<'a, R: AsyncBufRead + Unpin + Send>(
    reader: &'a mut R,
    head: Head,
    budget: &'a mut Budget,
    depth: usize,
) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, Error>> + Send + 'a>> {
    Box::pin(async move {
        if depth > DEPTH {
            return Err(protocol("lists in lists without end"));
        }
        budget.values = budget.values.saturating_sub(1);
        Ok(match head {
            Head::Status(text) => Value::Status(text),
            Head::Error(text) => Value::Error(text),
            Head::Integer(number) => Value::Integer(number),
            Head::Number(number) => Value::Number(number),
            Head::Null => Value::Null,
            Head::Text(length) => {
                let text = text(reader, length, budget.bytes).await?;
                budget.bytes -= text.bytes.len();
                Value::Text(text)
            }
            Head::Verbatim(length) => {
                let mut text = text(reader, length, budget.bytes.saturating_add(4)).await?;
                budget.bytes = budget.bytes.saturating_sub(text.bytes.len());
                // `txt:` in front.
                text.bytes.drain(..text.bytes.len().min(4));
                text.characters = text.characters.saturating_sub(4);
                Value::Verbatim(text)
            }
            Head::BlobError(length) => {
                let text = text(reader, length, LINE).await?;
                Value::Error(String::from_utf8_lossy(&text.bytes).into_owned())
            }
            Head::Array(count) => {
                let mut items = Vec::new();
                for at in 0..count {
                    if budget.values == 0 {
                        skip(reader, count - at).await?;
                        items.push(Value::More);
                        break;
                    }
                    let head = self::head(reader).await?;
                    items.push(value(reader, head, budget, depth + 1).await?);
                }
                Value::Array(items)
            }
            Head::Map(count) => {
                let mut items = Vec::new();
                for at in 0..count {
                    if budget.values == 0 {
                        skip(reader, (count - at).saturating_mul(2)).await?;
                        items.push((Value::More, Value::More));
                        break;
                    }
                    let head = self::head(reader).await?;
                    let key = value(reader, head, budget, depth + 1).await?;
                    let head = self::head(reader).await?;
                    items.push((key, value(reader, head, budget, depth + 1).await?));
                }
                Value::Map(items)
            }
        })
    })
}

/// A command as the server reads it.
pub fn encode(arguments: &[impl AsRef<[u8]>]) -> Vec<u8> {
    let mut bytes = format!("*{}\r\n", arguments.len()).into_bytes();
    for argument in arguments {
        let argument = argument.as_ref();
        bytes.extend_from_slice(format!("${}\r\n", argument.len()).as_bytes());
        bytes.extend_from_slice(argument);
        bytes.extend_from_slice(b"\r\n");
    }
    bytes
}

#[cfg(test)]
mod tests {
    use tokio::io::BufReader;

    use super::*;

    async fn read(bytes: &[u8], budget: Budget) -> Result<Value, Error> {
        let mut reader = BufReader::with_capacity(3, bytes);
        let mut budget = budget;
        let head = head(&mut reader).await?;
        let found = value(&mut reader, head, &mut budget, 0).await?;
        assert!(reader.fill_buf().await.unwrap().is_empty(), "left over");
        Ok(found)
    }

    fn all() -> Budget {
        Budget {
            bytes: 1000,
            values: 1000,
        }
    }

    #[tokio::test]
    async fn every_kind_of_value_is_read() {
        let text = |text: &str| {
            Value::Text(Text {
                bytes: text.into(),
                characters: text.chars().count(),
            })
        };
        let bytes =
            b">2\r\n+message\r\n+x\r\n|1\r\n+a\r\n:1\r\n%2\r\n$1\r\na\r\n*3\r\n_\r\n#t\r\n,1.5\r\n\
                      +b\r\n~1\r\n$-1\r\n";
        assert_eq!(
            read(bytes, all()).await.unwrap(),
            Value::Map(vec![
                (
                    text("a"),
                    Value::Array(vec![
                        Value::Null,
                        Value::Number("true".into()),
                        Value::Number("1.5".into())
                    ])
                ),
                (Value::Status("b".into()), Value::Array(vec![Value::Null])),
            ])
        );
    }

    #[tokio::test]
    async fn only_as_much_as_the_budget_is_kept_and_all_is_read() {
        let budget = Budget {
            bytes: 3,
            values: 3,
        };
        let found = read(
            b"*4\r\n$4\r\n\xc3\xa4bc\r\n$1\r\nz\r\n*1\r\n:1\r\n:2\r\n",
            budget,
        );
        let Value::Array(items) = found.await.unwrap() else {
            panic!();
        };
        let Value::Text(first) = &items[0] else {
            panic!();
        };
        assert!(first.is_cut());
        assert_eq!((first.bytes.len(), first.characters), (3, 3));
        assert_eq!(items[2], Value::More);
        assert_eq!(items.len(), 3);
    }

    #[tokio::test]
    async fn what_is_not_the_protocol_is_an_error() {
        for bytes in [
            &b"HTTP/1.1 200 OK\r\n"[..],
            b"$5\r\nab",
            b"$1\r\nabc\r\n",
            b"*-5\r\n",
            b"+OK\n",
            &b"*1\r\n".repeat(100),
        ] {
            assert!(read(bytes, all()).await.is_err(), "{bytes:?}");
        }
    }
}
