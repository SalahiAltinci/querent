//! What a statement does. `querent-sql` finds it out, clients of the engine show it.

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

impl StatementClass {
    pub fn may_write(self) -> bool {
        !matches!(self, Self::Read | Self::Transaction)
    }
}
