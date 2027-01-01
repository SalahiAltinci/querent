//! What a database contains. Names are stored exactly as the database stores them, without
//! quotes.
//!
//! When you build one of these types, end it with `..Default::default()`, so that another task
//! can add a field without breaking your code.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Catalog {
    /// Name and version of the server, for people, for example `PostgreSQL 18.1`.
    pub server: String,
    /// Schemas in which the database looks for a name without a schema, in this order.
    pub default_schemas: Vec<String>,
    /// Whether tables, and schemas, whose names differ only in capitals are different ones. Only for
    /// a kind of database where that depends on the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_names: Option<bool>,
    /// What this database user may not read, in words for people, for example `triggers`. The
    /// catalog has nothing of these kinds, although there may be some.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
    /// What people have defined so that their own functions run without being named: the signs of
    /// operators, such as `=`, and `cast`. Without those of extensions in C, which only an
    /// administrator can install. Only PostgreSQL has them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden_calls: Vec<String>,
    pub schemas: Vec<Schema>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Schema {
    pub name: String,
    /// Belongs to the database itself, such as `pg_catalog`.
    #[serde(skip_serializing_if = "is_false")]
    pub system: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<Relation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub routines: Vec<Routine>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<Type>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sequences: Vec<Sequence>,
}

/// Anything that can stand after `from`, apart from functions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Relation {
    pub name: String,
    pub kind: RelationKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// What the database last counted or guessed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_estimate: Option<u64>,
    /// The schema and name of the partitioned table that this one is a part of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partition_of: Option<(String, String)>,
    pub columns: Vec<RelationColumn>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_key: Option<Key>,
    /// Unique constraints, without the primary key and without mere unique indexes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unique_keys: Vec<Key>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub foreign_keys: Vec<ForeignKey>,
    /// All indexes, also those behind a primary key or unique constraint.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<Index>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Check>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<Trigger>,
    /// What the server does instead of a statement on this table, or besides it. Only PostgreSQL
    /// has rules. That of a view is its definition and isn't here.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    /// Functions of people that run when rows change, besides those of triggers and rules: in
    /// defaults, checks, policies and indexes. Only where the server tells it, as PostgreSQL does.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<String>,
    /// Something else keeps the rows, and has triggers and rules of its own that aren't here: a
    /// synonym, a virtual table, or a table whose children share its rows.
    #[serde(skip_serializing_if = "is_false")]
    pub indirect: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RelationKind {
    #[default]
    Table,
    PartitionedTable,
    ForeignTable,
    View,
    MaterializedView,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RelationColumn {
    pub name: String,
    /// As the database spells it, for example `numeric(10,2)`.
    #[serde(rename = "type")]
    pub type_name: String,
    pub nullable: bool,
    /// The expression that fills the column when no value is given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// The expression of a column that is always computed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// A column that the database numbers itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Identity {
    Always,
    ByDefault,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Key {
    /// Some databases have keys without a name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub columns: Vec<String>,
}

/// `columns[i]` points to `target_columns[i]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForeignKey {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub target_schema: String,
    pub target_relation: String,
    pub target_columns: Vec<String>,
    /// In the words of SQL, for example `CASCADE`. `None` when the database does nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_update: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_delete: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Index {
    pub name: String,
    pub unique: bool,
    pub parts: Vec<IndexPart>,
    /// The kind of index, for example `btree`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// The condition of an index that covers only some rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IndexPart {
    /// The name of a column.
    Column(String),
    /// SQL, for example `lower(name)`.
    Expression(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Check {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub expression: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Trigger {
    pub name: String,
    /// When it runs and what it does, in the words of SQL, for example
    /// `BEFORE INSERT OR UPDATE FOR EACH ROW EXECUTE FUNCTION touch()`.
    pub action: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Rule {
    pub name: String,
    /// What it stands for and what it does, for example `ON INSERT DO ALSO delete from a`.
    pub action: String,
}

/// A function, a procedure, or something that is called the same way.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Routine {
    pub name: String,
    /// The package that it is a part of. A call names both.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    pub kind: RoutineKind,
    pub arguments: Vec<Argument>,
    /// The type of the result as the database spells it, also `SETOF text` or `TABLE(...)`.
    /// `None` for procedures.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returns: Option<String>,
    /// Tells routines of the same name apart. It goes into [`ObjectPath::signature`] as it is,
    /// so its form is up to the driver. Empty where names can't be shared.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RoutineKind {
    #[default]
    Function,
    Procedure,
    Aggregate,
    Window,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Argument {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub type_name: String,
    pub mode: ArgumentMode,
    /// A call may leave it out.
    #[serde(skip_serializing_if = "is_false")]
    pub has_default: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArgumentMode {
    #[default]
    In,
    Out,
    InOut,
    Variadic,
    /// A column of the table that the function returns.
    Table,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Type {
    pub name: String,
    pub kind: TypeKind,
    /// The values of an enum, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    /// The fields of a composite type.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<RelationColumn>,
    /// The type below a domain or a range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TypeKind {
    Enum,
    Composite,
    Domain,
    Range,
    #[default]
    Other,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Sequence {
    pub name: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    /// The relation and column that it numbers, in the same schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// Names one object, to ask for its definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectPath {
    pub kind: ObjectKind,
    pub schema: String,
    pub name: String,
    /// The table of an index or trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
    /// For routines, [`Routine::signature`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ObjectKind {
    /// A table or view of any kind.
    Relation,
    Routine,
    Type,
    Sequence,
    Index,
    Trigger,
}

impl ObjectPath {
    pub fn new(kind: ObjectKind, schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            kind,
            schema: schema.into(),
            name: name.into(),
            relation: None,
            signature: None,
        }
    }
}

fn is_false(value: &bool) -> bool {
    !value
}
