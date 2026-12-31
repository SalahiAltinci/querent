//! Where the rows of a result come from, and changes that somebody has made to them.
//! `querent-sql` works out the first and writes the statements for the second.

use serde::{Deserialize, Serialize};

use crate::{ColumnSource, Error};

/// Which table the rows of a result belong to, and what of them can be changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Origin {
    /// The table whose rows can be changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<TablePath>,
    /// Without a table: why nothing can be changed, and what helps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// The columns of the result that together find a row of the table again, from 0.
    #[serde(default)]
    pub key: Vec<usize>,
    /// Why there can be no new rows here and none can be deleted, although values can be changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_rows: Option<String>,
    /// One for each column of the result.
    pub columns: Vec<OriginColumn>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TablePath {
    pub schema: String,
    pub relation: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginColumn {
    /// The table column whose values these are, also when they can't be changed. Certain, also for
    /// databases that don't tell it with the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ColumnSource>,
    /// Why its values can't be changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// What a new row gets here if nobody gives a value.
    #[serde(default)]
    pub unset: Unset,
}

/// What becomes of a column that an `insert` doesn't name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Unset {
    #[default]
    Null,
    /// The database fills it: a default, a number that it gives, or an expression.
    Default,
    /// It needs a value.
    Needed,
}

/// What somebody has done to one row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum RowChange {
    /// `row` is the number of the row in the result, from 0.
    Update {
        row: usize,
        values: Vec<NewValue>,
    },
    /// Columns without a value get what the database has for them.
    Insert {
        values: Vec<NewValue>,
    },
    Delete {
        row: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewValue {
    /// The number of the column in the result, from 0.
    pub column: usize,
    /// As the result would show it. `None` is NULL.
    pub value: Option<String>,
}

impl RowChange {
    /// The number of the row in the result, unless it is a new one.
    pub fn row(&self) -> Option<usize> {
        match self {
            Self::Update { row, .. } | Self::Delete { row } => Some(*row),
            Self::Insert { .. } => None,
        }
    }

    pub fn values(&self) -> &[NewValue] {
        match self {
            Self::Update { values, .. } | Self::Insert { values } => values,
            Self::Delete { .. } => &[],
        }
    }
}

/// Why a change can't be saved, or wasn't.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeProblem {
    /// The number of the change, from 0.
    pub change: usize,
    /// The column of the result that it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    pub message: String,
    /// What the database has said, if it has refused the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
}
