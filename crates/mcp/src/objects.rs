//! Finds objects in a catalog and writes them down in few words.

use querent_core::catalog::{
    ArgumentMode, Catalog, ObjectKind, ObjectPath, Relation, RelationColumn, RelationKind, Routine,
    RoutineKind, Schema, Type, TypeKind,
};

use crate::output::{MAX_DATA, json, json_line, shorten};

/// Of a comment in a list.
const MAX_COMMENT: usize = 200;
/// Of the comment of a column, which can say that a price is in cents.
const MAX_COLUMN_COMMENT: usize = 80;

/// Any object of a schema.
#[derive(Clone, Copy)]
enum Object<'a> {
    Relation(&'a Relation),
    Routine(&'a Routine),
    Type(&'a Type),
    Sequence(&'a str),
}

impl<'a> Object<'a> {
    fn all(schema: &'a Schema) -> impl Iterator<Item = Self> {
        let relations = schema.relations.iter().map(Self::Relation);
        let sequences = schema.sequences.iter();
        relations
            .chain(schema.routines.iter().map(Self::Routine))
            .chain(schema.types.iter().map(Self::Type))
            .chain(sequences.map(|sequence| Self::Sequence(&sequence.name)))
    }

    fn name(self) -> &'a str {
        match self {
            Self::Relation(relation) => &relation.name,
            Self::Routine(routine) => &routine.name,
            Self::Type(found) => &found.name,
            Self::Sequence(name) => name,
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Relation(relation) => match relation.kind {
                RelationKind::Table => "table",
                RelationKind::PartitionedTable => "partitioned table",
                RelationKind::ForeignTable => "foreign table",
                RelationKind::View => "view",
                RelationKind::MaterializedView => "materialized view",
            },
            Self::Routine(routine) => match routine.kind {
                RoutineKind::Function => "function",
                RoutineKind::Procedure => "procedure",
                RoutineKind::Aggregate => "aggregate",
                RoutineKind::Window => "window function",
            },
            Self::Type(found) => match found.kind {
                TypeKind::Enum => "enum",
                TypeKind::Composite => "composite type",
                TypeKind::Domain => "domain",
                TypeKind::Range => "range",
                TypeKind::Other => "type",
            },
            Self::Sequence(_) => "sequence",
        }
    }

    fn comment(self) -> Option<&'a str> {
        match self {
            Self::Relation(relation) => relation.comment.as_deref(),
            Self::Routine(routine) => routine.comment.as_deref(),
            Self::Type(found) => found.comment.as_deref(),
            Self::Sequence(_) => None,
        }
    }

    /// Columns with their types and where they point to, or what else there is to know.
    fn details(self, schema: &str) -> String {
        match self {
            Self::Relation(relation) => relation
                .columns
                .iter()
                .map(|column| column_text(schema, relation, column))
                .collect::<Vec<_>>()
                .join(", "),
            Self::Routine(routine) => {
                let arguments: Vec<_> = routine
                    .arguments
                    .iter()
                    .filter(|argument| argument.mode != ArgumentMode::Table)
                    .map(|argument| match &argument.name {
                        Some(name) => format!("{name} {}", argument.type_name),
                        None => argument.type_name.clone(),
                    })
                    .collect();
                let returns = routine.returns.as_ref();
                let returns = returns.map(|found| format!(" returns {found}"));
                format!("({}){}", arguments.join(", "), returns.unwrap_or_default())
            }
            Self::Type(found) if !found.values.is_empty() => found.values.join(", "),
            Self::Type(found) if !found.fields.is_empty() => {
                let fields = found.fields.iter();
                let fields = fields.map(|field| format!("{} {}", field.name, field.type_name));
                fields.collect::<Vec<_>>().join(", ")
            }
            Self::Type(found) => found.base.clone().unwrap_or_default(),
            Self::Sequence(_) => String::new(),
        }
    }

    fn path(self, schema: &str) -> ObjectPath {
        let kind = match self {
            Self::Relation(_) => ObjectKind::Relation,
            Self::Routine(_) => ObjectKind::Routine,
            Self::Type(_) => ObjectKind::Type,
            Self::Sequence(_) => ObjectKind::Sequence,
        };
        let mut path = ObjectPath::new(kind, schema, self.name());
        if let Self::Routine(routine) = self {
            path.signature = Some(routine.signature.clone());
        }
        path
    }
}

fn column_text(schema: &str, relation: &Relation, column: &RelationColumn) -> String {
    let mut text = format!("{} {}", column.name, column.type_name);
    let key = relation.primary_key.as_ref();
    if key.is_some_and(|key| key.columns.contains(&column.name)) {
        text += " primary key";
    }
    for key in &relation.foreign_keys {
        if let Some(at) = key.columns.iter().position(|name| *name == column.name) {
            let target = key.target_columns.get(at).map_or("?", String::as_str);
            let place = if key.target_schema == schema {
                String::new()
            } else {
                format!("{}.", key.target_schema)
            };
            text += &format!(" -> {place}{}.{target}", key.target_relation);
        }
    }
    if let Some(comment) = &column.comment {
        text += &format!(" ({})", shorten(comment, MAX_COLUMN_COMMENT).0);
    }
    text
}

pub struct Found {
    pub lines: String,
    /// How many objects there are in all, and how many of them are in `lines`.
    pub total: usize,
    pub shown: usize,
    pub has_details: bool,
}

/// `search` has words that must all occur in the names, columns or comment of an object.
pub fn list(catalog: &Catalog, search: &str, schema: Option<&str>, offset: usize) -> Found {
    let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
    let schemas = catalog.schemas.iter().filter(|found| match schema {
        Some(name) => found.name.eq_ignore_ascii_case(name),
        None => !found.system,
    });
    let objects: Vec<(&str, Object)> = schemas
        .flat_map(|schema| Object::all(schema).map(|object| (schema.name.as_str(), object)))
        // They only number rows, and there is one for almost every table.
        .filter(|(_, object)| !words.is_empty() || !matches!(object, Object::Sequence(_)))
        .filter(|(schema, object)| matches(schema, *object, &words))
        .collect();
    let line = |(schema, object): (&str, Object), details: String| {
        let rows = match object {
            Object::Relation(relation) => relation.row_estimate,
            _ => None,
        };
        let mut values = vec![
            json(schema),
            json(object.name()),
            json(object.kind()),
            rows.map_or("null".to_owned(), |rows| rows.to_string()),
            json(&details),
        ];
        if let Some(comment) = object.comment() {
            values.push(json(shorten(comment, MAX_COMMENT).0));
        }
        json_line(values)
    };
    const HEAD: &str = r#"["schema","name","kind","estimated rows","details","comment"]"#;
    let page = |lines: &mut dyn Iterator<Item = String>| {
        let mut text = HEAD.to_owned();
        let mut used = HEAD.len();
        let mut shown = 0;
        for line in lines {
            used += line.chars().count() + 1;
            if used > MAX_DATA {
                break;
            }
            text.push('\n');
            text += &line;
            shown += 1;
        }
        (text, shown)
    };
    let left = objects.len().saturating_sub(offset);
    let rest = || objects.iter().skip(offset).copied();
    let (lines, shown) = page(&mut rest().map(|found| line(found, found.1.details(found.0))));
    let mut found = Found {
        lines,
        total: objects.len(),
        shown,
        has_details: true,
    };
    if shown < left {
        // More names are worth more than the columns of a few.
        let (lines, more) =
            page(&mut rest().map(|found| line(found, found_columns(found.1, &words))));
        if more > shown {
            found = Found {
                lines,
                shown: more,
                has_details: false,
                ..found
            };
        }
    }
    found
}

fn matches(schema: &str, object: Object, words: &[String]) -> bool {
    let name = format!("{schema}.{}", object.name()).to_lowercase();
    let comment = object.comment().unwrap_or_default().to_lowercase();
    words.iter().all(|word| {
        name.contains(word) || comment.contains(word) || !columns_with(object, word).is_empty()
    })
}

fn columns_with<'a>(object: Object<'a>, word: &str) -> Vec<&'a str> {
    let columns = match object {
        Object::Relation(relation) => &relation.columns[..],
        Object::Type(found) => &found.fields[..],
        _ => &[],
    };
    let columns = columns.iter().map(|column| column.name.as_str());
    columns
        .filter(|name| name.to_lowercase().contains(word))
        .collect()
}

