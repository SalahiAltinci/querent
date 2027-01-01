//! Values as they are written in a statement, by the type of their column.
//!
//! What a result shows is only a text. Here it becomes a value again, so each type counts whose
//! text could mean another value: those can't tell rows apart, and some can't be written at all.

use querent_core::catalog::TypeKind;

use crate::{Dialect, Index};

/// Old values that are longer don't become a part of the condition. The engine has compared them
/// before, and nobody could read the statement.
const LONGEST_CONDITION: usize = 200;
/// Of one text in Oracle, in bytes. Longer ones are put together.
const ORACLE_TEXT: usize = 4000;

/// How values of a type are written and compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Integer,
    Decimal,
    /// The same text can stand for several numbers.
    Float,
    Text,
    /// Texts of Oracle's second character set.
    National,
    Boolean,
    /// A date, with or without a time. In a session with another `datestyle`, its text can mean
    /// another day.
    Day,
    /// A date and time that is shown without its time zone, or in a form that can mean two moments.
    Moment,
    /// Something else in quotes that only one value has as its text.
    Plain,
    /// In quotes too, but `=` doesn't exist or is not exact, so its text is compared.
    AsText,
    /// In quotes, and nothing can compare it.
    Opaque,
    Bytes,
    Bits,
    /// Large texts of Oracle.
    Large,
    /// `interval day to second`, and `interval year to month`.
    Seconds,
    Months,
    /// Nobody can write a value of it here.
    Fixed,
    /// SQLite converts nothing here, so `1` and `'1'` are two values that look the same.
    Untyped,
}

/// The type below a domain, and whether it is an enum.
fn base(index: &Index, name: &str) -> (String, bool) {
    let mut name = name.to_owned();
    for _ in 0..10 {
        let types = index
            .catalog()
            .schemas
            .iter()
            .flat_map(|schema| schema.types.iter().map(move |found| (schema, found)));
        let mut same = types.filter(|(schema, found)| {
            let own = index.dialect.written(&found.name);
            name == own || name == format!("{}.{own}", index.dialect.written(&schema.name))
        });
        let Some((_, found)) = same.next() else {
            break;
        };
        if same.next().is_some() {
            // Two schemas have a type of this name.
            return (String::new(), false);
        }
        match (found.kind, &found.base) {
            (TypeKind::Enum, _) => return (name, true),
            (TypeKind::Domain, Some(base)) => name.clone_from(base),
            _ => break,
        }
    }
    (name, false)
}

