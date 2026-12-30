//! Understanding SQL without a database: which statement is which, and what it does, what
//! can be typed next, and what is wrong.

mod classify;
mod complete;
mod dialect;
mod document;
mod hover;
mod index;
mod marks;
mod parse;
mod resolve;
mod split;
mod token;
mod words;

pub use classify::classify;
pub use complete::{Completions, Item, ItemKind, complete};
pub use dialect::Dialect;
pub use document::{Document, Encoding, Numbered};
pub use hover::{Hover, hover};
pub use index::Index;
pub use marks::{Mark, MarkKind, check, touched};
pub use querent_core::StatementClass;
pub use split::{Piece, piece_at, split};
