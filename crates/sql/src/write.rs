//! Writes small statements: to read a whole table, and to insert rows that somebody copies.

use querent_core::{Column, ColumnSource, ValueKind};

use crate::Dialect;

/// A statement that reads all of a table or view.
pub fn select_all(schema: &str, relation: &str, dialect: Dialect) -> String {
    format!("select * from {}", qualified(schema, relation, dialect))
}

fn qualified(schema: &str, relation: &str, dialect: Dialect) -> String {
    let relation = dialect.written(relation);
    match schema {
        // Some databases have no schemas.
        "" => relation,
        schema => format!("{}.{relation}", dialect.written(schema)),
    }
}

/// Writes one `insert` for each row of a result.
pub struct Insert<'a> {
    columns: &'a [Column],
    dialect: Dialect,
    start: String,
}

impl<'a> Insert<'a> {
    /// The names are those of the table when all columns come from the same one. Otherwise nobody
    /// knows where the rows should go, and the table is called `my_table`.
    pub fn new(columns: &'a [Column], dialect: Dialect) -> Self {
        let table = single_table(columns);
        let name = table.map_or("my_table".to_owned(), |table| {
            qualified(&table.schema, &table.relation, dialect)
        });
        let names: Vec<String> = columns
            .iter()
            .map(|column| match &column.source {
                Some(source) if table.is_some() => dialect.written(&source.column),
                _ => dialect.written(&column.name),
            })
            .collect();
        let start = format!("insert into {name} ({}) values (", names.join(", "));
        Self {
            columns,
            dialect,
            start,
        }
    }

    /// Adds a line with the statement for a row. `None` is NULL.
    pub fn write<'r>(&self, text: &mut String, row: impl IntoIterator<Item = Option<&'r str>>) {
        text.push_str(&self.start);
        for (index, (value, column)) in row.into_iter().zip(self.columns).enumerate() {
            if index > 0 {
                text.push_str(", ");
            }
            match value {
                None => text.push_str("null"),
                Some(value) => literal(text, value, column.kind, self.dialect),
            }
        }
        text.push_str(");\n");
    }
}

fn single_table(columns: &[Column]) -> Option<&ColumnSource> {
    let first = columns.first()?.source.as_ref()?;
    let is_same = |column: &Column| {
        let source = column.source.as_ref();
        source.is_some_and(|other| {
            (&other.schema, &other.relation) == (&first.schema, &first.relation)
        })
    };
    columns.iter().all(is_same).then_some(first)
}

fn literal(text: &mut String, value: &str, kind: ValueKind, dialect: Dialect) {
    match (kind, value) {
        (ValueKind::Number, _) if is_number(value) => text.push_str(value),
        (ValueKind::Boolean, "t" | "true") => text.push_str("true"),
        (ValueKind::Boolean, "f" | "false") => text.push_str("false"),
        _ => {
            text.push('\'');
            for char in value.chars() {
                if char == '\'' || (char == '\\' && dialect == Dialect::Mysql) {
                    text.push(char);
                }
                text.push(char);
            }
            text.push('\'');
        }
    }
}

/// Not `NaN` or `Infinity`, which need quotes, and not an amount with its currency.
fn is_number(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    digits.starts_with(|c: char| c.is_ascii_digit()) && value.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, kind: ValueKind, source: Option<(&str, &str)>) -> Column {
        Column {
            name: name.to_owned(),
            type_name: String::new(),
            kind,
            source: source.map(|(relation, column)| ColumnSource {
                schema: "shop".to_owned(),
                relation: relation.to_owned(),
                column: column.to_owned(),
            }),
        }
    }

    fn insert(columns: &[Column], row: &[Option<&str>], dialect: Dialect) -> String {
        let mut text = String::new();
        Insert::new(columns, dialect).write(&mut text, row.iter().copied());
        text
    }

    #[test]
    fn names_are_quoted_where_the_database_needs_it() {
        let postgres = select_all("shop", "Order Lines", Dialect::Postgres);
        assert_eq!(postgres, "select * from shop.\"Order Lines\"");
        assert_eq!(
            select_all("", "group", Dialect::Mysql),
            "select * from `group`"
        );
    }

    #[test]
    fn an_insert_goes_to_the_table_that_the_columns_come_from() {
        let columns = [
            column("number", ValueKind::Number, Some(("orders", "id"))),
            column("x", ValueKind::Text, Some(("orders", "order"))),
            column("ok", ValueKind::Boolean, Some(("orders", "ok"))),
        ];
        assert_eq!(
            insert(
                &columns,
                &[Some("-1.50"), Some("it's \\"), Some("t")],
                Dialect::Postgres
            ),
            "insert into shop.orders (id, \"order\", ok) values (-1.50, 'it''s \\', true);\n"
        );
        assert_eq!(
            insert(&columns, &[Some("NaN"), None, Some("f")], Dialect::Postgres),
            "insert into shop.orders (id, \"order\", ok) values ('NaN', null, false);\n"
        );
        assert_eq!(
            insert(&columns[1..2], &[Some("'\\")], Dialect::Mysql),
            "insert into shop.orders (`order`) values ('''\\\\');\n"
        );
    }

    #[test]
    fn columns_of_several_tables_keep_the_names_of_the_result() {
        for other in [None, Some(("customers", "name"))] {
            let columns = [
                column("a", ValueKind::Number, Some(("orders", "id"))),
                column("b", ValueKind::Number, other),
            ];
            assert_eq!(
                insert(&columns, &[Some("1"), Some("$5.00")], Dialect::Postgres),
                "insert into my_table (a, b) values (1, '$5.00');\n"
            );
        }
    }
}
