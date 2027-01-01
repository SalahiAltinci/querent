//! What a database says about the names of a statement, before a person is asked for it. A driver
//! has a short list of what makes a table simple: then a change of its rows does what it says and
//! nothing else. Whatever isn't on the list makes the table doubtful, also what nobody has thought
//! of yet. So a mistake costs a warning, and never a wrong promise.

/// The name of a table or type, as the database would take it from a statement.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ObjectName {
    /// `None` when the database has to look for it.
    pub schema: Option<String>,
    pub name: String,
}

/// The names of a few statements.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Question {
    pub tables: Vec<ObjectName>,
    pub types: Vec<ObjectName>,
    pub sequences: Vec<ObjectName>,
    /// Without schemas. They look like columns or like functions of the database, and a function
    /// of somebody could have the same name.
    pub routines: Vec<String>,
}

/// The answers, each list in the order of the question.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// `None` for a table that isn't there, or that this login can't see.
    pub tables: Vec<Option<TableFacts>>,
    /// Why a value of this type can run something, or why nobody knows.
    pub types: Vec<Option<Doubt>>,
    /// Whether it is a sequence.
    pub sequences: Vec<bool>,
    /// Those of the question that somebody has defined, in any schema.
    pub routines: Vec<String>,
    /// Why no change of rows is what it looks like in this database.
    pub doubt: Option<Doubt>,
    /// The same for statements that create, change or drop something.
    pub definition_doubt: Option<Doubt>,
    /// `Orders` and `orders` are the same table.
    pub ignores_case: bool,
    /// Where a new table goes.
    pub new_schema: String,
}

/// Why something isn't simple, in words that follow a name: `has rules`. Never with a name or a
/// text from the database, because it stands on the screen on which a person decides.
pub type Doubt = &'static str;

/// Of a type: nothing has this name where the database looks for it.
pub const NO_TYPE: Doubt = "isn't a type that this login can see";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableFacts {
    /// Both as the database has them.
    pub schema: String,
    pub name: String,
    pub columns: Vec<String>,
    /// Those that can change although no statement names them: computed from others, or set to the
    /// time of the change.
    pub also_change: Vec<String>,
    /// `None` when the table is simple.
    pub doubt: Option<Doubt>,
    /// Changes that run a trigger.
    pub triggers: Vec<Change>,
    /// Keys of other tables that lead here.
    pub referred_by: Vec<Reference>,
    /// A rollback leaves what was changed in it.
    pub keeps_changes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Insert,
    Update,
    Delete,
    Truncate,
}

/// A right that the login lacks, so that no table can be proven simple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingRight {
    pub name: String,
    /// The statement with which an administrator gives it.
    pub grant: String,
}

/// A foreign key, seen from the table that it leads to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reference {
    /// The table that has the key.
    pub schema: String,
    pub name: String,
    pub columns: Vec<String>,
    pub target_columns: Vec<String>,
    pub on_delete: FollowUp,
    pub on_update: FollowUp,
}

/// What becomes of the rows that refer to one that goes or changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FollowUp {
    /// The database refuses the change instead.
    #[default]
    Nothing,
    Cascade,
    /// They lose the reference, or get the default.
    Set,
}

impl ObjectName {
    pub fn of(schema: &str, name: &str) -> Self {
        Self {
            schema: Some(schema.to_owned()),
            name: name.to_owned(),
        }
    }
}

impl Facts {
    /// For a driver that can't be asked.
    pub fn unknown(question: &Question) -> Self {
        const WHY: Doubt = "can't be asked what runs besides";
        Self {
            tables: vec![None; question.tables.len()],
            types: vec![Some(WHY); question.types.len()],
            sequences: vec![false; question.sequences.len()],
            doubt: Some(WHY),
            definition_doubt: Some(WHY),
            ..Self::default()
        }
    }
}
