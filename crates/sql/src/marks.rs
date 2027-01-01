//! Finds mistakes in a statement without asking the database.
//!
//! A wrong mark is worse than a missing one. So there is a mark only when the statement was
//! understood as a whole and the catalog can answer the question. Everything else is up to the
//! database, which reports it when the statement runs.

use std::ops::Range;

use crate::{
    Dialect,
    index::{Index, Lookup},
    parse::{ColumnRef, From, Name, Parsed, closest, parse, span},
    resolve::{Meaning, Resolver, relation_columns},
    token::{Kind, Lexer, Token},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    Syntax,
    MissingRelation,
    MissingColumn,
    AmbiguousColumn,
}

/// A mistake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// In the text of the statement.
    pub at: Range<usize>,
    pub kind: MarkKind,
    pub message: String,
    /// The tables that it is about, in lower case. If another statement in the same file creates
    /// or changes one of them, the catalog can't know yet, and the mark may be wrong.
    pub relations: Vec<String>,
}

impl MarkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Syntax => "syntax",
            Self::MissingRelation => "missing-table",
            Self::MissingColumn => "missing-column",
            Self::AmbiguousColumn => "ambiguous-column",
        }
    }
}

/// Checks one statement. Without an index it finds only mistakes in the grammar.
pub fn check(statement: &str, dialect: Dialect, index: Option<&Index>) -> Vec<Mark> {
    let mut lexer = Lexer::new(statement, 0, dialect);
    let mut tokens = Vec::new();
    while let Some(token) = lexer.next() {
        if !token.closed {
            return vec![unclosed(&token, statement)];
        }
        if !token.is_comment() {
            tokens.push(token);
        }
    }
    // Braces belong to a template language, such as the one of dbt.
    let is_template = tokens.iter().any(|token| token.is(b'{'));
    if is_template || is_command(statement, &tokens, dialect) {
        return Vec::new();
    }
    if let Some(mark) = unbalanced(&tokens) {
        return vec![mark];
    }
    // Semicolons inside: a block of procedural code, with variables that look like columns.
    let end = tokens.len().saturating_sub(1);
    if tokens[..end].iter().any(|token| token.is(b';')) {
        return Vec::new();
    }
    let parsed = parse(statement, tokens, dialect);
    if let Some(problem) = parsed.problem {
        return vec![Mark {
            at: problem.at,
            kind: MarkKind::Syntax,
            message: problem.message,
            relations: Vec::new(),
        }];
    }
    match index {
        Some(index) if !parsed.confused => names(&parsed, index),
        _ => Vec::new(),
    }
}

/// The tables that a statement creates, changes or drops, in lower case. What the catalog says
/// about them may not hold for the statements around it.
pub fn touched(statement: &str, dialect: Dialect) -> Vec<String> {
    // Only a few words at the beginning matter, except for `select into`.
    let mut lexer = Lexer::new(statement, 0, dialect);
    let mut touched = Vec::new();
    let mut before = String::new();
    let mut first = String::new();
    let mut expects = false;
    while let Some(token) = lexer.next() {
        let text = &statement[token.start..token.end];
        let word = match token.kind {
            Kind::Word => text.to_ascii_lowercase(),
            _ => String::new(),
        };
        if token.is_comment() {
            continue;
        }
        if first.is_empty() {
            first.clone_from(&word);
            if !matches!(
                word.as_str(),
                "create"
                    | "alter"
                    | "drop"
                    | "select"
                    | "with"
                    | "rename"
                    | "begin"
                    | "declare"
                    | "do"
            ) {
                return touched;
            }
        }
        let name = matches!(token.kind, Kind::Word | Kind::Quoted);
        if token.is(b'.') && !touched.is_empty() && !expects {
            // What came before was the schema.
            expects = true;
            touched.pop();
        } else if expects
            && matches!(
                word.as_str(),
                "if" | "not" | "exists" | "only" | "temp" | "temporary" | "table"
            )
        {
            // The name is still to come.
        } else if expects && name {
            let name = match token.kind {
                Kind::Quoted => crate::parse::unquote(text),
                _ => word.clone(),
            };
            touched.push(name.to_lowercase());
            expects = false;
        } else {
            let query = matches!(first.as_str(), "select" | "with");
            expects = match word.as_str() {
                "into" => query && dialect == Dialect::Postgres,
                "table" | "view" | "synonym" => !query,
                "to" => before != "as" && !query && first != "create",
                _ => false,
            };
        }
        before = word;
    }
    touched
}

