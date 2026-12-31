//! Columns of a result and the text of their values.

use querent_core::{Cell, Column, ColumnSource, ValueKind};

use crate::wire::Reader;

/// The character set of values that are bytes and not text.
const BINARY: u16 = 63;

const BIT: u8 = 16;

const UNSIGNED: u16 = 32;
const ENUM: u16 = 256;
const SET: u16 = 2048;

/// What the server says about a column of a result.
#[derive(Debug, Clone)]
pub struct Field {
    pub column: Column,
    /// Shown as hexadecimal digits, as `mysql --binary-as-hex` does.
    pub hex: bool,
}

/// The name of a type that MariaDB stores as another one, such as `uuid`.
fn type_of_its_own(extended: &[u8]) -> Option<String> {
    let mut reader = Reader::new(extended);
    loop {
        let what = reader.u8()?;
        let value = reader.string()?;
        // The other is a format, such as `json`, which the type already says.
        if what == 0 {
            return Some(String::from_utf8_lossy(value).into_owned());
        }
    }
}

pub fn field(packet: &[u8], extended: bool) -> Option<Field> {
    let mut reader = Reader::new(packet);
    let mut text = || Some(String::from_utf8_lossy(reader.string()?).into_owned());
    let _catalog = text()?;
    let schema = text()?;
    let _table = text()?;
    let table = text()?;
    let name = text()?;
    let column = text()?;
    let own_type = if extended {
        type_of_its_own(reader.string()?)
    } else {
        None
    };
    reader.number()?;
    let charset = reader.u16()?;
    let length = reader.u32()?;
    let kind = reader.u8()?;
    let flags = reader.u16()?;
    let decimals = reader.u8()?;

    let bytes = charset == BINARY;
    let hex = kind == BIT || bytes && matches!(kind, 15 | 249..=255);
    let value_kind = match kind {
        0..=5 | 8 | 9 | 13 | 246 => ValueKind::Number,
        7 | 10..=12 | 14 => ValueKind::Time,
        245 => ValueKind::Json,
        _ if hex => ValueKind::Binary,
        _ => ValueKind::Text,
    };
    let source = (!table.is_empty() && !column.is_empty()).then_some(ColumnSource {
        schema,
        relation: table,
        column,
    });
    Some(Field {
        column: Column {
            name,
            type_name: own_type.unwrap_or_else(|| type_name(kind, flags, length, decimals, bytes)),
            kind: value_kind,
            source,
        },
        hex,
    })
}

/// As close to the words of `create table` as a result tells.
fn type_name(kind: u8, flags: u16, length: u32, decimals: u8, bytes: bool) -> String {
    let unsigned = |name: &str| {
        if flags & UNSIGNED == 0 {
            name.to_owned()
        } else {
            format!("{name} unsigned")
        }
    };
    let with_fraction = |name: &str| match decimals {
        1..=6 => format!("{name}({decimals})"),
        _ => name.to_owned(),
    };
    // Lengths of text are counted in bytes of `utf8mb4`.
    let characters = if bytes { length } else { length / 4 };
    let large = |text: &str, blob: &str| {
        let size = match characters {
            0..=255 => "tiny",
            256..=65_535 => "",
            65_536..=16_777_215 => "medium",
            _ => "long",
        };
        format!("{size}{}", if bytes { blob } else { text })
    };
    match kind {
        0 | 246 => {
            // Without the point and the sign.
            let digits = length
                .saturating_sub(u32::from(decimals > 0))
                .saturating_sub(u32::from(flags & UNSIGNED == 0));
            unsigned(&format!("decimal({digits},{decimals})"))
        }
        1 => unsigned("tinyint"),
        2 => unsigned("smallint"),
        3 => unsigned("int"),
        4 => unsigned("float"),
        5 => unsigned("double"),
        6 => "null".to_owned(),
        7 => with_fraction("timestamp"),
        8 => unsigned("bigint"),
        9 => unsigned("mediumint"),
        10 | 14 => "date".to_owned(),
        11 => with_fraction("time"),
        12 => with_fraction("datetime"),
        13 => "year".to_owned(),
        BIT => format!("bit({length})"),
        245 => "json".to_owned(),
        247 => "enum".to_owned(),
        248 => "set".to_owned(),
        249..=252 => large("text", "blob"),
        15 | 253 if bytes => format!("varbinary({length})"),
        15 | 253 => format!("varchar({characters})"),
        254 if flags & ENUM != 0 => "enum".to_owned(),
        254 if flags & SET != 0 => "set".to_owned(),
        254 if bytes => format!("binary({length})"),
        254 => format!("char({characters})"),
        255 => "geometry".to_owned(),
        _ => format!("type {kind}"),
    }
}

impl Field {
    /// `garbled` becomes true when a text is not UTF-8.
    pub fn cell(&self, value: Option<&[u8]>, limit: usize, garbled: &mut bool) -> Cell {
        let Some(value) = value else {
            return Cell::Null;
        };
        if self.hex {
            return hex(value, limit);
        }
        let text = String::from_utf8_lossy(value);
        *garbled |= matches!(text, std::borrow::Cow::Owned(_));
        Cell::text(&text, limit)
    }
}

/// Writes only as many digits as are shown.
fn hex(value: &[u8], limit: usize) -> Cell {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let length = 2 + 2 * value.len();
    let shown = value.len().min(limit.div_ceil(2));
    let mut text = String::with_capacity(2 + 2 * shown);
    text.push_str("0x");
    for &byte in &value[..shown] {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    if length <= limit {
        Cell::Text(text)
    } else {
        text.truncate(limit);
        Cell::Cut {
            start: text,
            length,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_shown_as_hexadecimal_digits() {
        assert_eq!(hex(&[0, 255], 10), Cell::Text("0x00FF".to_owned()));
        assert_eq!(hex(&[], 10), Cell::Text("0x".to_owned()));
        assert_eq!(
            hex(&[0xab; 100], 5),
            Cell::Cut {
                start: "0xABA".to_owned(),
                length: 202
            }
        );
    }
}