/// `type_name` is that of the catalog.
pub(crate) fn class(index: &Index, type_name: &str) -> Class {
    let name = type_name.trim().to_lowercase();
    let is = |wanted: &[&str]| {
        wanted.iter().any(|wanted| {
            name.strip_prefix(wanted)
                .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
        })
    };
    match index.dialect {
        Dialect::Postgres => postgres(index, type_name),
        Dialect::Mysql => {
            if is(&[
                "tinyint",
                "smallint",
                "mediumint",
                "int",
                "integer",
                "bigint",
                "year",
            ]) {
                Class::Integer
            } else if is(&["decimal", "numeric"]) {
                Class::Decimal
            } else if is(&["float", "double", "real"]) {
                Class::Float
            } else if is(&[
                "char",
                "varchar",
                "tinytext",
                "text",
                "mediumtext",
                "longtext",
                "enum",
                "set",
            ]) {
                Class::Text
            } else if is(&["date", "datetime", "time"]) {
                Class::Day
            } else if is(&["timestamp"]) {
                Class::Moment
            } else if is(&[
                "binary",
                "varbinary",
                "tinyblob",
                "blob",
                "mediumblob",
                "longblob",
            ]) {
                Class::Bytes
            } else if is(&["bit"]) {
                Class::Bits
            } else if is(&["uuid", "inet4", "inet6"]) {
                Class::Plain
            } else if is(&["json"]) {
                Class::AsText
            } else {
                // Shapes and vectors, which are shown as bytes.
                Class::Fixed
            }
        }
        Dialect::Sqlite => {
            // The rules of SQLite for the affinity of a column, in their order.
            let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
            if name.is_empty() || name == "any" {
                Class::Untyped
            } else if has(&["int"]) {
                Class::Integer
            } else if has(&["char", "clob", "text"]) {
                Class::Text
            } else if has(&["blob"]) {
                Class::Bytes
            } else if has(&["real", "floa", "doub"]) {
                Class::Float
            } else {
                Class::Decimal
            }
        }
        Dialect::Oracle => {
            if is(&["number", "float"]) {
                Class::Decimal
            } else if is(&["binary_float", "binary_double"]) {
                Class::Float
            } else if is(&["varchar2", "char"]) {
                Class::Text
            } else if is(&["nvarchar2", "nchar"]) {
                Class::National
            } else if is(&["clob", "nclob"]) {
                Class::Large
            } else if is(&["timestamp"]) && name.contains("zone") {
                Class::Moment
            } else if is(&["date", "timestamp"]) {
                Class::Day
            } else if is(&["interval day"]) {
                Class::Seconds
            } else if is(&["interval year"]) {
                Class::Months
            } else if is(&["raw"]) {
                Class::Bytes
            } else if is(&["boolean"]) {
                Class::Boolean
            } else if is(&["json"]) {
                Class::Opaque
            } else {
                Class::Fixed
            }
        }
    }
}

fn postgres(index: &Index, type_name: &str) -> Class {
    let (name, is_enum) = base(index, type_name);
    if is_enum {
        return Class::Plain;
    } else if name.ends_with(']') {
        return Class::AsText;
    }
    match name.split_once('(').map_or(&*name, |(name, _)| name) {
        "smallint" | "integer" | "bigint" | "oid" => Class::Integer,
        "numeric" => Class::Decimal,
        "real" | "double precision" => Class::Float,
        "text" | "character varying" | "character" | "name" | "\"char\"" => Class::Text,
        "boolean" => Class::Boolean,
        "date" => Class::Day,
        "uuid" => Class::Plain,
        "bytea" => Class::Bytes,
        // The precision can stand in the middle: `timestamp(3) with time zone`.
        "timestamp" | "timestamp without time zone" | "timestamp with time zone" => Class::Day,
        "time" | "time without time zone" => Class::Plain,
        _ => Class::AsText,
    }
}

fn is_integer(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    (1..=18).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// `-12.50`, without an exponent.
fn is_decimal(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    let all = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    all(whole) && all(fraction)
}

/// `1.5e-10`
fn is_scientific(value: &str) -> bool {
    match value.split_once(['e', 'E']) {
        Some((number, exponent)) => {
            is_decimal(number) && is_integer(exponent.strip_prefix('+').unwrap_or(exponent))
        }
        None => is_decimal(value),
    }
}

/// Bytes as the results of the database show them, without what stands around the digits.
fn digits_of_bytes(value: &str, dialect: Dialect) -> Option<&str> {
    let digits = match dialect {
        Dialect::Postgres => value.strip_prefix("\\x")?,
        Dialect::Mysql => value.strip_prefix("0x")?,
        Dialect::Sqlite => value.strip_prefix("X'")?.strip_suffix('\'')?,
        Dialect::Oracle => value,
    };
    let fits = digits.len().is_multiple_of(2) && digits.bytes().all(|b| b.is_ascii_hexdigit());
    fits.then_some(digits)
}

/// `2024-01-31`, maybe with a time behind it. Returns the parts.
fn day_and_time(value: &str) -> Option<(&str, &str)> {
    let (day, time) = match value.split_once([' ', 'T']) {
        Some((day, time)) => (day, time),
        None => (value, ""),
    };
    let parts: Vec<&str> = day.split('-').collect();
    let all = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    match parts[..] {
        [year, month, date]
            if year.len() >= 4
                && month.len() == 2
                && date.len() == 2
                && all(year)
                && all(month)
                && all(date) =>
        {
            Some((day, time))
        }
        _ => None,
    }
}

/// How many colons a time like `12:30:05.25` has, if it is one.
fn colons(time: &str) -> Option<usize> {
    let mut parts = 0;
    for (at, part) in time.split(':').enumerate() {
        let whole = match (at, part.split_once('.')) {
            (2, Some((whole, fraction)))
                if !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit()) =>
            {
                whole
            }
            (_, Some(_)) => return None,
            (_, None) => part,
        };
        if whole.len() != 2 || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        parts = at;
    }
    (1..=2).contains(&parts).then_some(parts)
}

