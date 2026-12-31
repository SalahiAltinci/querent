//! Values as they travel, and the text for each of them.
//!
//! Dates always look the same, whatever the session has set with `nls_date_format`. Numbers keep
//! all of their digits, which `sqlplus` cuts to 10.

use std::{borrow::Cow, fmt::Write as _};

use querent_core::Cell;

use crate::{
    buffer::{Bad, Read, Reader},
    column::{Column, Travel},
};

/// A value from a row. Some need more questions to the server before they are a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// The same as in the row before.
    Same,
    Cell(Cell),
    Zoned(Zoned),
    /// The attributes of an object, without their types.
    Object(Vec<u8>),
    /// The rows of a query inside of the query.
    Cursor {
        id: u16,
        columns: Vec<Column>,
    },
    /// The beginning of a large value.
    Large(Large),
}

/// A time for which only the server knows the offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zoned {
    pub time: Time,
    pub digits: Option<usize>,
    /// In a time zone with a name, as the bytes that the server understands. Otherwise it is in
    /// that of the database, and belongs into that of the session.
    pub region: Option<[u8; 13]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Large {
    pub locator: Vec<u8>,
    pub is_text: bool,
    /// From an `nclob`, which is always in UTF-16.
    pub is_national: bool,
    pub start: Vec<u8>,
    /// Of the whole value, in units of UTF-16 or in bytes.
    pub length: Option<u64>,
}

/// The form of texts in the national character set, which UTF-16 is by default.
const NATIONAL: u8 = 2;

/// Bits in a locator, which is what a large value is called on the wire.
mod locator {
    pub const TEMPORARY: [(usize, u8); 2] = [(4, 0x40), (7, 0x01)];
    /// The server frees it itself.
    pub const FLEETING: (usize, u8) = (4, 0x20);
    pub const UTF_16: (usize, u8) = (6, 0x80);
    pub const LITTLE_ENDIAN: (usize, u8) = (7, 0x40);
}

impl Large {
    fn has(&self, (at, bit): (usize, u8)) -> bool {
        self.locator.get(at).is_some_and(|byte| byte & bit != 0)
    }

    /// Such a value takes up room in the server until somebody says that it isn't needed.
    pub fn is_temporary(&self) -> bool {
        !self.has(locator::FLEETING) && locator::TEMPORARY.iter().any(|bit| self.has(*bit))
    }

    fn is_utf_16(&self) -> bool {
        self.is_national || self.has(locator::UTF_16)
    }

    /// How much of the value has arrived, in the same unit as `length`.
    pub fn arrived(&self) -> u64 {
        let bytes = self.start.len() as u64;
        if !self.is_text {
            bytes
        } else if self.is_utf_16() {
            bytes / 2
        } else {
            String::from_utf8_lossy(&self.start).encode_utf16().count() as u64
        }
    }

    /// How much more to read for a cell with at most `limit` characters, or none if this is
    /// enough. The server counts in units of UTF-16, and some characters have two of them.
    pub fn missing(&self, limit: usize) -> u64 {
        let arrived = self.arrived();
        let left = self.length.unwrap_or(u64::MAX).saturating_sub(arrived);
        if !self.is_text {
            return left.min((limit.div_ceil(2) as u64).saturating_sub(arrived));
        }
        let characters = self.text().chars().count();
        let missing = limit.saturating_sub(characters) as u64;
        let units = if arrived > characters as u64 { 2 } else { 1 };
        left.min(missing.saturating_mul(units))
    }

    /// Without the first half of a character whose other half didn't come along.
    fn text(&self) -> Cow<'_, str> {
        if self.is_utf_16() {
            Cow::Owned(utf_16(&self.start, self.has(locator::LITTLE_ENDIAN)))
        } else {
            String::from_utf8_lossy(&self.start)
        }
    }

    pub fn into_cell(self, limit: usize) -> Cell {
        let arrived = self.arrived();
        let missing = usize::try_from(self.length.unwrap_or(0).saturating_sub(arrived));
        let missing = missing.unwrap_or(usize::MAX);
        if !self.is_text {
            return cut(&hex(&self.start, limit), limit, missing.saturating_mul(2));
        }
        cut(&self.text(), limit, missing)
    }
}

