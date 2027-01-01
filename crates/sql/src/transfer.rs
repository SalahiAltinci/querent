//! Names of tables and columns for export and import, as somebody types them in a shell.

use querent_core::{
    LoadColumn, LoadTarget,
    catalog::{Catalog, Relation},
};

use crate::{Dialect, parse::closest};

/// `columns` are the names and types as the catalog has them.
pub fn load_target<'a>(
    schema: &str,
    relation: &str,
    columns: impl Iterator<Item = (&'a str, &'a str)>,
    dialect: Dialect,
) -> LoadTarget {
    LoadTarget {
        table: written_table(schema, relation, dialect),
        schema: schema.to_owned(),
        name: relation.to_owned(),
        columns: columns
            .map(|(name, type_name)| LoadColumn {
                name: name.to_owned(),
                written: dialect.written(name),
                type_name: type_name.to_owned(),
            })
            .collect(),
    }
}

/// A table with its schema, if it has one, as it is written in a statement.
pub fn written_table(schema: &str, relation: &str, dialect: Dialect) -> String {
    let relation = dialect.written(relation);
    match schema {
        "" => relation,
        schema => format!("{}.{relation}", dialect.written(schema)),
    }
}

/// A name as it is written in a statement.
pub fn written_name(name: &str, dialect: Dialect) -> String {
    dialect.written(name)
}

/// Whether this can only be the name of a table: it is one word, or doesn't begin like anything
/// that reads.
pub fn is_table_name(text: &str) -> bool {
    let text = text.trim();
    let starts = [
        "select", "with", "values", "table", "show", "explain", "describe", "desc", "pragma",
    ];
    let first: String = text
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_lowercase();
    let rest = &text[first.len()..];
    let is_statement = starts.contains(&first.as_str())
        && !rest.is_empty()
        && !rest.starts_with(|c: char| c == '.' || c == '_' || c == '$' || c.is_alphanumeric());
    !text.is_empty()
        && !is_statement
        && !text.starts_with(['(', '/', '-'])
        && !text.contains([';', '\n'])
}

/// A part of a path, and whether it stood in quotes.
type Part = (String, bool);

/// Takes `shop."Order Lines"` apart. A blank or a dot counts as a part of a name only in quotes.
fn path(text: &str, dialect: Dialect) -> Option<Vec<Part>> {
    let mark = dialect.quote_mark();
    let mut parts = Vec::new();
    let mut rest = text.trim();
    loop {
        let (part, behind) = if let Some(inside) = rest.strip_prefix(mark) {
            let mut name = String::new();
            let mut chars = inside.char_indices().peekable();
            let end = loop {
                match chars.next()? {
                    (_, char) if char == mark => {
                        if chars.next_if(|(_, next)| *next == mark).is_none() {
                            break chars.peek().map_or(inside.len(), |(at, _)| *at);
                        }
                        name.push(mark);
                    }
                    (_, char) => name.push(char),
                }
            };
            ((name, true), &inside[end..])
        } else {
            let end = rest.find('.').unwrap_or(rest.len());
            let name = &rest[..end];
            if name.contains(|c: char| c.is_whitespace() || c == mark) {
                return None;
            }
            ((name.to_owned(), false), &rest[end..])
        };
        if part.0.is_empty() {
            return None;
        }
        parts.push(part);
        match behind.strip_prefix('.') {
            Some(behind) => rest = behind,
            None if behind.is_empty() => return Some(parts),
            None => return None,
        }
    }
}

/// The schema and name of a table that isn't there yet. The schema is empty when nobody has named
/// one.
pub fn new_table(text: &str, dialect: Dialect) -> Option<(String, String)> {
    let text = text.trim();
    let fold = |(name, is_quoted): Part| match dialect {
        Dialect::Mysql | Dialect::Sqlite => name,
        _ => dialect.key(&name, is_quoted),
    };
    let mut path = path(text, dialect)
        .unwrap_or_else(|| vec![(text.to_owned(), true)])
        .into_iter();
    let found = match (path.next(), path.next(), path.next()) {
        (Some(name), None, _) => (String::new(), fold(name)),
        (Some(schema), Some(name), None) => (fold(schema), fold(name)),
        _ => return None,
    };
    (!found.1.is_empty()).then_some(found)
}

/// How a new column gets its name from a file: as it is, but Oracle keeps names in capitals that
/// were written without quotes.
pub fn new_column(name: &str, dialect: Dialect) -> String {
    let is_plain = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if dialect == Dialect::Oracle && is_plain {
        name.to_ascii_uppercase()
    } else {
        name.to_owned()
    }
}

