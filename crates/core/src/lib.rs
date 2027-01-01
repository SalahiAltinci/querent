//! Types that all parts of Querent share: connection profiles, the driver interface, values,
//! errors and the catalog. Also the demo database, which stands in for a real one in tests.

pub mod catalog;
mod change;
pub mod demo;
mod driver;
mod error;
pub mod facts;
mod load;
pub mod paths;
pub mod plan;
mod profile;
mod secret;
mod statement;
mod temporary;
pub mod text;
mod value;

pub use change::{
    ChangeProblem, NewValue, Origin, OriginColumn, RowChange, Span, TablePath, Theirs, Unset,
};
pub use driver::{
    Cancel, Driver, Limits, Notice, Output, Purpose, Session, Summary, TransactionState,
};
pub use error::{Error, ErrorKind};
pub use load::{Converted, LoadColumn, LoadError, LoadRow, LoadTarget};
pub use profile::{
    Access, AgentAccess, AgentChanges, DatabaseKind, ExposedProfile, Login, Profile, ProfileStore,
    SshTunnel, StoreError, TlsMode, is_valid_name,
};
pub use secret::{Secret, serialize_exposed};
pub use statement::{ChangedRows, Effect, StatementClass, TransactionEnd, TransactionStep};
pub use temporary::{is_temporary, leads_into_temporary, resolved};
pub use value::{Cell, Column, ColumnSource, Row, RowOrder, ValueKind};