/// A cell for the beginning of a text of which `missing` characters didn't come along.
fn cut(text: &str, limit: usize, missing: usize) -> Cell {
    match Cell::text(text, limit) {
        cell if missing == 0 => cell,
        Cell::Text(start) => Cell::Cut {
            length: start.chars().count().saturating_add(missing),
            start,
        },
        Cell::Cut { start, length } => Cell::Cut {
            start,
            length: length.saturating_add(missing),
        },
        Cell::Null => Cell::Null,
    }
}

fn utf_16(bytes: &[u8], little_endian: bool) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units = pairs.iter().map(|pair| {
        if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        }
    });
    let is_first_half = |unit: &u16| (0xd800..0xdc00).contains(unit);
    let mut units: Vec<u16> = units.collect();
    units.pop_if(|last| is_first_half(last));
    char::decode_utf16(units)
        .map(|char| char.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// All of it with a `limit` that is large enough, and otherwise a bit more than the limit, so
/// that `Cell::text` sees that something is missing.
fn hex(bytes: &[u8], limit: usize) -> String {
    let mut text = String::with_capacity(bytes.len().min(limit) * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02X}");
    }
    text
}

impl Value {
    pub const NULL: Self = Self::Cell(Cell::Null);

    fn text(text: impl Into<String>) -> Self {
        Self::Cell(Cell::Text(text.into()))
    }

    /// A text in UTF-8. Oracle doesn't tell an empty text from null.
    pub fn characters(bytes: &[u8], limit: usize) -> Self {
        if bytes.is_empty() {
            return Self::NULL;
        }
        Self::Cell(Cell::text(&String::from_utf8_lossy(bytes), limit))
    }
}

/// Reads one value of a row.
pub fn read(reader: &mut Reader<'_>, column: &Column, fields: u8, limit: usize) -> Read<Value> {
    // Then the server leaves out the value as a whole.
    let always_there = matches!(
        column.described,
        Travel::LONG | Travel::LONG_RAW | Travel::LOGICAL_ROW_ID
    );
    if column.buffer == 0 && !always_there {
        return Ok(Value::NULL);
    }
    match column.travel {
        Travel::CLOB | Travel::BLOB => {
            // The server adds what it adds to `long`, see there.
            let converted = column.travel != column.described;
            read_large(reader, column.travel == Travel::CLOB, converted)
        }
        Travel::BFILE => {
            if reader.number()? == 0 {
                return Ok(Value::NULL);
            }
            file(&reader.bytes()?)
        }
        Travel::OBJECT => read_object(reader),
        Travel::CURSOR => {
            if reader.u8()? == 0 {
                return Ok(Value::NULL);
            }
            let columns = crate::call::read_columns(reader, fields)?;
            let id = reader.number16()?;
            Ok(Value::Cursor { id, columns })
        }
        Travel::ROW_ID => read_row_id(reader),
        Travel::LOGICAL_ROW_ID => read_logical_row_id(reader),
        Travel::LONG | Travel::LONG_RAW => {
            let bytes = reader.bytes()?;
            // Whether it is null, and whether it was cut. The first can be negative.
            reader.skip_numbers(2)?;
            if bytes.is_empty() {
                return Ok(Value::NULL);
            }
            scalar(&bytes, column.travel, column.form, None, limit)
        }
        // Where another object is, as `sqlplus` shows it.
        Travel::REF => {
            let bytes = reader.bytes()?;
            if bytes.is_empty() {
                return Ok(Value::NULL);
            }
            Ok(Value::text(format!("00{}", hex(&bytes, usize::MAX / 2))))
        }
        _ => {
            let bytes = reader.bytes()?;
            let precision = Some((column.precision, column.scale));
            scalar(&bytes, column.travel, column.form, precision, limit)
        }
    }
}

fn read_large(reader: &mut Reader<'_>, is_text: bool, converted: bool) -> Read<Value> {
    if reader.number()? == 0 {
        if converted {
            reader.skip_numbers(2)?;
        }
        return Ok(Value::NULL);
    }
    let length = Some(reader.number()?);
    // The size of the pieces in which it is stored.
    reader.skip_number()?;
    let mut is_national = false;
    if is_text {
        let has_charset = reader.u8()? != 0;
        if has_charset {
            reader.skip_number()?;
        }
        is_national = reader.u8()? == NATIONAL;
    }
    let start = reader.bytes()?.into_owned();
    let locator = reader.bytes()?.into_owned();
    if converted {
        reader.skip_numbers(2)?;
    }
    Ok(Value::Large(Large {
        locator,
        is_text,
        is_national,
        start,
        length,
    }))
}

