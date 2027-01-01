//! Explains the name at a position: a table, a column or a function.

use std::{fmt::Write as _, ops::Range};

use querent_core::catalog::{ArgumentMode, ObjectKind, ObjectPath, Relation, Routine, Schema};

use crate::{
    Dialect,
    index::{Index, Lookup, RelationId},
    parse::{From, Name, Parsed, beginning, parse, span, unquote},
    resolve::{Column, Meaning, Resolver},
    token::{Kind, Lexer, Token},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hover {
    /// The name that it is about.
    pub at: Range<usize>,
    /// What the database can say more about, with [`Hover::text`] as the second choice.
    pub object: Option<ObjectPath>,
    /// Markdown.
    pub text: String,
}

/// Explains what is at a position in the text of one statement.
pub fn hover(text: &str, offset: usize, dialect: Dialect, index: &Index) -> Option<Hover> {
    let tokens = statement_around(text, offset, dialect)?;
    let parsed = parse(text, tokens, dialect);
    let resolver = Resolver::new(&parsed, Some(index), dialect);
    let hovered = |name: &Name| name.at.start <= offset && offset <= name.at.end;

    for (path, scope) in &parsed.relations {
        if path.last().is_some_and(hovered) {
            return match resolver.lookup(*scope, path) {
                Lookup::Found(id) => Some(relation(index, id, span(path))),
                _ => None,
            };
        }
    }
    for (number, scope) in parsed.scopes.iter().enumerate() {
        for source in &scope.sources {
            if let Some(alias) = source.alias.as_ref().filter(|alias| hovered(alias)) {
                let id = resolver.relation(number, source)?;
                return Some(relation(index, id, alias.at.clone()));
            }
        }
    }
    for found in &parsed.columns {
        let Some(at) = found.path.iter().position(hovered) else {
            continue;
        };
        if at + 1 < found.path.len() {
            let schema = at.checked_sub(1).map(|at| &found.path[at]);
            let (scope, number) = resolver.source(found.scope, schema, &found.path[at])?;
            let source = &parsed.scopes[scope].sources[number];
            let id = resolver.relation(scope, source)?;
            return Some(relation(index, id, found.path[at].at.clone()));
        }
        return match resolver.meaning(found) {
            Meaning::Column(found_column) => {
                column(index, &found_column, found.path[at].at.clone())
            }
            Meaning::Row(id) => Some(relation(index, id, found.path[at].at.clone())),
            _ => None,
        };
    }
    if let Some(target) = parsed.targets.iter().find(|target| hovered(&target.name)) {
        let columns = target_columns(&parsed, &resolver, target.scope)?;
        let found = columns
            .iter()
            .find(|column| column.key == target.name.key)?;
        return column(index, found, target.name.at.clone());
    }
    let call = parsed
        .calls
        .iter()
        .find(|call| call.path.last().is_some_and(hovered))?;
    routines(&index.routines(&call.path), span(&call.path))
}

/// The table or view whose own name is at a position. Not that of a column, and not another name
/// that the statement gives it.
pub fn table_at(text: &str, offset: usize, dialect: Dialect, index: &Index) -> Option<ObjectPath> {
    let found = hover(text, offset, dialect, index)?;
    let object = found.object.filter(|it| it.kind == ObjectKind::Relation)?;
    let mut lexer = Lexer::new(&text[found.at.clone()], 0, dialect);
    let last = std::iter::from_fn(|| lexer.next())
        .filter(|token| matches!(token.kind, Kind::Word | Kind::Quoted))
        .last()?;
    let written = &text[found.at.start + last.start..found.at.start + last.end];
    let name = match last.kind {
        Kind::Quoted => dialect.key(&unquote(written), true),
        _ => dialect.key(written, false),
    };
    (name == dialect.catalog_key(&object.name)).then_some(object)
}

fn target_columns(parsed: &Parsed, resolver: &Resolver, scope: usize) -> Option<Vec<Column>> {
    let source = parsed.scopes[scope].sources.first()?;
    matches!(source.from, From::Relation(_)).then(|| resolver.columns(scope, 0).list.clone())
}

/// The tokens of the statement that holds the position, also inside of a function.
fn statement_around(text: &str, offset: usize, dialect: Dialect) -> Option<Vec<Token>> {
    let (mut begin, mut end) = (0, text.len());
    loop {
        let mut lexer = Lexer::new(&text[..end], begin, dialect);
        let mut tokens = Vec::new();
        while let Some(token) = lexer.next() {
            if !token.is_comment() {
                tokens.push(token);
            }
        }
        let at = tokens
            .iter()
            .position(|token| token.start <= offset && offset < token.end)
            // Right behind a word is still at the word.
            .or_else(|| tokens.iter().position(|token| token.end == offset))?;
        let token = tokens[at];
        let written = &text[token.start..token.end];
        if token.kind == Kind::String && written.starts_with('$') {
            let tag = written[1..].find('$')? + 2;
            begin = token.start + tag;
            if token.closed {
                end = token.end - tag;
            }
            if !(begin..=end).contains(&offset) {
                return None;
            }
            continue;
        }
        let words: Vec<String> = tokens[..at]
            .iter()
            .map(|token| text[token.start..token.end].to_ascii_lowercase())
            .collect();
        let first = beginning(&words, begin > 0);
        let last = tokens[at..].iter().position(|token| token.is(b';'));
        let last = last.map_or(tokens.len(), |last| at + last);
        return Some(tokens[first.min(at)..last.max(at)].to_vec());
    }
}

fn relation(index: &Index, id: RelationId, at: Range<usize>) -> Hover {
    let schema = index.schema(id);
    let relation = index.relation(id);
    let mut text = format!("**{}.{}**\n", schema.name, relation.name);
    comment(&mut text, relation.comment.as_deref());
    text += "\n```sql\n";
    for column in 0..relation.columns.len() {
        text += &definition(relation, column);
        text.push('\n');
    }
    text += "```";
    Hover {
        at,
        object: Some(ObjectPath::new(
            ObjectKind::Relation,
            &schema.name,
            &relation.name,
        )),
        text,
    }
}

fn column(index: &Index, column: &Column, at: Range<usize>) -> Option<Hover> {
    let (id, number) = column.origin?;
    let relation = index.relation(id);
    let mut text = format!(
        "```sql\n{}\n```\nin **{}.{}**\n",
        definition(relation, number),
        index.schema(id).name,
        relation.name
    );
    comment(&mut text, relation.columns[number].comment.as_deref());
    Some(Hover {
        at,
        object: None,
        text,
    })
}

/// A column as it would stand in `create table`.
fn definition(relation: &Relation, number: usize) -> String {
    let column = &relation.columns[number];
    let mut text = format!("{} {}", column.name, column.type_name);
    if !column.nullable {
        text += " not null";
    }
    if let Some(default) = &column.default {
        let _ = write!(text, " default {default}");
    }
    let is_key = |columns: &[String]| columns.contains(&column.name);
    if let Some(key) = relation
        .primary_key
        .as_ref()
        .filter(|key| is_key(&key.columns))
    {
        text += if key.columns.len() == 1 {
            " primary key"
        } else {
            " -- part of the primary key"
        };
    }
    for key in &relation.foreign_keys {
        if let Some(at) = key.columns.iter().position(|name| *name == column.name) {
            let target = key.target_columns.get(at).map_or("", String::as_str);
            let _ = write!(text, " references {} ({target})", key.target_relation);
        }
    }
    text
}

fn routines(found: &[(&Schema, &Routine)], at: Range<usize>) -> Option<Hover> {
    let (schema, first) = *found.first()?;
    let mut text = "```sql\n".to_owned();
    for (schema, routine) in found {
        let arguments: Vec<String> = routine
            .arguments
            .iter()
            .map(|argument| {
                let mode = match argument.mode {
                    ArgumentMode::In | ArgumentMode::Table => "",
                    ArgumentMode::Out => "out ",
                    ArgumentMode::InOut => "inout ",
                    ArgumentMode::Variadic => "variadic ",
                };
                let name = argument.name.as_ref().map(|name| format!("{name} "));
                let default = if argument.has_default {
                    " default …"
                } else {
                    ""
                };
                let name = name.unwrap_or_default();
                format!("{mode}{name}{}{default}", argument.type_name)
            })
            .collect();
        let package = routine.package.as_ref().map(|name| format!("{name}."));
        let _ = write!(
            text,
            "{}.{}{}({})",
            schema.name,
            package.unwrap_or_default(),
            routine.name,
            arguments.join(", ")
        );
        if let Some(returns) = &routine.returns {
            let _ = write!(text, " returns {returns}");
        }
        text.push('\n');
    }
    text += "```\n";
    comment(&mut text, first.comment.as_deref());
    // Nobody knows which one of several is called.
    let object = (found.len() == 1).then(|| ObjectPath {
        signature: Some(first.signature.clone()),
        ..ObjectPath::new(ObjectKind::Routine, &schema.name, &first.name)
    });
    Some(Hover { at, object, text })
}

fn comment(text: &mut String, comment: Option<&str>) {
    if let Some(comment) = comment {
        let _ = write!(text, "\n{comment}\n");
    }
}
