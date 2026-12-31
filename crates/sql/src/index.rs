//! Finds things in a catalog by name, without going through all of it.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use querent_core::{
    DatabaseKind,
    catalog::{Catalog, Relation, Routine, Schema},
};

use crate::{Dialect, parse::Name};

/// A table or view: the index of its schema, and its index there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct RelationId(u32, u32);

/// A catalog, prepared for questions. It takes some milliseconds to make for a large database,
/// so keep it as long as the catalog stays the same.
pub struct Index {
    catalog: Arc<Catalog>,
    pub(crate) dialect: Dialect,
    /// By [`Dialect::catalog_key`]. Several can have the same, see [`Index::pick`].
    schemas: HashMap<String, Vec<u32>>,
    relations: HashMap<String, Vec<RelationId>>,
    routines: HashMap<String, Vec<(u32, u32)>>,
    /// Sequences and types, in lower case. PostgreSQL can select from a sequence.
    others: HashSet<String>,
    /// All relations in lower case, to find those with other capitals.
    lower: HashSet<String>,
    /// Where the database looks for names without a schema, in order.
    search: Vec<u32>,
    /// All of `default_schemas` are in the catalog.
    search_is_known: bool,
    /// The tables whose foreign keys point to a table.
    referrers: HashMap<RelationId, Vec<RelationId>>,
}

/// What a name in `from` means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lookup {
    Found(RelationId),
    /// The catalog can't tell, for example because the name belongs to the system.
    Unsure,
    Missing,
}

/// No name has such a character.
fn member_key(package: &str, name: &str) -> String {
    format!("{package}\0{name}")
}

impl Index {
    /// `None` for a database without SQL.
    pub fn new(catalog: Arc<Catalog>, kind: DatabaseKind) -> Option<Self> {
        let dialect = Dialect::of(kind)?;
        let mut index = Self {
            dialect,
            schemas: HashMap::new(),
            relations: HashMap::new(),
            routines: HashMap::new(),
            others: HashSet::new(),
            lower: HashSet::new(),
            search: Vec::new(),
            search_is_known: true,
            referrers: HashMap::new(),
            catalog: Arc::clone(&catalog),
        };
        for (number, schema) in (0..).zip(&catalog.schemas) {
            let same = index.schemas.entry(dialect.catalog_key(&schema.name));
            same.or_default().push(number);
            for (at, relation) in (0..).zip(&schema.relations) {
                let key = dialect.catalog_key(&relation.name);
                index.lower.insert(relation.name.to_lowercase());
                let same = index.relations.entry(key).or_default();
                same.push(RelationId(number, at));
            }
            for (at, routine) in (0..).zip(&schema.routines) {
                // A member of a package is found by the names of both.
                let key = match &routine.package {
                    Some(package) => member_key(
                        &dialect.catalog_key(package),
                        &dialect.catalog_key(&routine.name),
                    ),
                    None => dialect.catalog_key(&routine.name),
                };
                index.routines.entry(key).or_default().push((number, at));
            }
            let types = schema.types.iter().map(|found| &found.name);
            let sequences = schema.sequences.iter().map(|found| &found.name);
            let names = types.chain(sequences);
            index.others.extend(names.map(|name| name.to_lowercase()));
        }
        for name in &catalog.default_schemas {
            match index.schema_number(&dialect.catalog_key(name), name) {
                Some(number) => index.search.push(number),
                None => index.search_is_known = false,
            }
        }
        for (number, schema) in (0..).zip(&catalog.schemas) {
            for (at, relation) in (0..).zip(&schema.relations) {
                for key in &relation.foreign_keys {
                    if let Some(target) = index.exact(&key.target_schema, &key.target_relation) {
                        let referrers = index.referrers.entry(target).or_default();
                        referrers.push(RelationId(number, at));
                    }
                }
            }
        }
        Some(index)
    }

    /// For a session that looks for names in another schema than the one that has loaded the
    /// catalog.
    pub fn looking_in(mut self, schema: &str) -> Self {
        let number = self.schema_number(&self.dialect.catalog_key(schema), schema);
        self.search_is_known = number.is_some();
        self.search = number.into_iter().collect();
        self
    }

    pub fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    pub(crate) fn schema(&self, id: RelationId) -> &Schema {
        &self.catalog.schemas[id.0 as usize]
    }

    pub(crate) fn relation(&self, id: RelationId) -> &Relation {
        &self.schema(id).relations[id.1 as usize]
    }

    /// Whether tables whose names differ only in capitals are two. `None` if nobody knows.
    pub(crate) fn exact_names(&self) -> Option<bool> {
        self.dialect.is_exact().or(self.catalog.exact_names)
    }