pub(crate) fn quoted(value: &str, dialect: Dialect) -> String {
    let escapes = value.contains('\\') && matches!(dialect, Dialect::Postgres | Dialect::Mysql);
    // With an `E`, a backslash means the same whatever `standard_conforming_strings` says. The
    // engine makes sure of the same setting in MySQL.
    let mut text = match dialect {
        Dialect::Postgres if escapes => "E'".to_owned(),
        _ => "'".to_owned(),
    };
    for char in value.chars() {
        match char {
            '\'' => text.push_str("''"),
            '\\' if escapes => text.push_str("\\\\"),
            '\0' => text.push_str("\\0"),
            char => text.push(char),
        }
    }
    text.push('\'');
    text
}

/// As `quoted`, for a file. Programs that run such a file go through it line by line, and some
/// change the line breaks, so a value never has one. `mark` stands before each text of Oracle.
fn quoted_in_file(value: &str, dialect: Dialect, mark: &str) -> String {
    let code = |char: char| match (char, dialect) {
        ('\n', Dialect::Postgres | Dialect::Mysql) => Some("\\n".to_owned()),
        ('\r', Dialect::Postgres | Dialect::Mysql) => Some("\\r".to_owned()),
        ('\n' | '\r' | '\0', Dialect::Oracle) => {
            Some(format!("' || chr({}) || {mark}'", u32::from(char)))
        }
        ('\0', Dialect::Sqlite) => Some("' || char(0) || '".to_owned()),
        _ => None,
    };
    if !value.contains(|char| code(char).is_some()) {
        return format!("{mark}{}", quoted(value, dialect));
    }
    let mut text = match dialect {
        Dialect::Postgres => "E'".to_owned(),
        _ => format!("{mark}'"),
    };
    for char in value.chars() {
        match (char, dialect) {
            ('\'', _) => text.push_str("''"),
            ('\\', Dialect::Postgres | Dialect::Mysql) => text.push_str("\\\\"),
            ('\0', Dialect::Mysql) => text.push_str("\\0"),
            _ => match code(char) {
                Some(code) => text.push_str(&code),
                None => text.push(char),
            },
        }
    }
    text.push('\'');
    text
}

/// Texts for Oracle, which takes only 4,000 bytes at once. In a file they are shorter, because
/// SQL*Plus takes no line over 2,499 characters.
fn oracle_text(value: &str, national: bool, large: bool, in_file: bool) -> String {
    let (mark, convert) = if national {
        ("n", "to_nclob")
    } else {
        ("", "to_clob")
    };
    let is_long = value.len() > ORACLE_TEXT;
    let convert = (large || is_long).then_some(convert);
    let mut parts = Vec::new();
    let mut rest = value;
    loop {
        // A quarter, because a character has up to four bytes in any character set.
        let end = rest
            .char_indices()
            .nth(ORACLE_TEXT / 4)
            .filter(|_| is_long || in_file)
            .map_or(rest.len(), |(at, _)| at);
        let (part, behind) = rest.split_at(end);
        let text = if in_file {
            quoted_in_file(part, Dialect::Oracle, mark)
        } else {
            format!("{mark}{}", quoted(part, Dialect::Oracle))
        };
        parts.push(match convert {
            Some(convert) => format!("{convert}({text})"),
            None => text,
        });
        rest = behind;
        if rest.is_empty() {
            break;
        }
    }
    parts.join(if in_file { "\n || " } else { " || " })
}