fn read_object(reader: &mut Reader<'_>) -> Read<Value> {
    // The number of its type, its own, and the state of the database.
    for _ in 0..3 {
        reader.counted_bytes()?;
    }
    reader.skip_number()?;
    let size = reader.number()?;
    reader.skip_number()?;
    if size == 0 {
        return Ok(Value::NULL);
    }
    Ok(Value::Object(reader.bytes()?.into_owned()))
}

fn read_row_id(reader: &mut Reader<'_>) -> Read<Value> {
    if reader.u8()? == 0 {
        return Ok(Value::NULL);
    }
    let object = reader.number32()?;
    let file = reader.number16()?;
    reader.u8()?;
    let block = reader.number32()?;
    let row = reader.number16()?;
    Ok(Value::text(row_id(object, file, block, row)))
}

const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn row_id(object: u32, file: u16, block: u32, row: u16) -> String {
    let parts = [(object, 6), (file.into(), 3), (block, 6), (row.into(), 3)];
    let mut text = String::with_capacity(18);
    for (number, digits) in parts {
        for digit in (0..digits).rev() {
            text.push(char::from(DIGITS[(number >> (digit * 6) & 63) as usize]));
        }
    }
    text
}

/// The row of a table that is stored in the order of its key, or of another database.
fn read_logical_row_id(reader: &mut Reader<'_>) -> Read<Value> {
    if reader.bytes()?.is_empty() {
        return Ok(Value::NULL);
    }
    let bytes = reader.bytes()?;
    if let [1, a, b, c, d, e, f, g, h, i, j, k, l, ..] = bytes[..] {
        return Ok(Value::text(row_id(
            u32::from_be_bytes([a, b, c, d]),
            u16::from_be_bytes([e, f]),
            u32::from_be_bytes([g, h, i, j]),
            u16::from_be_bytes([k, l]),
        )));
    }
    let mut text = "*".to_owned();
    for group in bytes.get(1..).unwrap_or_default().chunks(3) {
        let part = |index: usize| u32::from(group.get(index).copied().unwrap_or(0));
        let bits = part(0) << 16 | part(1) << 8 | part(2);
        for digit in 0..=group.len() {
            text.push(char::from(DIGITS[(bits >> (18 - digit * 6) & 63) as usize]));
        }
    }
    Ok(Value::text(text))
}

/// The folder and the name of a file outside of the database, which `sqlplus` shows in the same
/// way.
fn file(locator: &[u8]) -> Read<Value> {
    let mut reader = Reader::new(locator);
    reader.skip(16)?;
    let mut name = || {
        let length = usize::from(reader.u16()?);
        Ok::<_, Bad>(String::from_utf8_lossy(reader.take(length)?).into_owned())
    };
    let (folder, file) = (name()?, name()?);
    Ok(Value::text(format!("bfilename('{folder}', '{file}')")))
}

