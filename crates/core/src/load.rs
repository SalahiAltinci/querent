//! Rows that go from a file into a table.

use serde::{Deserialize, Serialize};

use crate::Error;

/// Where the rows go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadTarget {
    /// The table as it is written in a statement, with its schema and quotes.
    pub table: String,
    /// As the catalog has it. Empty when it is up to the database.
    pub schema: String,
    /// Only the name of the table, as the catalog has it.
    pub name: String,
    /// In the order of the values in each row.
    pub columns: Vec<LoadColumn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadColumn {
    /// As the catalog has it.
    pub name: String,
    /// As it is written in a statement.
    pub written: String,
    /// As the catalog spells it, for example `numeric(10,2)`.
    pub type_name: String,
}

/// The values of a row as texts, in the forms that `querent_sql::fit` writes. `None` is NULL.
pub type LoadRow = Vec<Option<String>>;

/// What a column makes of a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Converted {
    /// As a result would show it.
    pub stored: Option<String>,
    /// The same for the type without its limits, such as `numeric` for `numeric(5,2)`, where the
    /// database can tell. If that is something else, the limits have changed the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlimited: Option<String>,
}

/// Why rows were not taken. Some of them can be in the table all the same, so whoever asked has
/// to go back to where they were before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadError {
    /// In a box, because errors are large and this one travels far.
    pub error: Box<Error>,
    /// The row that is the reason, counted from 0, when the database tells.
    pub row: Option<usize>,
    /// The name of the column that is the reason, when the database tells it.
    pub column: Option<String>,
}

impl From<Error> for LoadError {
    fn from(error: Error) -> Self {
        Self {
            error: Box::new(error),
            row: None,
            column: None,
        }
    }
}