/// A value for a column, or what is wrong with it. `None` is NULL.
pub(crate) fn literal(
    dialect: Dialect,
    class: Class,
    type_name: &str,
    value: Option<&str>,
) -> Result<String, String> {
    write(dialect, class, type_name, value, false)
}

/// The same for a file with statements, which can run in any session and program. Here a value
/// comes from the database itself and not from a person, so more of them can be written.
pub(crate) fn literal_in_file(
    dialect: Dialect,
    class: Class,
    type_name: &str,
    value: Option<&str>,
) -> Result<String, String> {
    write(dialect, class, type_name, value, true)
}

fn write(
    dialect: Dialect,
    class: Class,
    type_name: &str,
    value: Option<&str>,
    in_file: bool,
) -> Result<String, String> {
    use Class::{
        AsText, Bits, Boolean, Bytes, Day, Decimal, Fixed, Float, Integer, Large, Moment, Months,
        National, Opaque, Plain, Seconds, Text, Untyped,
    };
    // The one empty thing that isn't null for Oracle.
    if in_file && dialect == Dialect::Oracle && value == Some("") {
        match type_name.to_ascii_lowercase().as_str() {
            "clob" | "nclob" => return Ok("empty_clob()".to_owned()),
            "blob" => return Ok("empty_blob()".to_owned()),
            _ => {}
        }
    }
    // Oracle knows no empty text.
    let Some(value) = value.filter(|value| !(value.is_empty() && dialect == Dialect::Oracle))
    else {
        return Ok("null".to_owned());
    };
    let takes_zero = match dialect {
        Dialect::Mysql => true,
        Dialect::Oracle | Dialect::Sqlite => in_file,
        Dialect::Postgres => false,
    };
    if value.contains('\0') && !takes_zero {
        return Err("it has a character with the number 0, which can't be written here".to_owned());
    }
    let in_quotes = || {
        Ok(if in_file {
            quoted_in_file(value, dialect, "")
        } else {
            quoted(value, dialect)
        })
    };
    match (class, dialect) {
        // The kind of a value is what it looks like, and `querent export` tells of that.
        (Untyped, Dialect::Sqlite) if in_file => match digits_of_bytes(value, dialect) {
            Some(digits) => Ok(format!("x'{digits}'")),
            None if is_scientific(value) => Ok(value.to_owned()),
            None => in_quotes(),
        },
        // Any column of SQLite can hold a text too.
        (Bytes, Dialect::Sqlite) if in_file && digits_of_bytes(value, dialect).is_none() => {
            in_quotes()
        }
        (Float, Dialect::Sqlite) if matches!(value, "Inf" | "-Inf") => {
            Ok(value.replace("Inf", "9e999"))
        }
        // With its kind, or it would be a decimal number on its way.
        (Float, Dialect::Oracle) if in_file => {
            oracle_float(type_name, value).ok_or_else(|| no_number(value))
        }
        (Fixed | Untyped, _) => Err(format!("nobody can write a `{type_name}` here")),
        (Bytes, _) => match digits_of_bytes(value, dialect) {
            Some(digits) => Ok(match dialect {
                Dialect::Postgres => quoted(value, dialect),
                Dialect::Oracle if digits.len() > ORACLE_TEXT => {
                    return Err(format!(
                        "it has {} bytes, and a statement of Oracle can hold only {} of a \
                         `{type_name}`",
                        digits.len() / 2,
                        ORACLE_TEXT / 2
                    ));
                }
                Dialect::Oracle => {
                    format!("hextoraw({})", oracle_text(digits, false, false, in_file))
                }
                Dialect::Mysql | Dialect::Sqlite => format!("x'{digits}'"),
            }),
            None => Err(format!(
                "`{type_name}` holds bytes. Write them as this result shows them, such as `{}`",
                match dialect {
                    Dialect::Postgres => "\\x0aff",
                    Dialect::Mysql => "0x0AFF",
                    Dialect::Sqlite => "X'0AFF'",
                    Dialect::Oracle => "0AFF",
                }
            )),
        },
        // As a number, because MariaDB compares bits with bytes as if they were texts.
        (Bits, _) => match digits_of_bytes(value, dialect) {
            Some(digits) => u64::from_str_radix(digits, 16).ok(),
            None => value.parse().ok(),
        }
        .map(|bits| bits.to_string())
        .ok_or_else(|| {
            "bits are written as this result shows them, such as `0x05`, or as a number".to_owned()
        }),
        (Integer | Decimal | Float, _) if is_integer(value) => Ok(value.to_owned()),
        (Decimal | Float, _) if is_decimal(value) => Ok(value.to_owned()),
        (Integer, Dialect::Sqlite) if is_decimal(value) => Ok(value.to_owned()),
        // As Oracle shows very small and very large numbers.
        (Decimal, Dialect::Oracle) if is_scientific(value) => Ok(value.to_owned()),
        (Float, Dialect::Oracle) if is_scientific(value) => Ok(format!("{value}d")),
        (Float, Dialect::Oracle) if matches!(value, "Nan" | "Inf") => Ok(format!(
            "binary_double_{}",
            if value == "Nan" { "nan" } else { "infinity" }
        )),
        // In quotes, the settings of the session would decide what the point means.
        (Integer | Decimal | Float, Dialect::Oracle) => Err(no_number(value)),
        (Integer | Decimal | Float, _) => in_quotes(),
        (Boolean, _) => match value.to_ascii_lowercase().as_str() {
            "t" | "true" => Ok("true".to_owned()),
            "f" | "false" => Ok("false".to_owned()),
            _ if dialect == Dialect::Oracle => Err("write `true` or `false`".to_owned()),
            _ => in_quotes(),
        },
        (Text, Dialect::Oracle) => Ok(oracle_text(value, false, false, in_file)),
        (National, _) => Ok(oracle_text(value, true, false, in_file)),
        (Large, _) => {
            let national = type_name.to_lowercase().starts_with('n');
            Ok(oracle_text(value, national, true, in_file))
        }
        (Day | Moment, Dialect::Oracle) => oracle_time(class, type_name, value, in_file),
        (Seconds, _) => Ok(format!("to_dsinterval({})", quoted(value, dialect))),
        (Months, _) => Ok(format!("to_yminterval({})", quoted(value, dialect))),
        (Opaque, _) => Ok(format!(
            "json({})",
            oracle_text(value, false, in_file, in_file)
        )),
        (Text | Day | Moment | Plain | AsText, _) => in_quotes(),
    }
}