/// Text for a value of a simple type. With an object, the precision and scale aren't known here.
pub fn scalar(
    bytes: &[u8],
    travel: Travel,
    form: u8,
    precision: Option<(u8, i8)>,
    limit: usize,
) -> Read<Value> {
    if bytes.is_empty() {
        return Ok(Value::NULL);
    }
    let digits = precision.map(|(_, scale)| usize::try_from(scale).unwrap_or(0).min(9));
    let text = match travel {
        Travel::VARCHAR | Travel::CHAR | Travel::LONG if form == NATIONAL => {
            return Ok(Value::Cell(Cell::text(&utf_16(bytes, false), limit)));
        }
        Travel::VARCHAR | Travel::CHAR | Travel::LONG => {
            return Ok(Value::characters(bytes, limit));
        }
        Travel::RAW | Travel::LONG_RAW => {
            return Ok(Value::Cell(Cell::text(&hex(bytes, limit), limit)));
        }
        Travel::NUMBER => number(bytes),
        Travel::INTEGER => match bytes {
            [a, b, c, d] => Some(i32::from_be_bytes([*a, *b, *c, *d]).to_string()),
            _ => None,
        },
        Travel::FLOAT => match bytes {
            [a, b, c, d] => {
                let bits = u32::from_be_bytes([*a, *b, *c, *d]);
                let bits = if bits >> 31 == 1 {
                    bits ^ 1 << 31
                } else {
                    !bits
                };
                Some(float(
                    &f32::from_bits(bits),
                    f64::from(f32::from_bits(bits)),
                ))
            }
            _ => None,
        },
        Travel::DOUBLE => <[u8; 8]>::try_from(bytes).ok().map(|bytes| {
            let bits = u64::from_be_bytes(bytes);
            let bits = if bits >> 63 == 1 {
                bits ^ 1 << 63
            } else {
                !bits
            };
            float(&f64::from_bits(bits), f64::from_bits(bits))
        }),
        Travel::BOOLEAN => bytes
            .last()
            .map(|last| if *last == 1 { "TRUE" } else { "FALSE" }.to_owned()),
        Travel::INTERVAL_YM => interval_ym(bytes, precision),
        Travel::INTERVAL_DS => interval_ds(bytes, precision),
        Travel::DATE | Travel::TIMESTAMP | Travel::TIMESTAMP_TZ | Travel::TIMESTAMP_LTZ => {
            let time = Time::read(bytes);
            let region = <[u8; 13]>::try_from(bytes).ok();
            let region = region.filter(|bytes| bytes[11] & 0x80 != 0);
            if let Some(time) = time
                && (region.is_some() || travel == Travel::TIMESTAMP_LTZ)
            {
                return Ok(Value::Zoned(Zoned {
                    time,
                    digits,
                    region,
                }));
            }
            time.map(|time| {
                let digits = if travel == Travel::DATE {
                    Some(0)
                } else {
                    digits
                };
                let mut text = time.text(digits);
                if let [.., hours, minutes] = bytes
                    && bytes.len() == 13
                {
                    let minutes = (i32::from(*hours) - 20) * 60 + i32::from(*minutes) - 60;
                    text = time.with_offset(minutes, digits);
                }
                text
            })
        }
        other => return Ok(Value::text(format!("(type {})", other.0))),
    };
    text.map(Value::text)
        .ok_or(Bad::Unknown("a value that doesn't fit its type"))
}

/// The shortest text that is this number again.
fn float(short: &(impl std::fmt::Display + std::fmt::LowerExp), value: f64) -> String {
    if value.is_nan() {
        "Nan".to_owned()
    } else if value.is_infinite() {
        if value > 0.0 { "Inf" } else { "-Inf" }.to_owned()
    } else if value == 0.0 || (1e-5..1e16).contains(&value.abs()) {
        short.to_string()
    } else {
        format!("{short:e}")
    }
}

