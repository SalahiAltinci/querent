//! The statements that create, change and drop objects.

use querent_core::facts::Change;

use super::{Conflict, Ident, Name, Parser, What, is_serial};
use crate::{Dialect, token::Kind};

/// What `alter table` does, one after the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Part {
    AddColumn(Ident),
    /// Whether everything that needs it goes too.
    DropColumn(Ident, bool),
    RenameColumn(Ident, Ident),
    /// The table itself.
    Rename(Name),
    /// Whether it can be empty, and the like.
    ChangeColumn(Ident),
    ChangeType(Ident),
    /// The statement says how each value changes.
    ChangeValues(Ident),
    /// Of new rows only.
    SetDefault(Ident),
    AddConstraint,
    AddIndex,
    DropConstraint(Option<Ident>, bool),
    DropIndex(Option<Ident>),
    EmptyPartition(Ident),
    DropPartition(Ident),
    RowSecurity(bool),
    Triggers(bool),
    Owner,
    /// How MySQL keeps the rows.
    Engine(String),
    /// Without an effect on rows or rights.
    Other(&'static str),
}

/// What the words `create function` and the like stand for: something that later runs by itself or
/// decides what other statements mean.
pub(crate) const CODE: [&str; 9] = [
    "function",
    "procedure",
    "trigger",
    "rule",
    "policy",
    "package",
    "view",
    "aggregate",
    "synonym",
];

/// Other engines can keep the rows somewhere else, show those of another table, or forget them, as
/// `blackhole` does.
pub(crate) fn is_innodb(engine: &str) -> bool {
    engine.eq_ignore_ascii_case("innodb")
}