fn no_number(value: &str) -> String {
    format!("`{}` is no number", shortened(value))
}

/// `1.5f` for a `binary_float`, and `1.5d` for a `binary_double`.
fn oracle_float(type_name: &str, value: &str) -> Option<String> {
    let is_single = type_name.to_ascii_lowercase().starts_with("binary_float");
    let (kind, mark) = if is_single {
        ("float", 'f')
    } else {
        ("double", 'd')
    };
    Some(match value.to_ascii_lowercase().as_str() {
        "nan" => format!("binary_{kind}_nan"),
        "inf" => format!("binary_{kind}_infinity"),
        "-inf" => format!("-binary_{kind}_infinity"),
        _ if is_scientific(value) => format!("{value}{mark}"),
        _ => return None,
    })
}

/// With its form next to it, because the settings of the session decide about any other way.
fn oracle_time(
    class: Class,
    type_name: &str,
    value: &str,
    in_file: bool,
) -> Result<String, String> {
    let wrong = || {
        let example = match class {
            Class::Moment => "2024-01-31 12:30:00 +01:00",
            _ => "2024-01-31 12:30:00",
        };
        Err(format!("write it as `{example}`"))
    };
    // A minus stands for the years before Christ, for which there is no short way to write them.
    let (sign, after) = match value.strip_prefix('-') {
        Some(after) => ("-", after),
        None => ("", value),
    };
    let Some((day, time)) = day_and_time(after).filter(|(day, _)| day.len() == 10) else {
        return wrong();
    };
    let long = |function: &str, clock: &str, form: &str| {
        format!("{function}('{sign}{day} {clock}', 'SYYYY-MM-DD HH24:MI:SS{form}')")
    };
    if type_name.eq_ignore_ascii_case("date") {
        return match (time, colons(time)) {
            ("", _) if !sign.is_empty() => Ok(long("to_date", "00:00:00", "")),
            (_, Some(2)) if !sign.is_empty() && !time.contains('.') => {
                Ok(long("to_date", time, ""))
            }
            _ if !sign.is_empty() => wrong(),
            ("", _) => Ok(format!("date '{day}'")),
            (_, Some(2)) if !time.contains('.') => {
                Ok(format!("to_date('{day} {time}', 'YYYY-MM-DD HH24:MI:SS')"))
            }
            (_, Some(1)) => Ok(format!("to_date('{day} {time}', 'YYYY-MM-DD HH24:MI')")),
            _ => wrong(),
        };
    }
    let (clock, zone) = time.split_once(' ').unwrap_or((time, ""));
    let clock = match (clock, colons(clock)) {
        ("", _) => "00:00:00".to_owned(),
        (_, Some(2)) => clock.to_owned(),
        (_, Some(1)) => format!("{clock}:00"),
        _ => return wrong(),
    };
    if class == Class::Day {
        return if zone.is_empty() && !sign.is_empty() {
            Ok(long("to_timestamp", &clock, ".FF"))
        } else if zone.is_empty() {
            Ok(format!("timestamp '{day} {clock}'"))
        } else {
            wrong()
        };
    }
    let is_zone = |zone: &str| {
        let is_part = |byte: u8| byte.is_ascii_alphanumeric() || b"+-:/_".contains(&byte);
        !zone.is_empty() && zone.bytes().all(is_part)
    };
    // `+01:00`, and maybe the name of the region behind it. In a value that a person has changed the
    // region decides. In a file it can't: once a year it has two moments for the same time.
    let (offset, region) = zone.split_once(' ').unwrap_or((zone, ""));
    if !(is_zone(offset) && (region.is_empty() || is_zone(region))) {
        return wrong();
    }
    if in_file && !region.is_empty() || !sign.is_empty() {
        let moment = long(
            "to_timestamp_tz",
            &format!("{clock} {offset}"),
            ".FF TZH:TZM",
        );
        return Ok(match region {
            "" => moment,
            region => format!("{moment} at time zone '{region}'"),
        });
    }
    let zone = if region.is_empty() { offset } else { region };
    Ok(format!("timestamp '{day} {clock} {zone}'"))
}