/// Two digits in each byte after the first one, which holds the sign and the place of the point.
/// For negative numbers everything is inverted.
fn number(bytes: &[u8]) -> Option<String> {
    let (first, rest) = bytes.split_first()?;
    let positive = first & 0x80 != 0;
    match (first, rest) {
        (0x80, []) => return Some("0".to_owned()),
        (0xff, [0x65]) => return Some("Inf".to_owned()),
        (0x00, []) => return Some("-Inf".to_owned()),
        _ => {}
    }
    let exponent = i32::from(if positive { *first } else { !first }) - 192;
    let mut digits = String::new();
    for byte in rest {
        let pair = if positive {
            byte.checked_sub(1)?
        } else if *byte == 102 {
            break;
        } else {
            101_u8.checked_sub(*byte)?
        };
        if pair > 99 {
            return None;
        }
        let _ = write!(digits, "{pair:02}");
    }
    // Where the point is, counted from the first digit.
    let point = exponent * 2;
    let (whole, fraction) = match usize::try_from(point) {
        Ok(point) if point < digits.len() => {
            let (whole, fraction) = digits.split_at(point);
            (whole.to_owned(), fraction.to_owned())
        }
        Ok(point) => (format!("{digits:0<point$}"), String::new()),
        Err(_) => {
            let zeros = "0".repeat(point.unsigned_abs() as usize);
            (String::new(), zeros + &digits)
        }
    };
    let whole = whole.trim_start_matches('0');
    let fraction = fraction.trim_end_matches('0');
    let mut text = if positive { "" } else { "-" }.to_owned();
    text.push_str(if whole.is_empty() { "0" } else { whole });
    if !fraction.is_empty() {
        text.push('.');
        text.push_str(fraction);
    }
    Some(text)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Time {
    year: i32,
    month: u32,
    day: u32,
    /// Since midnight.
    minutes: i32,
    seconds: u8,
    nanoseconds: u32,
}

impl Time {
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let [century, year, month, day, hour, minute, second, rest @ ..] = bytes else {
            return None;
        };
        let nanoseconds = match rest {
            [a, b, c, d, ..] => u32::from_be_bytes([*a, *b, *c, *d]),
            _ => 0,
        };
        let known = (1..=12).contains(month)
            && (1..=31).contains(day)
            && (1..=24).contains(hour)
            && (1..=60).contains(minute)
            && (1..=60).contains(second);
        if !known {
            return None;
        }
        Some(Self {
            year: (i32::from(*century) - 100) * 100 + i32::from(*year) - 100,
            month: u32::from(*month),
            day: u32::from(*day),
            minutes: (i32::from(*hour) - 1) * 60 + i32::from(*minute) - 1,
            seconds: second - 1,
            nanoseconds,
        })
    }

    /// The beginning of its quarter of an hour. No zone changes its clocks in between.
    pub fn quarter(self) -> Self {
        Self {
            minutes: self.minutes / 15 * 15,
            seconds: 0,
            nanoseconds: 0,
            ..self
        }
    }

    /// The time in UTC and the difference to it, as people in that place would write it.
    pub fn with_offset(self, minutes: i32, digits: Option<usize>) -> String {
        let sign = if minutes < 0 { '-' } else { '+' };
        let text = self.shifted(minutes).text(digits);
        let minutes = minutes.abs();
        format!("{text} {sign}{:02}:{:02}", minutes / 60, minutes % 60)
    }

    /// As the server wants to have it, in UTC.
    pub fn bytes(self) -> [u8; 13] {
        let [a, b, c, d] = self.nanoseconds.to_be_bytes();
        [
            (self.year / 100 + 100) as u8,
            (self.year % 100 + 100) as u8,
            self.month as u8,
            self.day as u8,
            (self.minutes / 60 + 1) as u8,
            (self.minutes % 60 + 1) as u8,
            self.seconds + 1,
            a,
            b,
            c,
            d,
            20,
            60,
        ]
    }

    /// The same moment on a clock that is so many minutes ahead.
    pub fn shifted(self, minutes: i32) -> Self {
        let minutes = self.minutes + minutes;
        let mut time = Self {
            minutes: minutes.rem_euclid(24 * 60),
            ..self
        };
        match minutes.div_euclid(24 * 60) {
            days if days > 0 => {
                time.day += 1;
                if time.day > days_of_month(time.year, time.month) {
                    time.day = 1;
                    time.month += 1;
                }
                if time.month > 12 {
                    time.month = 1;
                    time.year += 1;
                }
            }
            days if days < 0 => {
                time.day -= 1;
                if time.day == 0 {
                    time.month -= 1;
                    if time.month == 0 {
                        time.month = 12;
                        time.year -= 1;
                    }
                    time.day = days_of_month(time.year, time.month);
                }
            }
            _ => {}
        }
        time
    }

    /// Without a number of digits, only those that matter.
    pub fn text(self, digits: Option<usize>) -> String {
        let mut text = if self.year < 0 { "-" } else { "" }.to_owned();
        let _ = write!(
            text,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year.abs(),
            self.month,
            self.day,
            self.minutes / 60,
            self.minutes % 60,
            self.seconds
        );
        let fraction = format!("{:09}", self.nanoseconds);
        let fraction = match digits {
            Some(digits) => fraction.get(..digits).unwrap_or(&fraction),
            None => fraction.trim_end_matches('0'),
        };
        if !fraction.is_empty() {
            let _ = write!(text, ".{fraction}");
        }
        text
    }
}

