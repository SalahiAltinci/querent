//! Values of a result as they are written in an `insert` of a file. How a value is written stands in
//! `crate::literal`, for all statements. This only says which kind of value a column has.
//!
//! A file with statements can run in any session, so a value never leans on a setting. Only MySQL
//! has no way to write a moment with its zone that all of its versions understand, so such a file
//! has to set `time_zone` and `sql_mode` first.

use super::{Field, Given, Reading, Shape};
use crate::{
    Dialect,
    literal::{Class, literal_in_file},
};

impl Field {
    /// `value` as `querent export` writes it into other files. `None` is NULL.
    pub fn literal(&self, value: Option<&str>) -> Result<String, String> {
        let write = |value| literal_in_file(self.dialect, self.class(), &self.type_name, value);
        let Some(value) = value else {
            return write(None);
        };
        match (&self.shape, self.dialect) {
            // Writes times in one form. For MySQL, it changes the largest `float`, see `float`.
            (Shape::Moment { .. }, Dialect::Oracle) | (Shape::Float { .. }, Dialect::Mysql) => {
                let fitted = self.fit(Given::Text(value), &Reading::default());
                let fitted = fitted.map_err(|misfit| misfit.text)?;
                write(fitted.text.as_deref())
            }
            (Shape::Moment { has_zone: true, .. }, Dialect::Mysql) => {
                write(Some(value.trim_end_matches("+00:00")))
            }
            // In other files these digits have a mark.
            (Shape::Bytes { .. }, Dialect::Oracle) => write(Some(value.trim_start_matches("0x"))),
            _ => write(Some(value)),
        }
    }

    fn class(&self) -> Class {
        let name = || self.type_name.to_ascii_lowercase();
        match (&self.shape, self.dialect) {
            (Shape::Integer { .. } | Shape::Year, _) => Class::Integer,
            (Shape::Decimal { .. } | Shape::SqliteNumber(_), _) => Class::Decimal,
            (Shape::Float { .. }, _) => Class::Float,
            (Shape::Text { .. }, Dialect::Oracle) => match name() {
                name if name.ends_with("clob") => Class::Large,
                name if name.starts_with('n') => Class::National,
                _ => Class::Text,
            },
            (Shape::Text { .. } | Shape::Words { .. }, _) => Class::Text,
            (Shape::Boolean, _) => Class::Boolean,
            (Shape::Moment { has_zone: true, .. }, _) => Class::Moment,
            (Shape::Date | Shape::Time { .. } | Shape::Moment { .. }, _) => Class::Day,
            (Shape::Bytes { .. }, _) => Class::Bytes,
            (Shape::Bits(_), Dialect::Mysql) => Class::Bits,
            (Shape::Json, Dialect::Oracle) => Class::Opaque,
            (Shape::Any, Dialect::Oracle) if name().starts_with("interval day") => Class::Seconds,
            (Shape::Any, Dialect::Oracle) => Class::Months,
            (Shape::Any | Shape::Loose, Dialect::Sqlite) => Class::Untyped,
            (
                Shape::Bits(_)
                | Shape::Json
                | Shape::Money
                | Shape::Moments { .. }
                | Shape::Any
                | Shape::Loose,
                _,
            ) => Class::AsText,
        }
    }
}

#[cfg(test)]
mod tests {
    use querent_core::catalog::Catalog;

    use super::*;