/// `columns` are names and types.
pub fn create_table(
    schema: &str,
    relation: &str,
    columns: &[(String, String)],
    dialect: Dialect,
) -> String {
    let lines: Vec<String> = columns
        .iter()
        .map(|(name, type_name)| format!("  {} {type_name}", dialect.written(name)))
        .collect();
    // Otherwise the server can have one that lacks most letters.
    let end = match dialect {
        Dialect::Mysql => ") default character set utf8mb4",
        _ => ")",
    };
    format!(
        "create table {} (\n{}\n{end}",
        written_table(schema, relation, dialect),
        lines.join(",\n")
    )
}

/// By the rules of the database for a name in a statement. Never by a guess: MySQL compares by a
/// setting of the server, so there only the same letters count.
fn is_meant(part: &Part, name: &str, dialect: Dialect) -> bool {
    match dialect {
        Dialect::Mysql => part.0 == name,
        // Letters outside of ASCII are never folded there.
        Dialect::Sqlite => part.0.eq_ignore_ascii_case(name),
        _ => dialect.key(&part.0, part.1) == name,
    }
}

/// The name that somebody has probably meant who has typed another one.
pub fn likely_name<'n>(typed: &str, names: impl Iterator<Item = &'n str>) -> Option<&'n str> {
    closest(typed, names)
}

/// Finds a table or view by what somebody has typed: a name as in a statement, or exactly the name
/// that it has. The error says what it could have been.
pub fn find_table<'c>(
    catalog: &'c Catalog,
    text: &str,
    dialect: Dialect,
) -> Result<(&'c str, &'c Relation), String> {
    let text = text.trim();
    let path = path(text, dialect).unwrap_or_default();
    let (schema, name) = match &path[..] {
        [name] => (None, Some(name)),
        [schema, name] => (Some(schema), Some(name)),
        _ => (None, None),
    };
    let searched = || {
        let names = catalog.default_schemas.iter();
        names.filter_map(|name| catalog.schemas.iter().find(|schema| schema.name == *name))
    };
    let mut found: Vec<(&str, &Relation)> = Vec::new();
    let mut add = |schema: &'c str, relation: &'c Relation| {
        let is_there =
            |(other, known): &(&str, &Relation)| (*other, &known.name) == (schema, &relation.name);
        if !found.iter().any(is_there) {
            found.push((schema, relation));
        }
    };
    if let (Some(schema), Some(name)) = (schema, name) {
        for schema in catalog
            .schemas
            .iter()
            .filter(|found| is_meant(schema, &found.name, dialect))
        {
            let mut same = schema.relations.iter();
            if let Some(relation) = same.find(|found| is_meant(name, &found.name, dialect)) {
                add(&schema.name, relation);
            }
        }
    } else if let Some(name) = name {
        // The first schema that has one wins, as in a statement.
        let first = searched().find_map(|schema| {
            let mut same = schema.relations.iter();
            let relation = same.find(|found| is_meant(name, &found.name, dialect))?;
            Some((schema, relation))
        });
        if let Some((schema, relation)) = first {
            add(&schema.name, relation);
        }
    }
    let exact = searched().find_map(|schema| {
        let mut same = schema.relations.iter();
        Some((schema, same.find(|found| found.name == text)?))
    });
    if let Some((schema, relation)) = exact {
        add(&schema.name, relation);
    }
    let written = |(schema, relation): &(&str, &Relation)| {
        format!("`{}`", written_table(schema, &relation.name, dialect))
    };
    match &found[..] {
        [one] => return Ok(*one),
        [] => {}
        several => {
            let names: Vec<String> = several.iter().map(written).collect();
            return Err(format!(
                "`{text}` can mean more than one table: {}",
                names.join(" or ")
            ));
        }
    }
    let wanted = name.map_or(text, |name| &name.0).to_lowercase();
    let mut alike: Vec<String> = catalog
        .schemas
        .iter()
        .flat_map(|schema| schema.relations.iter().map(|found| (&*schema.name, found)))
        .filter(|(_, relation)| relation.name.to_lowercase() == wanted)
        .map(|found| written(&found))
        .collect();
    alike.truncate(3);
    let hint = match alike.is_empty() {
        true => {
            let own = catalog.schemas.iter().filter(|schema| !schema.system);
            let known = own.flat_map(|schema| {
                let relations = schema.relations.iter();
                relations.map(|found| (&*schema.name, found))
            });
            let names = known.clone().map(|(_, found)| &*found.name);
            likely_name(&wanted, names)
                .and_then(|name| known.clone().find(|(_, found)| found.name == name))
                .map_or(String::new(), |found| {
                    format!(". Did you mean {}?", written(&found))
                })
        }
        false => format!(". There is {}", alike.join(" and ")),
    };
    Err(format!("there is no table or view `{text}`{hint}"))
}

