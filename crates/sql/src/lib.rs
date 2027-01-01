//! Understanding SQL without a database: which statement is which, and what it does, what
//! can be typed next, and what is wrong.

mod action;
mod classify;
mod complete;
mod dialect;
mod document;
mod hover;
mod index;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "../tests/common/live.rs"]
mod live;
mod marks;
mod parse;
mod place;
pub mod redis;
mod request;
mod resolve;
mod split;
mod strict;
mod token;
mod transaction;
mod unlimited;
mod words;
mod world;
mod write;

pub use action::{Count, first_word, most_rows};
pub use classify::{classify, possible_call};
pub use complete::{Completions, Item, ItemKind, complete};
pub use dialect::Dialect;
pub use document::{Document, Encoding, Numbered};
pub use hover::{Hover, hover};
pub use index::Index;
pub use marks::{Mark, MarkKind, check, touched};
pub use place::{Place, place};
pub use querent_core::StatementClass;
pub use request::{Asked, Statement, begins, explain, harmless_question, question, read_request};
pub use split::{Piece, piece_at, split};
pub use transaction::{ending, may_commit, transaction_step};
pub use unlimited::changes_every_row;
pub use world::World;
pub use write::{Insert, select_all, single_table};