    /// Of those whose names have the same key, the one that `text` means. What is written in the
    /// same way comes first. Otherwise there must be no doubt: a wrong table is worse than none.
    fn pick<'n, T: Copy>(&self, same: &[T], text: &str, name: impl Fn(T) -> &'n str) -> Option<T> {
        if let Some(found) = same.iter().find(|one| name(**one) == text) {
            return Some(*found);
        }
        match same {
            [one] if self.exact_names() != Some(true) => Some(*one),
            _ => None,
        }
    }

    fn schema_number(&self, key: &str, text: &str) -> Option<u32> {
        let same = self.schemas.get(key)?;
        self.pick(same, text, |number| {
            &self.catalog.schemas[number as usize].name
        })
    }

    /// A relation by the names that the catalog or the server itself uses.
    pub(crate) fn exact(&self, schema: &str, relation: &str) -> Option<RelationId> {
        let number = self.schema_number(&self.dialect.catalog_key(schema), schema)?;
        self.in_schema(number, &self.dialect.catalog_key(relation), relation)
    }

    fn in_schema(&self, schema: u32, key: &str, text: &str) -> Option<RelationId> {
        let same = self.relations.get(key)?;
        let same: Vec<RelationId> = same.iter().filter(|id| id.0 == schema).copied().collect();
        self.pick(&same, text, |id| &self.relation(id).name)
    }

    pub(crate) fn find_schema(&self, name: &Name) -> Option<&Schema> {
        let number = self.schema_number(&name.key, &name.text)?;
        self.catalog.schemas.get(number as usize)
    }

    /// Whether names in this schema work without its name in front.
    pub(crate) fn is_searched(&self, schema: &Schema) -> bool {
        self.schema_number(&self.dialect.catalog_key(&schema.name), &schema.name)
            .is_some_and(|number| self.search.contains(&number))
    }

    /// Whether the name of this relation is enough to find it, and not another one.
    pub(crate) fn is_visible(&self, id: RelationId) -> bool {
        let name = &self.relation(id).name;
        let key = self.dialect.catalog_key(name);
        let first = self
            .search
            .iter()
            .find_map(|&schema| self.in_schema(schema, &key, name));
        first == Some(id)
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = (RelationId, &Schema, &Relation)> {
        let schemas = (0..).zip(&self.catalog.schemas);
        schemas.flat_map(|(number, schema)| {
            let relations = (0..).zip(&schema.relations);
            relations.map(move |(at, relation)| (RelationId(number, at), schema, relation))
        })
    }

    pub(crate) fn referrers(&self, id: RelationId) -> &[RelationId] {
        self.referrers.get(&id).map_or(&[], Vec::as_slice)
    }

    /// Everything of this name that can stand in `from`, in all schemas.
    pub(crate) fn namesakes(&self, key: &str) -> &[RelationId] {
        self.relations.get(key).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn lookup(&self, path: &[Name]) -> Lookup {
        match path {
            [name] => self.lookup_name(name),
            [schema, name] => {
                let Some(number) = self.schema_number(&schema.key, &schema.text) else {
                    // It may exist, but nobody may see it.
                    return Lookup::Unsure;
                };
                match self.in_schema(number, &name.key, &name.text) {
                    Some(id) => Lookup::Found(id),
                    None if self.catalog.schemas[number as usize].system => Lookup::Unsure,
                    None if self.can_be_something_else(name) => Lookup::Unsure,
                    None => Lookup::Missing,
                }
            }
            _ => Lookup::Unsure,
        }
    }

    fn lookup_name(&self, name: &Name) -> Lookup {
        let found = self
            .search
            .iter()
            .find_map(|&schema| self.in_schema(schema, &name.key, &name.text));
        if let Some(id) = found {
            return Lookup::Found(id);
        }
        let elsewhere = self.relations.contains_key(&name.key);
        if elsewhere
            || !self.search_is_known
            || self.search.is_empty()
            || self.can_be_something_else(name)
        {
            // The session may look in other schemas than the one that loaded the catalog.
            return Lookup::Unsure;
        }
        Lookup::Missing
    }

    /// Objects of the system, synonyms, and what else can be selected from.
    fn can_be_something_else(&self, name: &Name) -> bool {
        let lower = name.key.to_lowercase();
        if self.others.contains(&lower) || self.dialect.only_computes(&lower) {
            return true;
        }
        match self.dialect {
            // The catalog has no synonyms.
            Dialect::Oracle => true,
            Dialect::Postgres => lower.starts_with("pg_"),
            Dialect::Mysql => lower == "dual",
            Dialect::Sqlite => {
                ["sqlite_", "pragma_", "json", "fts", "rtree"]
                    .iter()
                    .any(|prefix| lower.starts_with(prefix))
                    || matches!(
                        lower.as_str(),
                        "dbstat" | "bytecode" | "tables_used" | "carray"
                    )
            }
        }
    }

    /// The same name with other capitals, which PostgreSQL and Oracle take for another one.
    pub(crate) fn with_other_capitals(&self, name: &Name) -> Option<&str> {
        let lower = name.key.to_lowercase();
        if !self.lower.contains(&lower) {
            return None;
        }
        self.all()
            .map(|(_, _, relation)| relation.name.as_str())
            .find(|found| found.to_lowercase() == lower)
    }

    pub(crate) fn routines(&self, path: &[Name]) -> Vec<(&Schema, &Routine)> {
        // `package.f` looks like `schema.f`, and `schema.package.f` is possible too.
        let (schema, key) = match path {
            [name] => (None, name.key.clone()),
            [schema, name] if self.schemas.contains_key(&schema.key) => {
                (Some(schema), name.key.clone())
            }
            [package, name] => (None, member_key(&package.key, &name.key)),
            [schema, package, name] => (Some(schema), member_key(&package.key, &name.key)),
            _ => return Vec::new(),
        };
        let number = schema.and_then(|schema| self.schema_number(&schema.key, &schema.text));
        if schema.is_some() && number.is_none() {
            return Vec::new();
        }
        let same = self.routines.get(&key).into_iter().flatten();
        same.filter(|(found, _)| number.is_none_or(|number| number == *found))
            .map(|&(schema, at)| {
                let schema = &self.catalog.schemas[schema as usize];
                (schema, &schema.routines[at as usize])
            })
            .collect()
    }

    pub(crate) fn has_routine(&self, key: &str) -> bool {
        self.routines.contains_key(key)
    }
}
