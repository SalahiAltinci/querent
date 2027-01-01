//! Understanding SQL without a database: which statement is which, and what it does, what
//! can be typed next, and what is wrong.

mod allowed;
mod around;
mod change;
mod classify;
mod complete;
mod dialect;
mod document;
pub mod fit;
mod follow;
mod format;
mod hover;
mod index;
mod literal;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "../tests/common/live.rs"]
mod live;
mod marks;
mod number;
mod origin;
mod own_order;
mod parameters;
mod parse;
pub mod redis;
mod resolve;
mod secret;
mod split;
mod token;
mod transaction;
mod transfer;
mod unlimited;
mod words;
mod write;

pub use around::{
    Around, Arrangement, OTHER_COLUMNS, around, complete_condition, condition, doubt,
    forgets_order, written_names,
};
pub use change::{After, Given, GivenKind, Plan, Rounded, Step, plan, rounded};
pub use classify::{classify, possible_call, write_calls_unknown};
pub use complete::{Completions, Item, ItemKind, complete};
pub use dialect::Dialect;
pub use document::{Document, Encoding, Numbered};
pub use follow::{Related, follow};
#[doc(hidden)]
pub use format::verbatim;
pub use format::{Edit, Formatted, KeywordCase, Left, Style, Why, apply, format};
pub use hover::{Hover, hover, table_at};
pub use index::Index;
pub use marks::{Mark, MarkKind, check, touched};
pub use number::{canonical_number, compare_numbers};
pub use origin::origin;
pub use own_order::{OwnOrder, own_order};
pub use parameters::{Filled, Parameter, Place, fill, parameters};
pub use querent_core::StatementClass;
pub use secret::holds_password;
pub use split::{Piece, piece_at, split};
pub use transaction::{ending, may_commit, transaction_step};
pub use transfer::{
    create_table, find_table, is_table_name, likely_name, load_target, new_column, new_table,
    written_name, written_table,
};
pub use unlimited::changes_every_row;
pub use write::{Insert, select_all, shows_its_tables, single_table};
