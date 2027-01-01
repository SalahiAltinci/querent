//! What a statement does. `querent-sql` finds it out, clients of the engine show it.

use std::fmt;

use serde::{Deserialize, Serialize};

/// What a statement does. This is for warnings, for keeping the catalog fresh, and for deciding
/// whether a statement can be cancelled once there are enough rows. It is not what stops agents
/// from writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StatementClass {
    /// Certainly changes nothing. A write that is taken for a read can be cancelled halfway.
    Read,
    Write,
    /// Creates, changes or drops objects.
    Schema,
    /// Begins or ends a transaction, or sets a savepoint.
    Transaction,
    /// Counts as a write.
    Unknown,
}

/// What a statement does to the transaction as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TransactionStep {
    Begin,
    Commit,
    Rollback,
}

/// How a user wants an open transaction to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TransactionEnd {
    Commit,
    Rollback,
}

impl StatementClass {
    pub fn may_write(self) -> bool {
        !matches!(self, Self::Read | Self::Transaction)
    }
}

/// One thing that a statement does, in Querent's words: `delete 2 rows of “orders”`. In parts, so
/// that whoever has little room can add up what several statements do to the same table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Effect {
    /// `delete`, or everything when it isn't about rows.
    pub what: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<ChangedRows>,
    /// `of “orders” (status) with its triggers`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub of: String,
    /// 0 for what destroys most. Whoever has room for a few only shows these first.
    pub rank: u8,
    /// It may do more than this: Querent hasn't understood all of the statement, or a table isn't
    /// simple.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maybe_more: bool,
    /// Why, each in a few words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChangedRows {
    /// So many were counted, and others stay as they are. Or so many stand in the statement.
    Some(u64),
    /// All that the table has.
    Every,
    /// Nobody has counted them.
    MaybeAll,
}

impl fmt::Display for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.what)?;
        match self.rows {
            None => {}
            Some(ChangedRows::Every) => f.write_str(" EVERY ROW")?,
            Some(ChangedRows::Some(1)) => f.write_str(" 1 row")?,
            Some(ChangedRows::Some(rows)) => write!(f, " {rows} rows")?,
            Some(ChangedRows::MaybeAll) => f.write_str(" rows")?,
        }
        if !self.of.is_empty() {
            write!(f, " {}", self.of)?;
        }
        if self.rows == Some(ChangedRows::MaybeAll) {
            f.write_str(", MAYBE ALL")?;
        }
        if self.maybe_more {
            f.write_str(", MAYBE MORE")?;
        }
        Ok(())
    }
}