fn shortened(value: &str) -> String {
    match value.char_indices().nth(40) {
        Some((end, _)) => format!("{}…", &value[..end]),
        None => value.to_owned(),
    }
}

/// What is certainly wrong with a value, so that nobody has to wait for the database to refuse it.
pub(crate) fn mistake(
    dialect: Dialect,
    class: Class,
    type_name: &str,
    value: &str,
) -> Option<String> {
    match class {
        // SQLite takes any text there, and for Oracle `literal` knows it.
        Class::Integer | Class::Decimal | Class::Float
            if matches!(dialect, Dialect::Postgres | Dialect::Mysql) =>
        {
            let plain = value.trim().replace('_', "").to_ascii_lowercase();
            let is_other = ["0x", "0o", "0b"]
                .iter()
                .any(|start| plain.starts_with(start));
            if !is_other && plain.parse::<f64>().is_err() {
                return Some(format!("`{}` is no number", shortened(value)));
            }
            let is_whole = is_other || !plain.contains(['.', 'e', 'n']);
            (class == Class::Integer && dialect == Dialect::Postgres && !is_whole)
                .then(|| format!("`{}` is no whole number", shortened(value)))
        }
        Class::Boolean if dialect == Dialect::Postgres => {
            let text = value.trim().to_ascii_lowercase();
            // PostgreSQL takes the beginning of a word too.
            let words = ["true", "false", "yes", "no", "on", "off", "1", "0"];
            let is_known = !text.is_empty() && words.iter().any(|word| word.starts_with(&text));
            (!is_known).then(|| format!("`{}` is neither true nor false", shortened(value)))
        }
        // `03/02/2024` is in March or in February, as the session has been told.
        Class::Day if dialect == Dialect::Postgres => {
            let is_sure =
                day_and_time(value).is_some() || matches!(value.trim(), "infinity" | "-infinity");
            (!is_sure).then(|| {
                "write a date as `2024-01-31`, with a time as `2024-01-31 12:30:00`. Any other way \
                 can mean another day"
                    .to_owned()
            })
        }
        Class::Text | Class::National if dialect != Dialect::Sqlite => {
            // `varchar(20)`, `VARCHAR2(20 BYTE)`. With bytes, it could fit even less.
            let (_, rest) = type_name.split_once('(')?;
            let digits = rest.split(|c: char| !c.is_ascii_digit()).next()?;
            let most: usize = digits.parse().ok()?;
            let length = value.chars().count();
            (length > most)
                .then(|| format!("it has {length} characters, and there is room for {most}"))
        }
        _ => None,
    }
}