    #[test]
    fn a_value_means_the_same_in_every_session() {
        for (dialect, type_name, value, expected) in [
            (Dialect::Postgres, "integer", "-5", "-5"),
            (Dialect::Postgres, "numeric", "NaN", "'NaN'"),
            (Dialect::Postgres, "text", "it's \\", "E'it''s \\\\'"),
            (Dialect::Postgres, "text", "5", "'5'"),
            (Dialect::Postgres, "bytea", "\\x0aff", "E'\\\\x0aff'"),
            (Dialect::Postgres, "boolean", "t", "true"),
            (Dialect::Mysql, "text", "a\\'", "'a\\\\'''"),
            (Dialect::Mysql, "text", "a\r\n", "'a\\r\\n'"),
            (
                Dialect::Oracle,
                "VARCHAR2(9)",
                "a\nb",
                "'a' || chr(10) || 'b'",
            ),
            (Dialect::Sqlite, "text", "a\nb", "'a\nb'"),
            (
                Dialect::Mysql,
                "timestamp(6)",
                "2024-01-01 00:00:00.5+00:00",
                "'2024-01-01 00:00:00.5'",
            ),
            (Dialect::Mysql, "blob", "0x0AFF", "x'0AFF'"),
            (Dialect::Mysql, "bit(9)", "0x0155", "341"),
            (
                Dialect::Mysql,
                "float",
                "3.4028235e38",
                "'3.4028234663852886e38'",
            ),
            (Dialect::Sqlite, "blob", "X'0AFF'", "x'0AFF'"),
            (Dialect::Sqlite, "blob", "text", "'text'"),
            (Dialect::Sqlite, "text", "X'0AFF'", "'X''0AFF'''"),
            (Dialect::Sqlite, "", "5", "5"),
            (Dialect::Sqlite, "", "05x", "'05x'"),
            (Dialect::Sqlite, "integer", "abc", "'abc'"),
            (
                Dialect::Oracle,
                "DATE",
                "2024-01-31 12:00:00",
                "to_date('2024-01-31 12:00:00', 'YYYY-MM-DD HH24:MI:SS')",
            ),
            (
                Dialect::Oracle,
                "TIMESTAMP(6) WITH TIME ZONE",
                "2024-01-31 12:00:00.500000 +05:30",
                "timestamp '2024-01-31 12:00:00.5 +05:30'",
            ),
            (
                Dialect::Oracle,
                "TIMESTAMP(6) WITH TIME ZONE",
                "2024-10-27 02:30:00.000000 +02:00 EUROPE/BERLIN",
                "to_timestamp_tz('2024-10-27 02:30:00 +02:00', 'SYYYY-MM-DD HH24:MI:SS.FF TZH:TZM') \
                 at time zone 'EUROPE/BERLIN'",
            ),
            (
                Dialect::Oracle,
                "DATE",
                "-0044-03-15 00:00:00",
                "to_date('-0044-03-15 00:00:00', 'SYYYY-MM-DD HH24:MI:SS')",
            ),
            (Dialect::Oracle, "NUMBER", "1E-100", "1E-100"),
            (
                Dialect::Oracle,
                "NVARCHAR2(9)",
                "ü\nü",
                "n'ü' || chr(10) || n'ü'",
            ),
            (Dialect::Oracle, "BINARY_FLOAT", "0.1", "0.1f"),
            (Dialect::Oracle, "BINARY_DOUBLE", "1e308", "1e308d"),
            (
                Dialect::Oracle,
                "BINARY_FLOAT",
                "-Inf",
                "-binary_float_infinity",
            ),
            (Dialect::Oracle, "RAW(5)", "0x0A", "hextoraw('0A')"),
            (
                Dialect::Oracle,
                "TIMESTAMP(6) WITH TIME ZONE",
                "2024-10-27 02:30:00 +01:00 EUROPE/BERLIN",
                "to_timestamp_tz('2024-10-27 02:30:00 +01:00', 'SYYYY-MM-DD HH24:MI:SS.FF TZH:TZM') at time zone 'EUROPE/BERLIN'",
            ),
            (
                Dialect::Oracle,
                "BINARY_DOUBLE",
                "-inf",
                "-binary_double_infinity",
            ),
            (Dialect::Sqlite, "real", "-Inf", "-9e999"),
            (Dialect::Oracle, "NVARCHAR2(5)", "ü", "n'ü'"),
            (Dialect::Oracle, "CLOB", "x", "to_clob('x')"),
            (Dialect::Oracle, "CLOB", "", "empty_clob()"),
            (Dialect::Oracle, "NCLOB", "", "empty_clob()"),
            (Dialect::Oracle, "BLOB", "0x", "empty_blob()"),
            (Dialect::Oracle, "VARCHAR2(9)", "", "null"),
            (Dialect::Oracle, "RAW(5)", "0x", "null"),
            (Dialect::Oracle, "JSON", "[1]", "json(to_clob('[1]'))"),
            (
                Dialect::Oracle,
                "INTERVAL DAY(2) TO SECOND(6)",
                "+01 00:00:00",
                "to_dsinterval('+01 00:00:00')",
            ),
        ] {
            let field = Field::new(&Catalog::default(), dialect, type_name).unwrap();
            assert_eq!(
                field.literal(Some(value)).as_deref(),
                Ok(expected),
                "{type_name}"
            );
            assert_eq!(field.literal(None).as_deref(), Ok("null"));
        }
        let clob = Field::new(&Catalog::default(), Dialect::Oracle, "CLOB").unwrap();
        let long = clob.literal(Some(&"ü".repeat(2001))).unwrap();
        assert_eq!(long.matches("to_clob(").count(), 3);
        let blob = Field::new(&Catalog::default(), Dialect::Oracle, "BLOB").unwrap();
        assert!(
            blob.literal(Some(&format!("0x{}", "0A".repeat(2001))))
                .is_err()
        );
    }
}