/// Of a command line client, whose arguments follow no rules.
pub(crate) fn is_command(text: &str, tokens: &[Token], dialect: Dialect) -> bool {
    let Some(first) = tokens.first() else {
        return true;
    };
    let word = text[first.start..first.end].to_ascii_lowercase();
    match dialect {
        Dialect::Postgres => tokens.iter().any(|token| token.is(b'\\')),
        Dialect::Oracle => {
            first.is(b'@') || first.is(b'!') || crate::split::is_sqlplus(&word) || word == "set"
        }
        Dialect::Mysql => {
            first.is(b'\\')
                || matches!(word.as_str(), "use" | "delimiter")
                || crate::split::is_mysql_line(&word)
        }
        Dialect::Sqlite => first.is(b'.'),
    }
}

/// Whether these tokens, without comments, certainly aren't a statement that runs. They can come
/// from another way of reading the text than the usual one.
pub(crate) fn has_mistake(text: &str, tokens: Vec<Token>, dialect: Dialect) -> bool {
    unbalanced(&tokens).is_some() || parse(text, tokens, dialect).problem.is_some()
}

fn unclosed(token: &Token, text: &str) -> Mark {
    let what = match token.kind {
        Kind::BlockComment | Kind::Executable => "This comment",
        Kind::Quoted => "This name",
        _ => "This text",
    };
    let line = text[token.start..token.end].lines().next().unwrap_or("");
    Mark {
        // The rest of the file is no help.
        at: token.start..token.start + line.len(),
        kind: MarkKind::Syntax,
        message: format!("{what} has no end"),
        relations: Vec::new(),
    }
}

fn unbalanced(tokens: &[Token]) -> Option<Mark> {
    let mut open = Vec::new();
    let mark = |token: &Token, message: &str| Mark {
        at: token.start..token.end,
        kind: MarkKind::Syntax,
        message: message.to_owned(),
        relations: Vec::new(),
    };
    for token in tokens {
        if token.is(b'(') {
            open.push(token);
        } else if token.is(b')') && open.pop().is_none() {
            return Some(mark(token, "There is no `(` for this `)`"));
        }
    }
    let token = open.pop()?;
    Some(mark(token, "There is no `)` for this `(`"))
}

fn names(parsed: &Parsed, index: &Index) -> Vec<Mark> {
    let resolver = Resolver::new(parsed, Some(index), index.dialect);
    let mut marks = Vec::new();
    for (path, scope) in &parsed.relations {
        if resolver.lookup(*scope, path) == Lookup::Missing
            && let Some(name) = path.last()
        {
            marks.push(Mark {
                at: span(path),
                kind: MarkKind::MissingRelation,
                message: missing_relation(index, path, name),
                relations: vec![name.key.to_lowercase()],
            });
        }
    }
    for column in &parsed.columns {
        if column.sure
            && let Some(mark) = check_column(parsed, &resolver, column)
        {
            marks.push(mark);
        }
    }
    for target in &parsed.targets {
        let Some(source) = parsed.scopes[target.scope].sources.first() else {
            continue;
        };
        // With several tables, the column can belong to any of them.
        let several = parsed.scopes[target.scope]
            .sources
            .iter()
            .filter(|source| source.name().is_none_or(|name| name.at != (0..0)))
            .count()
            > 1;
        let Some(id) = resolver.relation(target.scope, source) else {
            continue;
        };
        let columns = relation_columns(index, id);
        let elsewhere = index.namesakes(&index.dialect.catalog_key(&index.relation(id).name));
        let known = elsewhere
            .iter()
            .any(|&id| relation_columns(index, id).find(&target.name.key).is_some());
        if known || !columns.complete || (several && index.dialect == Dialect::Mysql) {
            continue;
        }
        let relation = &index.relation(id).name;
        marks.push(Mark {
            at: target.name.at.clone(),
            kind: MarkKind::MissingColumn,
            message: missing_column(
                &target.name,
                &format!("`{relation}` has no column"),
                columns.list.iter().map(|column| column.name.as_str()),
            ),
            relations: vec![relation.to_lowercase()],
        });
    }
    marks.sort_by_key(|mark| mark.at.start);
    marks
}

