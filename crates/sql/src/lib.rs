//! Understanding SQL without a database: which statement is which, and what it does. Task 4
//! fills this in.

use querent_core::DatabaseKind;
use serde::{Deserialize, Serialize};

/// What a statement does. This is for warnings and for keeping the catalog fresh. It is not
/// what stops agents from writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StatementClass {
    Read,
    Write,
    /// Creates, changes or drops objects.
    Schema,
    /// Begins or ends a transaction, or sets a savepoint.
    Transaction,
    /// Counts as a write.
    Unknown,
}

impl StatementClass {
    pub fn may_write(self) -> bool {
        !matches!(self, Self::Read | Self::Transaction)
    }
}

/// The engine asks this about every statement it runs. Until task 4 the answer is always
/// `Unknown`, which is safe: production connections then ask for a confirmation every time.
pub fn classify(_statement: &str, _kind: DatabaseKind) -> StatementClass {
    StatementClass::Unknown
}
