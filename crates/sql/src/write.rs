//! Writes small statements: to read a whole table, and to insert rows that somebody copies.

use std::collections::{HashMap, HashSet};

use querent_core::{Column, ColumnSource, ValueKind};

use crate::{
    Dialect,
    parse::{From, parse},
    token::Lexer,
};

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
    /// `None` when the rows don't belong to one table, see [`single_table`].
    pub fn new(columns: &'a [Column], statement: &str, dialect: Dialect) -> Option<Self> {
        let table = single_table(columns, statement, dialect)?;
        let sources = columns.iter().flat_map(|column| &column.source);
        let names: Vec<_> = sources
            .map(|source| dialect.written(&source.column))
            .collect();
        let start = format!(
            "insert into {} ({}) values (",
            qualified(&table.schema, &table.relation, dialect),
            names.join(", ")
        );
        Some(Self {
            columns,
            dialect,
            start,
        })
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

/// The table of which each row of a result is one row, or a part of it. The database only tells
/// which table a column is from. In a join of a table with itself, `a.id` and `b.name` are from the
/// same one but not of the same row, so the statement has to name the table exactly once.
pub fn single_table<'c>(
    columns: &'c [Column],
    statement: &str,
    dialect: Dialect,
) -> Option<&'c ColumnSource> {
    let first = columns.first()?.source.as_ref()?;
    let mut names = HashSet::new();
    let is_same = columns.iter().all(|column| {
        column.source.as_ref().is_some_and(|other| {
            (&other.schema, &other.relation) == (&first.schema, &first.relation)
                && names.insert(&other.column)
        })
    });
    if !is_same {
        return None;
    }
    let mut lexer = Lexer::new(statement, 0, dialect);
    let tokens = std::iter::from_fn(|| lexer.next()).filter(|token| !token.is_comment());
    let parsed = parse(statement, tokens.collect(), dialect);
    if parsed.confused {
        return None;
    }
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for source in parsed.scopes.iter().flat_map(|scope| &scope.sources) {
        if let From::Relation(path) = &source.from
            && let Some(name) = path.last()
        {
            *uses.entry(&name.key).or_default() += 1;
        }
    }
    // A common table expression can hold the table and be joined with itself.
    let ctes = parsed.scopes.iter().flat_map(|scope| &scope.ctes);
    let once = |name: &str| uses.get(name).copied().unwrap_or_default() <= 1;
    let is_single = uses.get(&*dialect.catalog_key(&first.relation)) == Some(&1)
        && ctes.into_iter().all(|cte| once(&cte.name.key));
    is_single.then_some(first)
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
        let insert = Insert::new(columns, "select * from orders", dialect).unwrap();
        insert.write(&mut text, row.iter().copied());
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
    fn only_rows_of_one_table_can_be_inserted() {
        let id = column("id", ValueKind::Number, Some(("orders", "id")));
        let name = column("name", ValueKind::Text, Some(("orders", "name")));
        let found = |columns: &[Column], statement: &str| {
            single_table(columns, statement, Dialect::Postgres).is_some()
        };
        let both = [id.clone(), name];
        for statement in [
            "select id, name from orders",
            "select o.id, o.name from shop.\"orders\" o join customers c on c.id = o.id",
            "select id, name from (select * from orders where id > 1) x",
            "with x as (select * from orders) select id, name from x",
        ] {
            assert!(found(&both, statement), "{statement}");
        }
        for statement in [
            "select a.id, b.name from orders a join orders b on a.id = b.id",
            "select a.id, b.name from orders a, (select * from shop.orders) b",
            "with x as (select * from orders) select a.id, b.name from x a join x b on true",
            "select a.id, b.name from orders a join other.orders b on true",
            "select a.id b.name from from",
            "select 1",
        ] {
            assert!(!found(&both, statement), "{statement}");
        }
        let orders = "select * from orders";
        assert!(!found(&[id.clone(), id.clone()], orders));
        for other in [None, Some(("customers", "name"))] {
            assert!(!found(
                &[id.clone(), column("b", ValueKind::Number, other)],
                orders
            ));
        }
        assert!(!found(&[], orders));
    }
}
