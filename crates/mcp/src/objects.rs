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
    fn details(self, schema: &str) -> Vec<Detail<'a>> {
        let one = |text: String| {
            vec![Detail {
                text,
                name: "",
                comment: "",
            }]
        };
        match self {
            Self::Relation(relation) => relation
                .columns
                .iter()
                .map(|column| Detail {
                    text: column_text(schema, relation, column),
                    name: &column.name,
                    comment: column.comment.as_deref().unwrap_or_default(),
                })
                .collect(),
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
                one(format!(
                    "({}){}",
                    arguments.join(", "),
                    returns.unwrap_or_default()
                ))
            }
            Self::Type(found) if !found.values.is_empty() => {
                let values = found.values.iter();
                let detail = |value: &'a String| Detail {
                    text: value.clone(),
                    name: value,
                    comment: "",
                };
                values.map(detail).collect()
            }
            Self::Type(found) if !found.fields.is_empty() => {
                let fields = found.fields.iter();
                let detail = |field: &'a RelationColumn| Detail {
                    text: format!("{} {}", field.name, field.type_name),
                    name: &field.name,
                    comment: field.comment.as_deref().unwrap_or_default(),
                };
                fields.map(detail).collect()
            }
            Self::Type(found) => one(found.base.clone().unwrap_or_default()),
            Self::Sequence(_) => Vec::new(),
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

/// A column of a table, a value of an enum, and so on.
struct Detail<'a> {
    text: String,
    /// What a search looks at.
    name: &'a str,
    comment: &'a str,
}

impl Detail<'_> {
    fn matches(&self, word: &str) -> bool {
        self.name.to_lowercase().contains(word) || self.comment.to_lowercase().contains(word)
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
    pub details: Details,
}

/// How much of the columns there was space for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Details {
    All,
    /// Some objects have only a part of them, with dots at the end.
    Shortened,
    /// Only those that the search has found.
    Found,
    /// Not even the names of the objects are there, only the schemas with a number.
    Schemas,
}

/// With less than this for the details of an object, they are of little use.
const MIN_DETAILS: usize = 60;

/// `search` has words that must all occur in the names, columns or comments of an object.
pub fn list(catalog: &Catalog, search: &str, schema: Option<&str>, offset: usize) -> Found {
    let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
    let schemas = catalog.schemas.iter().filter(|found| match schema {
        Some(name) => found.name.eq_ignore_ascii_case(name),
        None => !found.system,
    });
    let objects: Vec<Line> = schemas
        .flat_map(|schema| Object::all(schema).map(|object| (schema.name.as_str(), object)))
        // They only number rows, and there is one for almost every table.
        .filter(|(_, object)| !words.is_empty() || !matches!(object, Object::Sequence(_)))
        .filter_map(|(schema, object)| Line::new(schema, object, &words))
        .collect();
    let total = objects.len();
    let rest = objects.get(offset..).unwrap_or_default();
    const HEAD: &str = r#"["schema","name","kind","estimated rows","details","comment"]"#;

    let everything = |limit| page(HEAD, rest.iter().map(|line| line.with_details(limit)));
    let found = |(lines, shown), details| Found {
        lines,
        total,
        shown,
        details,
    };
    let (lines, shown) = everything(usize::MAX);
    if shown == rest.len() {
        return found((lines, shown), Details::All);
    }
    // The longest that still leaves space for every object.
    let (mut fits, mut too_long) = (MIN_DETAILS, MAX_DATA);
    let mut shortened = everything(fits);
    if shortened.1 == rest.len() {
        while too_long - fits > 5 {
            let middle = fits.midpoint(too_long);
            let longer = everything(middle);
            if longer.1 == rest.len() {
                (fits, shortened) = (middle, longer);
            } else {
                too_long = middle;
            }
        }
        return found(shortened, Details::Shortened);
    }
    if words.is_empty() && schema.is_none() && offset == 0 {
        return found(schemas_with_numbers(&objects), Details::Schemas);
    }
    // More names are worth more than the columns of a few.
    let names = page(HEAD, rest.iter().map(Line::with_found_details));
    found(names, Details::Found)
}