impl Parser<'_> {
    pub(super) fn definition(&mut self, first: &str) -> Option<What> {
        match first {
            "create" => self.create(),
            "alter" if self.eat("table") => self.alter_table(),
            "alter" => self.alter_other(),
            "drop" => self.drop_object(),
            "comment" => self.comment(),
            "grant" => self.rights("to"),
            "revoke" => self.rights("from"),
            "analyze" | "vacuum" | "optimize" => self.care(),
            "pragma" => self.pragma(),
            _ => None,
        }
    }

    fn if_not_exists(&mut self) -> bool {
        self.eat_all(&["if", "not", "exists"])
    }

    fn create(&mut self) -> Option<What> {
        let replaces = self.eat_all(&["or", "replace"]);
        let is_temporary = self.eat_all(&["global", "temporary"])
            || self.eat_all(&["private", "temporary"])
            || self.eat_one(&["temporary", "temp"]);
        self.eat("unlogged");
        if CODE.contains(&self.word())
            || self.word() == "editionable" && CODE.contains(&self.word_at(self.at + 1))
        {
            return self.create_code(replaces);
        }
        if replaces {
            return None;
        }
        if self.eat("table") {
            return self.create_table(is_temporary);
        }
        if is_temporary {
            return None;
        }
        if self.eat("sequence") {
            self.if_not_exists();
            let name = self.name()?;
            self.sequence_options()?;
            return Some(What::Named(name));
        }
        if self.eat("schema") {
            self.if_not_exists();
            self.ident()?;
            return Some(What::Plain);
        }
        if self.dialect == Dialect::Postgres && self.eat("type") {
            let name = self.name()?;
            self.need("as")?;
            self.need("enum")?;
            self.in_brackets(|parser| parser.need_kind(Kind::String))?;
            return Some(What::Named(name));
        }
        self.eat("unique");
        self.need("index")?;
        self.create_index()
    }

    fn sequence_options(&mut self) -> Option<()> {
        const OPTIONS: [&str; 20] = [
            "start",
            "with",
            "restart",
            "increment",
            "by",
            "minvalue",
            "maxvalue",
            "no",
            "cache",
            "nocache",
            "cycle",
            "nocycle",
            "order",
            "noorder",
            "nominvalue",
            "nomaxvalue",
            "as",
            "bigint",
            "integer",
            "smallint",
        ];
        while self.eat_one(&OPTIONS)
            || self.eat_sign(b'-')
            || self.need_kind(Kind::Number).is_some()
        {}
        Some(())
    }

    /// Only up to its name. What follows runs later.
    fn create_code(&mut self, replaces: bool) -> Option<What> {
        // One statement that hides another one.
        let has_more = self.tokens.iter().any(|token| token.is(b';'));
        if has_more && self.dialect == Dialect::Postgres {
            return None;
        }
        self.eat("editionable");
        let object = self.word().to_owned();
        self.at += 1;
        let mut words = object.clone();
        if object == "package" && self.eat("body") {
            words += " body";
        }
        self.if_not_exists();
        let name = self.name()?;
        self.scopes.push(Vec::new());
        // Whose rows it watches, or stands for.
        if matches!(&*object, "trigger" | "policy") {
            while !self.is_end() && self.word() != "on" {
                self.at += 1;
            }
            self.need("on")?;
            // A trigger of a whole schema or database.
            self.table(false)?;
        } else if object == "rule" {
            self.need("as")?;
            self.need("on")?;
            self.eat_one(&["select", "insert", "update", "delete"])
                .then_some(())?;
            self.need("to")?;
            self.table(false)?;
        }
        self.at = self.tokens.len();
        let verb = if replaces {
            "create or replace"
        } else {
            "create"
        };
        Some(What::Code {
            words: format!("{verb} {words}"),
            object,
            name,
        })
    }

    fn create_table(&mut self, is_temporary: bool) -> Option<What> {
        let if_missing = self.if_not_exists();
        self.scopes.push(Vec::new());
        self.table(false)?;
        let mut columns = Vec::new();
        if self.is_sign(b'(') && self.word_at(self.at + 1) != "select" {
            self.at += 1;
            loop {
                if !self.table_constraint()? {
                    columns.push(self.column_definition()?);
                }
                if !self.eat_sign(b',') {
                    break;
                }
            }
            self.need_sign(b')')?;
        }
        self.table_options()?;
        let has_columns = !columns.is_empty();
        if !has_columns {
            self.need("as")?;
            self.scopes.clear();
            let is_inside = self.eat_sign(b'(');
            self.query()?;
            if is_inside {
                self.need_sign(b')')?;
            }
        }
        Some(What::CreateTable {
            columns: has_columns.then_some(columns),
            if_missing,
            is_temporary,
        })
    }

    fn table_options(&mut self) -> Option<()> {
        loop {
            match self.dialect {
                Dialect::Mysql => {
                    self.eat("default");
                    let is_known = self.eat_one(&[
                        "engine",
                        "charset",
                        "collate",
                        "comment",
                        "auto_increment",
                        "row_format",
                    ]) || self.eat_all(&["character", "set"]);
                    if !is_known {
                        return Some(());
                    }
                    let is_engine = self.word_at(self.at - 1) == "engine";
                    self.eat_sign(b'=');
                    if is_engine {
                        is_innodb(&self.engine()?).then_some(())?;
                        self.eat_sign(b',');
                        continue;
                    }
                    matches!(
                        self.kind()?,
                        Kind::Word | Kind::String | Kind::Number | Kind::Quoted
                    )
                    .then_some(())?;
                    self.at += 1;
                    self.eat_sign(b',');
                }
                Dialect::Sqlite => {
                    if !self.eat("strict") && !self.eat_all(&["without", "rowid"]) {
                        return Some(());
                    }
                    self.eat_sign(b',');
                }
                Dialect::Postgres | Dialect::Oracle => {
                    if self.eat("tablespace") {
                        self.ident()?;
                    } else if self.eat_all(&["partition", "by"]) {
                        self.eat_one(&["range", "list", "hash"]).then_some(())?;
                        self.in_brackets(Self::expression)?;
                    } else if self.eat_all(&["on", "commit"]) {
                        self.eat_one(&["drop", "delete", "preserve"])
                            .then_some(())?;
                        self.eat("rows");
                    } else {
                        return Some(());
                    }
                }
            }
        }
    }

    fn engine(&mut self) -> Option<String> {
        let token = *self.tokens.get(self.at)?;
        let is_name = matches!(token.kind, Kind::Word | Kind::String | Kind::Quoted);
        let name = self.text[token.start..token.end].trim_matches(['\'', '`']);
        self.at += 1;
        is_name.then(|| name.to_owned())
    }

    fn reference(&mut self) -> Option<()> {
        let target = self.name()?;
        if self.is_sign(b'(') {
            self.in_brackets(|parser| parser.ident().map(drop))?;
        }
        // `truncate … cascade` asks no key what it says.
        self.followed.push((target.clone(), Change::Truncate));
        loop {
            if self.eat("on") {
                let change = match self.word() {
                    "delete" => Change::Delete,
                    "update" => Change::Update,
                    _ => return None,
                };
                self.at += 1;
                let follows = self.eat("cascade")
                    || self.eat_all(&["set", "null"])
                    || self.eat_all(&["set", "default"]);
                if follows {
                    self.followed.push((target.clone(), change));
                }
                (follows || self.eat("restrict") || self.eat_all(&["no", "action"]))
                    .then_some(())?;
            } else if !self.when_checked() {
                return Some(());
            }
        }
    }

    fn when_checked(&mut self) -> bool {
        self.eat_all(&["not", "valid"])
            || self.eat("deferrable")
            || self.eat_all(&["not", "deferrable"])
            || self.eat_all(&["initially", "deferred"])
            || self.eat_all(&["initially", "immediate"])
    }

    /// False when a column stands here.
    fn table_constraint(&mut self) -> Option<bool> {
        let begins = self.at;
        let is_named = self.eat("constraint");
        if is_named {
            self.ident()?;
        }
        let columns = |parser: &mut Self| parser.in_brackets(Self::index_part);
        if self.eat_all(&["primary", "key"]) {
            columns(self)?;
        } else if self.eat("unique") {
            self.eat_one(&["key", "index"]);
            if !self.is_sign(b'(') {
                self.ident()?;
            }
            columns(self)?;
        } else if self.eat_all(&["foreign", "key"]) {
            self.in_brackets(Self::own_column)?;
            self.need("references")?;
            self.reference()?;
        } else if self.word() == "check" && self.is_sign_at(self.at + 1, b'(') {
            self.at += 2;
            self.expression()?;
            self.need_sign(b')')?;
        } else if self.dialect == Dialect::Mysql && self.eat_one(&["key", "index"]) {
            if !self.is_sign(b'(') {
                self.ident()?;
            }
            columns(self)?;
        } else {
            self.at = begins;
            return (!is_named).then_some(false);
        }
        while self.when_checked() {}
        Some(true)
    }

    fn column_definition(&mut self) -> Option<Ident> {
        let name = self.ident()?;
        self.behind_column()?;
        Some(name)
    }

    /// The type of a column and everything behind it.
    fn behind_column(&mut self) -> Option<()> {
        const NO_TYPE: [&str; 9] = [
            "not",
            "null",
            "primary",
            "unique",
            "default",
            "references",
            "check",
            "constraint",
            "generated",
        ];
        let has_type = matches!(self.kind(), Some(Kind::Word | Kind::Quoted))
            && !NO_TYPE.contains(&self.word());
        if self.dialect == Dialect::Postgres && is_serial(self.word()) {
            self.at += 1;
        } else if has_type {
            self.type_name()?;
        } else if self.dialect != Dialect::Sqlite {
            return None;
        }
        loop {
            if self.eat("constraint") {
                self.ident()?;
            }
            let is_known = self.eat_all(&["not", "null"])
                || self.eat("null")
                || self.eat_all(&["primary", "key"])
                || self.eat_all(&["unique", "key"])
                || self.eat("unique")
                || self.eat_one(&["auto_increment", "autoincrement"])
                || self.eat_all(&["on", "update", "current_timestamp"])
                || self.when_checked();
            if is_known {
                continue;
            }
            if self.eat("default") {
                self.eat_all(&["on", "null"]);
                self.expression()?;
            } else if self.eat("references") {
                self.reference()?;
            } else if self.eat("check") {
                self.need_sign(b'(')?;
                self.expression()?;
                self.need_sign(b')')?;
            } else if self.eat("collate") {
                self.name()?;
            } else if self.dialect == Dialect::Mysql && self.eat("comment") {
                self.need_kind(Kind::String)?;
            } else if self.eat("generated") || self.dialect != Dialect::Postgres && self.eat("as") {
                if self.word_at(self.at - 1) == "generated" {
                    (self.eat("always") || self.eat_all(&["by", "default"])).then_some(())?;
                    self.eat_all(&["on", "null"]);
                    self.need("as")?;
                }
                if self.eat("identity") {
                    if self.eat_sign(b'(') {
                        self.sequence_options()?;
                        self.need_sign(b')')?;
                    }
                    continue;
                }
                self.need_sign(b'(')?;
                self.expression()?;
                self.need_sign(b')')?;
                self.eat_one(&["stored", "virtual"]);
            } else {
                return Some(());
            }
        }
    }

    /// A column or an expression of an index or a key.
    pub(super) fn index_part(&mut self) -> Option<()> {
        // The first letters of a column: `name(10)`.
        let is_beginning = self.dialect == Dialect::Mysql
            && self.is_sign_at(self.at + 1, b'(')
            && self.tokens.get(self.at + 2)?.kind == Kind::Number
            && self.is_sign_at(self.at + 3, b')');
        if is_beginning {
            self.own_column()?;
            self.at += 3;
        } else {
            self.expression()?;
        }
        // How PostgreSQL compares. Only an administrator can create another one.
        if self.word().ends_with("_ops") {
            self.at += 1;
        }
        self.eat_one(&["asc", "desc"]);
        self.eat_one(&["autoincrement"]);
        if self.eat("nulls") {
            self.eat_one(&["first", "last"]).then_some(())?;
        }
        Some(())
    }

    fn create_index(&mut self) -> Option<What> {
        self.eat("concurrently");
        self.if_not_exists();
        let name = match self.word() {
            "on" => None,
            _ => Some(self.name()?),
        };
        self.need("on")?;
        self.only();
        self.scopes.push(Vec::new());
        self.table(false)?;
        if self.eat("using") {
            self.eat_one(&["btree", "hash", "gin", "gist", "brin", "spgist"])
                .then_some(())?;
        }
        self.in_brackets(Self::index_part)?;
        if self.eat("include") {
            self.in_brackets(Self::own_column)?;
        }
        if self.eat("tablespace") {
            self.ident()?;
        }
        if self.eat("where") {
            self.expression()?;
        }
        if self.dialect == Dialect::Oracle {
            self.eat("online");
        }
        Some(What::CreateIndex(name))
    }

    fn alter_table(&mut self) -> Option<What> {
        self.eat_all(&["if", "exists"]);
        self.only();
        self.scopes.push(Vec::new());
        self.table(false)?;
        let mut parts = Vec::new();
        loop {
            self.part(&mut parts)?;
            if !self.eat_sign(b',') {
                break;
            }
        }
        Some(What::Alter(parts))
    }

    fn part(&mut self, parts: &mut Vec<Part>) -> Option<()> {
        let verb = self.word().to_owned();
        self.at += 1;
        let part = match &*verb {
            "add" => return self.add_part(parts),
            "drop" => return self.drop_part(parts),
            "rename" => self.rename_part()?,
            "alter" => {
                self.eat("column");
                self.alter_column()?
            }
            "modify" if self.dialect == Dialect::Oracle => {
                if self.eat_sign(b'(') {
                    loop {
                        parts.push(self.modified_column()?);
                        if !self.eat_sign(b',') {
                            break;
                        }
                    }
                    return self.need_sign(b')');
                }
                self.modified_column()?
            }
            "modify" if self.dialect == Dialect::Mysql => {
                self.eat("column");
                let column = self.column_definition()?;
                self.own(&column);
                self.position()?;
                Part::ChangeType(column)
            }
            "change" if self.dialect == Dialect::Mysql => {
                self.eat("column");
                let old = self.ident()?;
                self.own(&old);
                let new = self.column_definition()?;
                self.position()?;
                if old != new {
                    parts.push(Part::RenameColumn(old, new.clone()));
                }
                Part::ChangeType(new)
            }
            "enable" | "disable" if self.dialect == Dialect::Postgres => {
                let is_on = verb == "enable";
                if self.eat_all(&["row", "level", "security"]) {
                    Part::RowSecurity(is_on)
                } else {
                    self.eat_one(&["always", "replica"]);
                    self.eat_one(&["trigger", "rule"]).then_some(())?;
                    if !self.eat_one(&["all", "user"]) {
                        self.ident()?;
                    }
                    Part::Triggers(is_on)
                }
            }
            "force" if self.eat_all(&["row", "level", "security"]) => Part::RowSecurity(true),
            "no" if self.eat_all(&["force", "row", "level", "security"]) => {
                Part::RowSecurity(false)
            }
            "owner" => {
                self.need("to")?;
                self.ident()?;
                Part::Owner
            }
            "validate" => {
                self.need("constraint")?;
                self.ident()?;
                Part::Other("check a constraint")
            }
            "truncate" => {
                self.need("partition")?;
                let partition = self.ident()?;
                Part::EmptyPartition(partition)
            }
            "engine" if self.dialect == Dialect::Mysql => {
                self.eat_sign(b'=');
                Part::Engine(self.engine()?)
            }
            _ => return None,
        };
        parts.push(part);
        Some(())
    }

    /// A name that has to be a column of the table.
    fn own(&mut self, name: &Ident) {
        self.columns.push(super::ColumnUse {
            name: name.clone(),
            tables: vec![0],
        });
    }

    /// Where MySQL puts a column.
    fn position(&mut self) -> Option<()> {
        if self.eat("after") {
            self.ident()?;
        } else {
            self.eat("first");
        }
        Some(())
    }

    fn add_part(&mut self, parts: &mut Vec<Part>) -> Option<()> {
        let is_index = self.dialect == Dialect::Mysql
            && (matches!(self.word(), "index" | "key")
                || self.word() == "unique" && matches!(self.word_at(self.at + 1), "index" | "key"));
        if self.table_constraint()? {
            parts.push(match is_index {
                true => Part::AddIndex,
                false => Part::AddConstraint,
            });
            return Some(());
        }
        if self.dialect != Dialect::Postgres && self.eat_sign(b'(') {
            loop {
                parts.push(Part::AddColumn(self.column_definition()?));
                if !self.eat_sign(b',') {
                    break;
                }
            }
            return self.need_sign(b')');
        }
        self.eat("column");
        self.if_not_exists();
        parts.push(Part::AddColumn(self.column_definition()?));
        if self.dialect == Dialect::Mysql {
            self.position()?;
        }
        Some(())
    }

    fn drop_part(&mut self, parts: &mut Vec<Part>) -> Option<()> {
        let if_exists = |parser: &mut Self| parser.eat_all(&["if", "exists"]);
        let part = if self.eat("constraint") {
            if_exists(self);
            let name = self.ident()?;
            Part::DropConstraint(Some(name), self.with_what_needs_it())
        } else if self.eat_all(&["primary", "key"]) {
            Part::DropConstraint(None, self.with_what_needs_it())
        } else if self.eat_all(&["foreign", "key"]) {
            Part::DropConstraint(Some(self.ident()?), false)
        } else if self.dialect == Dialect::Mysql && self.eat_one(&["index", "key"]) {
            Part::DropIndex(Some(self.ident()?))
        } else if self.eat("partition") {
            Part::DropPartition(self.ident()?)
        } else if self.dialect == Dialect::Oracle && self.eat_sign(b'(') {
            let mut columns = Vec::new();
            loop {
                let column = self.ident()?;
                self.own(&column);
                columns.push(column);
                if !self.eat_sign(b',') {
                    break;
                }
            }
            self.need_sign(b')')?;
            let cascade = self.with_what_needs_it();
            let columns = columns.into_iter();
            parts.extend(columns.map(|column| Part::DropColumn(column, cascade)));
            return Some(());
        } else {
            self.eat("column");
            if_exists(self);
            let column = self.ident()?;
            self.own(&column);
            Part::DropColumn(column, self.with_what_needs_it())
        };
        parts.push(part);
        Some(())
    }

    /// `cascade`, which drops views, keys and the like of other tables.
    fn with_what_needs_it(&mut self) -> bool {
        if !self.eat("cascade") {
            self.eat("restrict");
            return false;
        }
        if self.dialect == Dialect::Oracle {
            self.eat("constraints");
        }
        true
    }

    fn rename_part(&mut self) -> Option<Part> {
        if self.eat_one(&["to", "as"]) {
            return Some(Part::Rename(self.name()?));
        }
        if self.eat_one(&["constraint", "index", "key"]) {
            self.ident()?;
            self.need("to")?;
            self.ident()?;
            return Some(Part::Other("rename a constraint or index"));
        }
        let has_word = self.eat("column");
        let begins = self.at;
        let old = self.ident()?;
        if self.dialect == Dialect::Mysql && !has_word && self.word() != "to" {
            self.at = begins;
            return Some(Part::Rename(self.name()?));
        }
        self.need("to")?;
        self.own(&old);
        Some(Part::RenameColumn(old, self.ident()?))
    }

    fn alter_column(&mut self) -> Option<Part> {
        let column = self.ident()?;
        self.own(&column);
        if self.eat("type") || self.eat_all(&["set", "data", "type"]) {
            self.type_name()?;
            if self.eat("collate") {
                self.name()?;
            }
            let has_values = self.eat("using");
            if has_values {
                self.expression()?;
            }
            return Some(match has_values {
                true => Part::ChangeValues(column),
                false => Part::ChangeType(column),
            });
        }
        if self.eat_all(&["set", "default"]) {
            self.expression()?;
            return Some(Part::SetDefault(column));
        }
        if self.eat_all(&["drop", "default"]) || self.eat_all(&["drop", "identity"]) {
            return Some(Part::SetDefault(column));
        }
        let is_known =
            self.eat_all(&["set", "not", "null"]) || self.eat_all(&["drop", "not", "null"]);
        is_known.then_some(Part::ChangeColumn(column))
    }

    fn modified_column(&mut self) -> Option<Part> {
        let column = self.ident()?;
        self.own(&column);
        // `modify a not null` has no type.
        let has_type = !matches!(self.word(), "not" | "null" | "default");
        if has_type {
            self.behind_column()?;
        } else if self.eat("default") {
            self.expression()?;
        } else {
            self.eat("not");
            self.need("null")?;
        }
        Some(match has_type {
            true => Part::ChangeType(column),
            false => Part::ChangeColumn(column),
        })
    }

    fn alter_other(&mut self) -> Option<What> {
        if self.eat("sequence") {
            self.eat_all(&["if", "exists"]);
            self.name()?;
            self.sequence_options()?;
            return Some(What::Plain);
        }
        if self.eat("index") {
            self.eat_all(&["if", "exists"]);
            self.name()?;
            self.eat_all(&["rename", "to"]).then_some(())?;
            self.ident()?;
            return Some(What::Plain);
        }
        self.need("type")?;
        self.name()?;
        if self.eat_all(&["add", "value"]) {
            self.if_not_exists();
            self.need_kind(Kind::String)?;
            if self.eat_one(&["before", "after"]) {
                self.need_kind(Kind::String)?;
            }
        } else {
            self.eat_all(&["rename", "value"]).then_some(())?;
            self.need_kind(Kind::String)?;
            self.need("to")?;
            self.need_kind(Kind::String)?;
        }
        Some(What::Plain)
    }

    fn drop_object(&mut self) -> Option<What> {
        const OBJECTS: [&str; 17] = [
            "table",
            "index",
            "view",
            "sequence",
            "type",
            "schema",
            "function",
            "procedure",
            "trigger",
            "rule",
            "policy",
            "domain",
            "extension",
            "synonym",
            "role",
            "user",
            "database",
        ];
        let mut object = String::new();
        if self.eat("materialized") {
            object += "materialized ";
        }
        OBJECTS.contains(&self.word()).then_some(())?;
        let kind = self.word().to_owned();
        object += &kind;
        self.at += 1;
        self.eat("concurrently");
        self.eat_all(&["if", "exists"]);
        let mut names = Vec::new();
        loop {
            names.push(self.name()?);
            if matches!(&*kind, "function" | "procedure") && self.eat_sign(b'(') {
                if !self.is_sign(b')') {
                    self.list(Self::type_name)?;
                }
                self.need_sign(b')')?;
            }
            if !self.eat_sign(b',') {
                break;
            }
        }
        // They matter only to what is dropped.
        self.types.clear();
        if matches!(&*kind, "trigger" | "rule" | "policy" | "index") && self.eat("on") {
            self.name()?;
        }
        let cascade = self.eat("cascade");
        match cascade {
            true if self.dialect == Dialect::Oracle => {
                self.eat("constraints");
            }
            true => {}
            false => {
                self.eat("restrict");
            }
        }
        if self.dialect == Dialect::Oracle {
            self.eat("purge");
        }
        Some(What::Drop {
            object,
            names,
            cascade,
        })
    }

    fn comment(&mut self) -> Option<What> {
        self.need("on")?;
        self.eat("materialized");
        self.eat_one(&[
            "table",
            "column",
            "view",
            "index",
            "schema",
            "type",
            "sequence",
            "constraint",
            "trigger",
            "domain",
        ])
        .then_some(())?;
        self.name()?;
        if self.eat("on") {
            self.name()?;
        }
        self.need("is")?;
        if !self.eat("null") {
            self.need_kind(Kind::String)?;
        }
        Some(What::Comment)
    }

    /// `grant select on a to b`. The words say all of it, because everything counts.
    fn rights(&mut self, preposition: &str) -> Option<What> {
        const RIGHTS: [&str; 14] = [
            "select",
            "insert",
            "update",
            "delete",
            "truncate",
            "references",
            "trigger",
            "usage",
            "execute",
            "create",
            "connect",
            "temporary",
            "index",
            "alter",
        ];
        let mut words = vec![match preposition {
            "to" => "grant".to_owned(),
            _ => "revoke".to_owned(),
        }];
        if preposition == "from" && self.eat_all(&["grant", "option", "for"]) {
            words.push("the right to pass on".to_owned());
        }
        if self.eat("all") {
            self.eat("privileges");
            words.push("ALL".to_owned());
        } else {
            let mut rights = Vec::new();
            loop {
                RIGHTS.contains(&self.word()).then_some(())?;
                rights.push(self.word().to_owned());
                self.at += 1;
                if self.is_sign(b'(') {
                    self.in_brackets(|parser| parser.ident().map(drop))?;
                }
                if !self.eat_sign(b',') {
                    break;
                }
            }
            words.push(rights.join(", "));
        }
        self.need("on")?;
        words.push("on".to_owned());
        if self.eat("all") {
            self.eat_one(&["tables", "sequences", "functions"])
                .then_some(())?;
            words.push(format!("ALL {}", self.word_at(self.at - 1)));
            self.need("in")?;
            self.need("schema")?;
            words.push("in".to_owned());
        } else {
            for object in [
                "table", "sequence", "schema", "function", "database", "type",
            ] {
                if self.word() == object {
                    self.at += 1;
                    words.push(object.to_owned());
                    break;
                }
            }
        }
        words.push(self.shown_names()?);
        self.need(preposition)?;
        words.push(preposition.to_owned());
        words.push(self.shown_names()?);
        if self.eat_all(&["with", "grant", "option"]) {
            words.push("who can pass it on".to_owned());
        }
        self.eat_one(&["cascade", "restrict"]);
        Some(What::Said(words.join(" ")))
    }

    fn shown_names(&mut self) -> Option<String> {
        let mut names = Vec::new();
        loop {
            // `public` and `'app'@'%'`
            let token = *self.tokens.get(self.at)?;
            names.push(match token.kind {
                Kind::String if self.dialect == Dialect::Mysql => {
                    let text = &self.text[token.start..token.end];
                    self.at += 1;
                    if self.kind() == Some(Kind::Param) {
                        self.at += 1;
                    }
                    vec![text.trim_matches('\'').to_owned()]
                }
                Kind::Word if self.word() == "public" => {
                    self.at += 1;
                    vec!["PUBLIC".to_owned()]
                }
                _ => self.name()?.into_iter().map(|part| part.shown).collect(),
            });
            if !self.eat_sign(b',') {
                return Some(crate::action::list(&names));
            }
        }
    }

    /// `analyze a, b`
    fn care(&mut self) -> Option<What> {
        self.eat("table");
        self.eat_one(&["verbose", "full"]);
        self.scopes.push(Vec::new());
        if !self.is_end() {
            self.list(|parser| parser.table(false).map(drop))?;
        } else if self.dialect == Dialect::Postgres {
            // Every table of the database, which nobody has looked at.
            return None;
        }
        Some(What::Care)
    }

    fn pragma(&mut self) -> Option<What> {
        self.name()?;
        if self.eat_sign(b'=') {
            self.eat_sign(b'-');
            matches!(self.kind()?, Kind::Word | Kind::Number | Kind::String).then_some(())?;
            self.at += 1;
        }
        Some(What::Plain)
    }
}

impl Conflict {
    pub fn verb(self) -> &'static str {
        match self {
            Self::None => "insert",
            Self::Update => "insert or update",
            Self::Replace => "insert or replace",
        }
    }
}