fn check_column(parsed: &Parsed, resolver: &Resolver, column: &ColumnRef) -> Option<Mark> {
    let name = column.path.last()?;
    let mark = |at: Range<usize>, kind, message| {
        Some(Mark {
            at,
            kind,
            message,
            relations: resolver
                .scopes(column.scope)
                .flat_map(|scope| &parsed.scopes[scope].sources)
                .filter_map(|source| match &source.from {
                    From::Relation(path) => path.last(),
                    _ => None,
                })
                .map(|name| name.key.to_lowercase())
                .collect(),
        })
    };
    match resolver.meaning(column) {
        Meaning::Missing => {
            let (reason, candidates) = match column.path.as_slice() {
                [.., source, _] => {
                    let schema = column.path.len().checked_sub(3).map(|at| &column.path[at]);
                    let found = resolver.source(column.scope, schema, source)?;
                    let columns = resolver.columns(found.0, found.1);
                    let names: Vec<String> = columns
                        .list
                        .iter()
                        .map(|column| column.name.clone())
                        .collect();
                    (format!("`{}` has no column", source.key), names)
                }
                _ => {
                    let sources = resolver.scopes(column.scope).flat_map(|scope| {
                        let count = parsed.scopes[scope].sources.len();
                        (0..count).map(move |number| (scope, number))
                    });
                    let names: Vec<String> = sources
                        .flat_map(|(scope, number)| {
                            let columns = resolver.columns(scope, number);
                            let names = columns.list.iter().map(|column| column.name.clone());
                            names.collect::<Vec<_>>()
                        })
                        .collect();
                    ("There is no column".to_owned(), names)
                }
            };
            let candidates = candidates.iter().map(String::as_str);
            let message = missing_column(name, &reason, candidates);
            mark(name.at.clone(), MarkKind::MissingColumn, message)
        }
        Meaning::NoSource => {
            let source = &column.path[column.path.len() - 2];
            // `package.function` and `sequence.nextval` look the same in Oracle.
            if resolver.dialect == Dialect::Oracle {
                return None;
            }
            let sources = resolver
                .scopes(column.scope)
                .flat_map(|scope| &parsed.scopes[scope].sources);
            let names: Vec<&str> = sources
                .filter_map(|source| Some(source.name()?.key.as_str()))
                .collect();
            let hint = closest(&source.key, names.into_iter())
                .map(|name| format!(". Did you mean `{name}`?"))
                .unwrap_or_default();
            let message = format!("No table here is called `{}`{hint}", source.key);
            mark(source.at.clone(), MarkKind::MissingRelation, message)
        }
        Meaning::Ambiguous(sources) => {
            let sources = sources
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(" and ");
            let message = format!("`{}` can come from {sources}", name.key);
            mark(name.at.clone(), MarkKind::AmbiguousColumn, message)
        }
        Meaning::Column(_) | Meaning::Row(_) | Meaning::Unsure => None,
    }
}

fn missing_relation(index: &Index, path: &[Name], name: &Name) -> String {
    let written: Vec<&str> = path.iter().map(|name| name.key.as_str()).collect();
    let mut message = format!("There is no table or view `{}`", written.join("."));
    if let Some(other) = index.with_other_capitals(name)
        && index.exact_names() == Some(true)
    {
        let quoted = index.dialect.written(other);
        message += &format!(". There is {quoted}, written like this");
        return message;
    }
    let names = index
        .all()
        .filter(|(_, schema, _)| !schema.system)
        .map(|(_, _, relation)| relation.name.as_str());
    if let Some(meant) = closest(&name.key, names) {
        message += &format!(". Did you mean `{meant}`?");
    }
    message
}

fn missing_column<'a>(
    name: &Name,
    reason: &str,
    candidates: impl Iterator<Item = &'a str>,
) -> String {
    let mut message = format!("{reason} `{}`", name.key);
    if let Some(meant) = closest(&name.key, candidates) {
        message += &format!(". Did you mean `{meant}`?");
    }
    message
}