#[cfg(test)]
mod tests {
    use querent_core::catalog::Schema;

    use super::*;

    fn catalog() -> Catalog {
        let schema = |name: &str, relations: &[&str]| Schema {
            name: name.to_owned(),
            relations: relations
                .iter()
                .map(|name| Relation {
                    name: (*name).to_owned(),
                    ..Relation::default()
                })
                .collect(),
            ..Schema::default()
        };
        Catalog {
            default_schemas: vec!["shop".to_owned(), "public".to_owned()],
            schemas: vec![
                schema("public", &["orders", "Mixed", "mixed", "ORDERS"]),
                schema("shop", &["orders", "Order Lines", "a.b", "X"]),
                schema("other", &["hidden"]),
            ],
            ..Catalog::default()
        }
    }

    #[test]
    fn a_table_is_found_by_the_rules_of_the_database_and_never_by_a_guess() {
        let catalog = catalog();
        let find = |text: &str, dialect| {
            find_table(&catalog, text, dialect)
                .map(|(schema, relation)| format!("{schema}/{}", relation.name))
        };
        for (text, dialect, expected) in [
            ("orders", Dialect::Postgres, "shop/orders"),
            ("public.Orders", Dialect::Postgres, "public/orders"),
            ("public.\"Mixed\"", Dialect::Postgres, "public/Mixed"),
            ("Order Lines", Dialect::Postgres, "shop/Order Lines"),
            (
                "shop.\"Order Lines\"",
                Dialect::Postgres,
                "shop/Order Lines",
            ),
            ("\"a.b\"", Dialect::Postgres, "shop/a.b"),
            ("shop.`a.b`", Dialect::Mysql, "shop/a.b"),
            ("orders", Dialect::Oracle, "shop/orders"),
            ("x", Dialect::Sqlite, "shop/X"),
            ("other.hidden", Dialect::Mysql, "other/hidden"),
        ] {
            let found = if text == "orders" && dialect == Dialect::Oracle {
                // `ORDERS` by the rules, `orders` by its letters.
                assert!(find(text, dialect).unwrap_err().contains("more than one"));
                continue;
            } else {
                find(text, dialect)
            };
            assert_eq!(found.as_deref(), Ok(expected), "{text}");
        }
        let error = find("Mixed", Dialect::Postgres).unwrap_err();
        assert!(error.contains("more than one"), "{error}");
        let error = find("x", Dialect::Mysql).unwrap_err();
        assert!(error.ends_with("There is `shop.X`"), "{error}");
        let error = find("hidden", Dialect::Postgres).unwrap_err();
        assert!(error.ends_with("There is `other.hidden`"), "{error}");
        let error = find("hiden", Dialect::Postgres).unwrap_err();
        assert!(error.ends_with(". Did you mean `other.hidden`?"), "{error}");
        let error = find("nothing", Dialect::Postgres).unwrap_err();
        assert_eq!(error, "there is no table or view `nothing`");
        assert!(find("\"unfinished", Dialect::Postgres).is_err());
    }

    #[test]
    fn a_new_table_gets_the_name_that_a_statement_would_give_it() {
        for (text, dialect, schema, name) in [
            ("Orders", Dialect::Postgres, "", "orders"),
            ("shop.\"Orders\"", Dialect::Postgres, "shop", "Orders"),
            ("Order Lines", Dialect::Postgres, "", "Order Lines"),
            ("orders", Dialect::Oracle, "", "ORDERS"),
            ("Orders", Dialect::Mysql, "", "Orders"),
        ] {
            let found = new_table(text, dialect);
            assert_eq!(found, Some((schema.to_owned(), name.to_owned())));
        }
        assert_eq!(new_table("a.b.c", Dialect::Postgres), None);
        let columns = ["id", "First Name", "order"]
            .map(|name| (new_column(name, Dialect::Oracle), "date".to_owned()));
        assert_eq!(
            create_table("", "T", &columns, Dialect::Oracle),
            "create table T (\n  ID date,\n  \"First Name\" date,\n  \"ORDER\" date\n)"
        );
    }

    #[test]
    fn a_name_is_told_from_a_statement() {
        for name in [
            "orders",
            "shop.orders",
            "Order Lines",
            "select",
            "\"a b\"",
            "tables",
            "show_x",
        ] {
            assert!(is_table_name(name), "{name}");
        }
        for statement in [
            "select 1",
            "SELECT*from t",
            "with x as (select 1) select * from x",
            "(select 1)",
            "-- x\nselect 1",
            "/* x */ select 1",
            "table orders",
            "values (1)",
        ] {
            assert!(!is_table_name(statement), "{statement}");
        }
    }
}