/// As many lines as fit, and how many that are.
fn page(head: &str, lines: impl Iterator<Item = String>) -> (String, usize) {
    let mut text = head.to_owned();
    let mut used = head.len();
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
}

/// Such as `["shop",1520,"1200 table, 320 view"]`.
fn schemas_with_numbers(objects: &[Line]) -> (String, usize) {
    let schemas = objects.chunk_by(|one, next| one.schema == next.schema);
    let lines = schemas.map(|objects| {
        let mut kinds: Vec<(&str, usize)> = Vec::new();
        for line in objects {
            let kind = line.object.kind();
            match kinds.iter_mut().find(|(name, _)| *name == kind) {
                Some((_, number)) => *number += 1,
                None => kinds.push((kind, 1)),
            }
        }
        let kinds = kinds
            .iter()
            .map(|(name, number)| format!("{number} {name}"));
        json_line([
            json(objects[0].schema),
            objects.len().to_string(),
            json(&kinds.collect::<Vec<_>>().join(", ")),
        ])
    });
    page(r#"["schema","objects","kinds"]"#, lines)
}

/// An object that the search has found.
struct Line<'a> {
    schema: &'a str,
    object: Object<'a>,
    details: Vec<Detail<'a>>,
    /// Those of them that the search has found, as numbers.
    found: Vec<usize>,
}

impl<'a> Line<'a> {
    /// `None` when not all words occur in it.
    fn new(schema: &'a str, object: Object<'a>, words: &[String]) -> Option<Self> {
        let name = format!("{schema}.{}", object.name()).to_lowercase();
        let comment = object.comment().unwrap_or_default().to_lowercase();
        let details = object.details(schema);
        let is_there = |word: &String| {
            name.contains(word)
                || comment.contains(word)
                || details.iter().any(|detail| detail.matches(word))
        };
        if !words.iter().all(is_there) {
            return None;
        }
        let is_found = |detail: &Detail| words.iter().any(|word| detail.matches(word));
        let found = details.iter().enumerate();
        let found = found.filter(|(_, detail)| is_found(detail));
        Some(Self {
            schema,
            object,
            found: found.map(|(number, _)| number).collect(),
            details,
        })
    }

    fn with_details(&self, limit: usize) -> String {
        let length = |detail: &Detail| detail.text.chars().count() + 2;
        if self.details.iter().map(length).sum::<usize>() <= limit.saturating_add(2) {
            let all = self.details.iter().map(|detail| detail.text.as_str());
            return self.text(&all.collect::<Vec<_>>().join(", "));
        }
        // Not everything, so first what the search is about.
        let others = (0..self.details.len()).filter(|number| !self.found.contains(number));
        let mut text = String::new();
        let mut left = limit;
        for number in self.found.iter().copied().chain(others) {
            let detail = &self.details[number];
            let Some(rest) = left.checked_sub(length(detail)) else {
                // Better the start of a single long one than nothing.
                if text.is_empty() {
                    text += shorten(&detail.text, limit).0;
                }
                break;
            };
            left = rest;
            text += &detail.text;
            text += ", ";
        }
        self.text(&(text + "…"))
    }

    fn with_found_details(&self) -> String {
        let names = self.found.iter().map(|number| self.details[*number].name);
        self.text(&names.collect::<Vec<_>>().join(", "))
    }

    fn text(&self, details: &str) -> String {
        let rows = match self.object {
            Object::Relation(relation) => relation.row_estimate,
            _ => None,
        };
        let mut values = vec![
            json(self.schema),
            json(self.object.name()),
            json(self.object.kind()),
            rows.map_or("null".to_owned(), |rows| rows.to_string()),
            json(details),
        ];
        if let Some(comment) = self.object.comment() {
            values.push(json(shorten(comment, MAX_COMMENT).0));
        }
        json_line(values)
    }
}