fn days_of_month(year: i32, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        // Oracle uses the old calendar before October 1582.
        2 if year % 4 == 0 && (year < 1582 || year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

fn interval_ym(bytes: &[u8], precision: Option<(u8, i8)>) -> Option<String> {
    let [a, b, c, d, months] = bytes else {
        return None;
    };
    let years = i64::from(u32::from_be_bytes([*a, *b, *c, *d])) - 0x8000_0000;
    let months = i64::from(*months) - 60;
    let sign = if years < 0 || months < 0 { '-' } else { '+' };
    let width = usize::from(precision.map_or(2, |(digits, _)| digits));
    Some(format!("{sign}{:0width$}-{:02}", years.abs(), months.abs()))
}

fn interval_ds(bytes: &[u8], precision: Option<(u8, i8)>) -> Option<String> {
    let [a, b, c, d, hours, minutes, seconds, e, f, g, h] = bytes else {
        return None;
    };
    let number = |bytes| i64::from(u32::from_be_bytes(bytes)) - 0x8000_0000;
    let days = number([*a, *b, *c, *d]);
    let nanoseconds = number([*e, *f, *g, *h]);
    let part = |byte: &u8| i64::from(*byte) - 60;
    let parts = [days, part(hours), part(minutes), part(seconds), nanoseconds];
    let sign = if parts.iter().any(|part| *part < 0) {
        '-'
    } else {
        '+'
    };
    let [days, hours, minutes, seconds, nanoseconds] = parts.map(i64::abs);
    let width = usize::from(precision.map_or(2, |(digits, _)| digits));
    let mut text = format!("{sign}{days:0width$} {hours:02}:{minutes:02}:{seconds:02}");
    let fraction = format!("{nanoseconds:09}");
    let digits = precision.map_or(6, |(_, scale)| usize::try_from(scale).unwrap_or(0));
    if digits > 0 {
        let _ = write!(text, ".{}", fraction.get(..digits).unwrap_or(&fraction));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: &[u8]) -> String {
        number(bytes).unwrap()
    }

    #[test]
    fn numbers_keep_all_digits() {
        assert_eq!(text(&[0x80]), "0");
        assert_eq!(text(&[0xc1, 2]), "1");
        assert_eq!(text(&[0xc2, 2]), "100");
        assert_eq!(text(&[0xc2, 13, 35, 57]), "1234.56");
        assert_eq!(text(&[0xc0, 51]), "0.5");
        assert_eq!(text(&[0xbf, 2]), "0.0001");
        assert_eq!(text(&[0xbf, 11]), "0.001");
        assert_eq!(text(&[0x3e, 100, 102]), "-1");
        assert_eq!(text(&[0x3f, 51, 102]), "-0.5");
        assert_eq!(text(&[0xc3, 2]), "10000");
        assert_eq!(text(&[0xff, 0x65]), "Inf");
        assert_eq!(number(&[0xc1, 0]), None);
        assert_eq!(number(&[0xc1, 200]), None);
        assert_eq!(number(&[]), None);
    }

    #[test]
    fn a_time_moves_over_the_end_of_a_year() {
        let time = Time::read(&[120, 123, 12, 31, 24, 31, 1]).unwrap();
        assert_eq!(time.text(Some(0)), "2023-12-31 23:30:00");
        assert_eq!(time.shifted(60).text(Some(0)), "2024-01-01 00:30:00");
        let back = time.shifted(60).shifted(-60);
        assert_eq!(back, time);
        let march = Time::read(&[120, 124, 3, 1, 1, 1, 1]).unwrap();
        assert_eq!(march.shifted(-1).text(None), "2024-02-29 23:59:00");
    }

    #[test]
    fn a_time_before_christ_is_negative() {
        let time = Time::read(&[53, 88, 1, 1, 1, 1, 1]).unwrap();
        assert_eq!(time.text(Some(0)), "-4712-01-01 00:00:00");
    }

    #[test]
    fn an_impossible_time_is_no_time() {
        assert_eq!(Time::read(&[0; 7]), None);
        assert_eq!(Time::read(&[120, 124, 13, 1, 1, 1, 1]), None);
        assert_eq!(Time::read(&[120, 124]), None);
    }

    #[test]
    fn a_large_value_that_was_cut_tells_its_length() {
        let large = |is_text, start: &[u8], length| Large {
            locator: vec![0, 0, 0, 0, 0, 0, 0x80, 0],
            is_text,
            is_national: false,
            start: start.to_vec(),
            length: Some(length),
        };
        let whole = large(true, &[0, b'a', 0, b'b'], 2).into_cell(5);
        assert_eq!(whole, Cell::Text("ab".to_owned()));
        let cut = large(true, &[0, b'a', 0, b'b'], 9).into_cell(1);
        let expected = Cell::Cut {
            start: "a".to_owned(),
            length: 9,
        };
        assert_eq!(cut, expected);
        let bytes = large(false, &[1, 255], 4).into_cell(4);
        let expected = Cell::Cut {
            start: "01FF".to_owned(),
            length: 8,
        };
        assert_eq!(bytes, expected);
    }
}