/// Why an object was found whose name doesn't say it.
fn found_columns(object: Object, words: &[String]) -> String {
    let mut found: Vec<&str> = Vec::new();
    for name in words.iter().flat_map(|word| columns_with(object, word)) {
        if !found.contains(&name) {
            found.push(name);
        }
    }
    found.join(", ")
}

/// The objects that a name can mean: all of one schema, because functions can share a name.
pub struct Named {
    pub objects: Vec<ObjectPath>,
    /// Lines about each, for what the definition doesn't tell.
    pub notes: String,
    /// Schemas that have the name too.
    pub others: Vec<String>,
}

/// `name` can have a schema in front, and quotes as in SQL.
pub fn find(catalog: &Catalog, schema: Option<&str>, name: &str) -> Option<Named> {
    let plain = |text: &str| text.trim().trim_matches('"').to_owned();
    let mut ways = vec![(schema.map(plain), plain(name))];
    if schema.is_none()
        && let Some((schema, name)) = name.split_once('.')
    {
        ways.push((Some(plain(schema)), plain(name)));
    }
    let same = |a: &str, b: &str, exact: bool| {
        if exact {
            a == b
        } else {
            a.eq_ignore_ascii_case(b)
        }
    };
    for exact in [true, false] {
        for (schema, name) in &ways {
            let mut places: Vec<(&Schema, Vec<Object>)> = catalog
                .schemas
                .iter()
                .filter(|found| {
                    let wanted = schema.as_ref();
                    wanted.is_none_or(|wanted| same(&found.name, wanted, exact))
                })
                .map(|found| {
                    let objects = Object::all(found);
                    let objects = objects.filter(|object| same(object.name(), name, exact));
                    (found, objects.collect::<Vec<_>>())
                })
                .filter(|(_, objects)| !objects.is_empty())
                .collect();
            // As the database would look for it, but the user's own objects first.
            places.sort_by_key(|(schema, _)| {
                let defaults = &catalog.default_schemas;
                let place = defaults.iter().position(|name| *name == schema.name);
                (schema.system, place.unwrap_or(usize::MAX))
            });
            let Some((schema, objects)) = places.first() else {
                continue;
            };
            return Some(Named {
                objects: objects
                    .iter()
                    .map(|found| found.path(&schema.name))
                    .collect(),
                notes: objects
                    .iter()
                    .map(|found| notes(catalog, &schema.name, *found))
                    .collect(),
                others: places[1..].iter().map(|(s, _)| s.name.clone()).collect(),
            });
        }
    }
    None
}