/// The names of the schemas that `list` looks at, for somebody who has misspelled one. `None` if
/// there is one with this name.
pub fn schemas_without(catalog: &Catalog, name: &str) -> Option<String> {
    let mut schemas = catalog.schemas.iter();
    if schemas.any(|schema| schema.name.eq_ignore_ascii_case(name)) {
        return None;
    }
    let names = catalog.schemas.iter().filter(|schema| !schema.system);
    Some(
        page(
            r#"["schema"]"#,
            names.map(|schema| json_line([json(&schema.name)])),
        )
        .0,
    )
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

    /// Tables with many columns.
    fn large(tables: usize) -> Catalog {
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
                relations: (0..tables).map(relation).collect(),
                ..Schema::default()
            }],
            ..Catalog::default()
        }
    }

    #[test]
    fn a_small_database_fits_into_one_answer_with_all_columns() {
        let found = list(&demo::catalog(), "", None, 0);
        assert_eq!((found.details, found.shown), (Details::All, found.total));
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
    fn a_large_database_begins_with_its_schemas_and_goes_on_in_pages() {
        let mut catalog = large(1500);
        let found = list(&catalog, "", None, 0);
        assert_eq!(found.details, Details::Schemas);
        let expected = "[\"schema\",\"objects\",\"kinds\"]\n[\"public\",1500,\"1500 table\"]";
        assert_eq!(found.lines, expected);

        let mut offset = 0;
        let mut pages = 0;
        while offset < 1500 {
            let found = list(&catalog, "", Some("public"), offset);
            assert!(found.shown > 0);
            assert!(found.lines.chars().count() <= MAX_DATA);
            assert!(found.lines.contains(&format!("table_{offset:04}")));
            offset += found.shown;
            pages += 1;
            // Those that are left have space for columns.
            assert_eq!(found.details == Details::Found, offset < 1500);
        }
        assert_eq!(offset, 1500);
        assert!(pages < 5, "{pages}");
        let found = list(&catalog, "column_71203", None, 0);
        assert_eq!((found.total, found.details), (1, Details::All));

        catalog.schemas[0].relations.truncate(1);
        assert_eq!(list(&catalog, "", None, 0).details, Details::All);
    }

    #[test]
    fn columns_get_all_the_space_that_the_names_leave() {
        let catalog = large(160);
        let found = list(&catalog, "", None, 0);
        assert_eq!((found.shown, found.details), (160, Details::Shortened));
        let length = found.lines.chars().count();
        assert!((MAX_DATA * 9 / 10..=MAX_DATA).contains(&length), "{length}");
        assert!(
            found
                .lines
                .contains(r#"["public","table_0159","table",null,"column_15900 text, "#)
        );
        assert_eq!(found.lines.matches(", …\"]").count(), 160);
        // A column that the search has found comes first.
        let found = list(&catalog, "table 49", None, 0);
        assert_eq!(found.details, Details::Shortened);
        assert!(
            found
                .lines
                .contains(r#""table_0000","table",null,"column_49 text, "#)
        );
    }

    #[test]
    fn a_search_looks_at_everything_that_is_shown() {
        let mut catalog = large(3);
        let schema = &mut catalog.schemas[0];
        schema.relations[1].columns[7].comment = Some("Net price in CENTS".to_owned());
        schema.types.push(Type {
            name: "state".to_owned(),
            kind: TypeKind::Enum,
            values: vec!["open".to_owned(), "on_hold".to_owned()],
            ..Type::default()
        });
        for (search, name) in [("cents price", "table_0001"), ("On_Hold", "state")] {
            let found = list(&catalog, search, None, 0);
            assert_eq!(found.total, 1, "{search}");
            assert!(found.lines.contains(name), "{}", found.lines);
        }
        assert_eq!(schemas_without(&catalog, "Public"), None);
        let names = schemas_without(&catalog, "publik").unwrap();
        assert_eq!(names, "[\"schema\"]\n[\"public\"]");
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
