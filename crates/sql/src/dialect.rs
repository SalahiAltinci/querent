//! What differs between the databases in how names are written and compared.

use querent_core::DatabaseKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dialect {
    Postgres,
    Oracle,
    Mysql,
    Sqlite,
}

impl Dialect {
    /// `None` for a database that doesn't speak SQL.
    pub fn of(kind: DatabaseKind) -> Option<Self> {
        match kind {
            // The demo database imitates PostgreSQL.
            DatabaseKind::Postgres | DatabaseKind::Demo => Some(Self::Postgres),
            DatabaseKind::Oracle => Some(Self::Oracle),
            DatabaseKind::Mysql => Some(Self::Mysql),
            DatabaseKind::Sqlite => Some(Self::Sqlite),
            DatabaseKind::Redis => None,
        }
    }

    /// The form in which a name from a statement is compared.
    pub(crate) fn key(self, name: &str, quoted: bool) -> String {
        match self {
            Self::Postgres if quoted => name.to_owned(),
            Self::Oracle if quoted => name.to_owned(),
            // `ß` stays, because one letter never becomes two.
            Self::Oracle => name
                .chars()
                .map(|char| {
                    let mut upper = char.to_uppercase();
                    match (upper.next(), upper.next()) {
                        (Some(upper), None) => upper,
                        _ => char,
                    }
                })
                .collect(),
            // Only the letters of ASCII, as PostgreSQL does it with UTF-8. In SQLite, `É` and `é`
            // are two names, also with quotes.
            Self::Postgres | Self::Sqlite => name.to_ascii_lowercase(),
            // For tables this isn't enough, see `Index::pick`.
            Self::Mysql => name.to_lowercase(),
        }
    }

    /// The same for a name from the catalog.
    pub(crate) fn catalog_key(self, name: &str) -> String {
        self.key(name, true)
    }

    /// Whether `Orders` and `orders` in the catalog are two tables. `None` when that depends on the
    /// server.
    pub(crate) fn is_exact(self) -> Option<bool> {
        match self {
            Self::Postgres | Self::Oracle => Some(true),
            Self::Sqlite => Some(false),
            Self::Mysql => None,
        }
    }

    pub(crate) fn quote_mark(self) -> char {
        match self {
            Self::Mysql => '`',
            _ => '"',
        }
    }

    pub(crate) fn needs_quotes(self, name: &str) -> bool {
        let plain = |first: fn(char) -> bool, rest: fn(char) -> bool| {
            name.starts_with(first) && name.chars().all(|c| first(c) || rest(c))
        };
        let plain = match self {
            Self::Postgres => plain(
                |c| c.is_ascii_lowercase() || c == '_',
                |c| c.is_ascii_digit() || c == '$',
            ),
            Self::Oracle => plain(
                |c| c.is_ascii_uppercase(),
                |c| c.is_ascii_digit() || matches!(c, '_' | '$' | '#'),
            ),
            Self::Mysql | Self::Sqlite => plain(
                |c| c.is_ascii_alphabetic() || c == '_',
                |c| c.is_ascii_digit() || c == '$',
            ),
        };
        !plain || self.is_reserved(&name.to_ascii_lowercase())
    }

    pub(crate) fn quoted(self, name: &str) -> String {
        let mark = self.quote_mark();
        let doubled = format!("{mark}{mark}");
        format!("{mark}{}{mark}", name.replace(mark, &doubled))
    }

    /// As it has to be written in a statement.
    pub(crate) fn written(self, name: &str) -> String {
        if self.needs_quotes(name) {
            self.quoted(name)
        } else {
            name.to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_get_quotes_only_when_they_need_them() {
        for (dialect, name, expected) in [
            (Dialect::Postgres, "orders", "orders"),
            (Dialect::Postgres, "Orders", "\"Orders\""),
            (Dialect::Postgres, "order", "\"order\""),
            (Dialect::Postgres, "2024", "\"2024\""),
            (Dialect::Postgres, "a\"b", "\"a\"\"b\""),
            (Dialect::Postgres, "größe", "\"größe\""),
            (Dialect::Postgres, "", "\"\""),
            (Dialect::Oracle, "ORDERS", "ORDERS"),
            (Dialect::Oracle, "orders", "\"orders\""),
            (Dialect::Oracle, "SIZE", "\"SIZE\""),
            (Dialect::Mysql, "Orders", "Orders"),
            (Dialect::Mysql, "rank", "`rank`"),
            (Dialect::Mysql, "a b", "`a b`"),
            (Dialect::Sqlite, "group", "\"group\""),
        ] {
            assert_eq!(dialect.written(name), expected);
        }
    }
}