fn notes(catalog: &Catalog, schema: &str, object: Object) -> String {
    let Object::Relation(relation) = object else {
        return String::new();
    };
    let mut lines = String::new();
    if let Some(rows) = relation.row_estimate {
        lines += &format!("Estimated rows: {rows}\n");
    }
    for other in &catalog.schemas {
        for from in &other.relations {
            for key in &from.foreign_keys {
                if key.target_schema == schema && key.target_relation == relation.name {
                    lines += &format!(
                        "Referenced by {}.{} ({}) -> ({})\n",
                        other.name,
                        from.name,
                        key.columns.join(", "),
                        key.target_columns.join(", ")
                    );
                }
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use querent_core::demo;

    use super::*;

    /// Many tables with many columns.
    fn large() -> Catalog {
        let column = |n: usize| RelationColumn {
            name: format!("column_{n}"),
            type_name: "text".to_owned(),
            ..RelationColumn::default()
        };
        let relation = |n: usize| Relation {
            name: format!("table_{n:04}"),
            columns: (0..50).map(|m| column(n * 100 + m)).collect(),
            ..Relation::default()
        };
        Catalog {
            schemas: vec![Schema {
                name: "public".to_owned(),
                relations: (0..1500).map(relation).collect(),
                ..Schema::default()
            }],
            ..Catalog::default()
        }
    }

    #[test]
    fn a_small_database_fits_into_one_answer_with_all_columns() {
        let found = list(&demo::catalog(), "", None, 0);
        assert!(found.has_details && found.shown == found.total);
        assert!(
            found.lines.contains("customer_id bigint -> customers.id")
                || found.lines.contains("customer_id integer -> customers.id"),
            "{}",
            found.lines
        );
    }

    #[test]
    fn all_words_of_a_search_have_to_occur_somewhere() {
        let names = |search: &str| {
            let found = list(&demo::catalog(), search, None, 0);
            let lines = found.lines.lines().skip(1);
            let name = |line: &str| {
                let values: Vec<serde_json::Value> = serde_json::from_str(line).unwrap();
                values[1].as_str().unwrap().to_owned()
            };
            lines.map(name).collect::<Vec<_>>()
        };
        assert!(names("ORDER").contains(&"order_lines".to_owned()));
        assert_eq!(names("orders placed"), ["orders"]);
        assert_eq!(names("nothing like this"), [""; 0]);
    }

    #[test]
    fn a_large_database_is_listed_in_pages_without_columns() {
        let catalog = large();
        let mut offset = 0;
        let mut pages = 0;
        while offset < 1500 {
            let found = list(&catalog, "", None, offset);
            assert!(found.shown > 0);
            // The last few fit completely.
            assert_eq!(
                found.has_details,
                offset + found.shown == 1500 && offset > 0
            );
            assert!(found.lines.chars().count() <= MAX_DATA);
            assert!(found.lines.contains(&format!("table_{offset:04}")));
            offset += found.shown;
            pages += 1;
        }
        assert_eq!(offset, 1500);
        assert!(pages < 5, "{pages}");
        let found = list(&catalog, "column_71203", None, 0);
        assert_eq!((found.total, found.has_details), (1, true));
    }

    #[test]
    fn a_name_is_found_however_it_is_written() {
        let catalog = demo::catalog();
        for (schema, name) in [
            (None, "orders"),
            (None, "Shop.ORDERS"),
            (None, "\"shop\".\"orders\""),
            (Some("shop"), "orders"),
        ] {
            let found = find(&catalog, schema, name).unwrap();
            assert_eq!(found.objects[0].name, "orders", "{name}");
            assert!(found.notes.contains("Referenced by shop.order_lines"));
        }
        assert!(find(&catalog, None, "nothing").is_none());
        assert!(find(&catalog, Some("other"), "orders").is_none());
    }
}