/// Whether a setting of the session has a say in what this value means, such as its time zone.
pub(crate) fn depends_on_session(
    dialect: Dialect,
    class: Class,
    type_name: &str,
    value: &str,
) -> bool {
    // `+01`, `+01:00`, `-0330` or `Z` at the end of a time.
    let has_zone = || {
        // `2024-1-31` ends with a day and not with a zone.
        let Some((_, time)) = day_and_time(value) else {
            return false;
        };
        let zone = time.rfind(['+', '-']).map(|at| &time[at + 1..]);
        time.ends_with(['Z', 'z'])
            || zone.is_some_and(|zone| {
                let is_digit = |byte: u8| byte.is_ascii_digit() || byte == b':';
                !zone.is_empty() && zone.bytes().all(is_digit)
            })
    };
    match (class, dialect) {
        (Class::Moment, Dialect::Mysql) => !has_zone(),
        (Class::Day, Dialect::Postgres) => type_name.contains("with time zone") && !has_zone(),
        (Class::AsText, Dialect::Postgres) => {
            let name = type_name.trim_end_matches("[]");
            let name = name.split_once('(').map_or(name, |(name, _)| name);
            // Dates in lists and ranges, intervals, amounts of money, names that are looked up, and
            // whatever else an extension brings.
            ![
                "bigint",
                "bit",
                "bit varying",
                "boolean",
                "box",
                "character",
                "character varying",
                "cidr",
                "circle",
                "citext",
                "inet",
                "int4range",
                "int8range",
                "integer",
                "json",
                "jsonb",
                "line",
                "lseg",
                "macaddr",
                "macaddr8",
                "numeric",
                "numrange",
                "path",
                "point",
                "polygon",
                "smallint",
                "text",
                "tsvector",
                "uuid",
                "xml",
            ]
            .contains(&name)
        }
        _ => false,
    }
}

/// A condition that a column still has its old value, and where in it the value begins. `None` when the
/// database can't compare it exactly: the engine has read the row before and has locked it, and goes
/// by that.
pub(crate) fn still(
    dialect: Dialect,
    class: Class,
    type_name: &str,
    column: &str,
    value: Option<&str>,
) -> Option<(String, usize)> {
    let Some(value) = value else {
        let text = format!("{column} is null");
        let end = text.len();
        return Some((text, end));
    };
    if value.len() > LONGEST_CONDITION {
        return None;
    }
    let as_text = |expression: String| {
        (!value.contains('\0')).then(|| {
            let begin = expression.len() + " = ".len();
            (format!("{expression} = {}", quoted(value, dialect)), begin)
        })
    };
    match (class, dialect) {
        (Class::Float, Dialect::Postgres) => as_text(format!("{column}::text")),
        (Class::AsText, Dialect::Postgres) => {
            let is_usual = type_name.ends_with(']')
                || ["json", "jsonb", "money"].contains(&type_name)
                || type_name.starts_with("interval");
            // Some types have a cast that writes another text than the one in results, such as
            // `::1/128` for `::1`.
            as_text(if is_usual {
                format!("{column}::text")
            } else {
                format!("format('%s', {column})")
            })
        }
        (Class::Float | Class::AsText, Dialect::Mysql) => {
            as_text(format!("cast({column} as char)"))
        }
        (Class::Float, Dialect::Sqlite) => as_text(format!("cast({column} as text)")),
        (Class::Float | Class::Opaque | Class::Large | Class::Fixed | Class::Untyped, _) => None,
        _ => {
            let value = literal(dialect, class, type_name, Some(value)).ok()?;
            let begin = column.len() + " = ".len();
            Some((format!("{column} = {value}"), begin))
        }
    }
}

/// Whether two different values of a type never look the same, so that one can find its row.
pub(crate) fn can_be_key(class: Class) -> bool {
    matches!(
        class,
        Class::Integer
            | Class::Decimal
            | Class::Text
            | Class::National
            | Class::Boolean
            | Class::Day
            | Class::Plain
            | Class::Bytes
    )
}

/// Another value that looks the same as this one of a key, as it is written. Only a column of SQLite
/// without an affinity can hold both: the bytes `x'0a'` and the text `X'0A'`.
pub(crate) fn twin(dialect: Dialect, class: Class, value: &str) -> Option<String> {
    let is_untyped = dialect == Dialect::Sqlite && class == Class::Bytes;
    is_untyped.then(|| quoted(value, dialect))
}

/// Whether this value of a key certainly means only one row, whatever the settings were with which
/// it was written.
pub(crate) fn is_sure_key(dialect: Dialect, class: Class, type_name: &str, value: &str) -> bool {
    if value.contains(['\u{fffd}', '\0']) {
        return false;
    }
    // MySQL shows a value that an enum doesn't have as an empty text, which can also be one of its
    // own.
    if dialect == Dialect::Mysql && value.is_empty() && type_name.starts_with("enum") {
        return false;
    }
    match (class, dialect) {
        // Any column can hold any kind of value. Numbers with a fraction are rounded for the eye, and
        // a text can look like bytes.
        (Class::Integer | Class::Decimal, Dialect::Sqlite) => {
            value.parse::<i64>().is_ok()
                || (value.parse::<f64>().is_err() && digits_of_bytes(value, dialect).is_none())
        }
        (Class::Text, Dialect::Sqlite) => digits_of_bytes(value, dialect).is_none(),
        // MySQL has times without a day, which look the same everywhere.
        (Class::Day, Dialect::Postgres) => day_and_time(value).is_some(),
        // SQLite shows bytes with capitals, so `X'0a'` is a text.
        (Class::Bytes, Dialect::Sqlite) => digits_of_bytes(value, dialect)
            .is_some_and(|digits| !digits.contains(|c: char| c.is_ascii_lowercase())),
        (Class::Bytes, _) => digits_of_bytes(value, dialect).is_some(),
        _ => true,
    }
}
