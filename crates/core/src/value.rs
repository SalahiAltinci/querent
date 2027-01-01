//! Rows, cells and columns as they travel from a driver to a client.

use serde::{Deserialize, Serialize};

pub type Row = Vec<Cell>;

/// One value, as the text that the database's own command line client would show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Cell {
    Null,
    Text(String),
    /// The beginning of a value that was longer than the limit for cells.
    Cut {
        #[serde(rename = "cut")]
        start: String,
        /// Length of the whole value in characters.
        length: usize,
    },
}

impl Cell {
    /// Copies at most `limit` characters.
    pub fn text(text: &str, limit: usize) -> Self {
        // A text can't have more characters than bytes, which spares counting the short ones.
        if text.len() <= limit {
            return Self::Text(text.to_owned());
        }
        match text.char_indices().nth(limit) {
            None => Self::Text(text.to_owned()),
            Some((end, _)) => Self::Cut {
                start: text[..end].to_owned(),
                length: limit + text[end..].chars().count(),
            },
        }
    }

    /// The text without the rest that was cut off, or nothing for NULL.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Null => None,
            Self::Text(text) | Self::Cut { start: text, .. } => Some(text),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Column {
    pub name: String,
    /// As the database spells it, for example `numeric(10,2)`.
    #[serde(rename = "type")]
    pub type_name: String,
    pub kind: ValueKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ColumnSource>,
}

/// The table column that a column of a result shows unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnSource {
    pub schema: String,
    pub relation: String,
    pub column: String,
}

/// By which column of a result its rows are sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowOrder {
    /// From 0.
    pub column: usize,
    #[serde(default)]
    pub descending: bool,
}

/// How to align and color a value. It says nothing about how to read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ValueKind {
    Text,
    Number,
    Boolean,
    /// Dates, times and intervals.
    Time,
    Json,
    Binary,
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_text_is_cut_between_characters() {
        assert_eq!(Cell::text("äöü", 3), Cell::Text("äöü".to_owned()));
        assert_eq!(
            Cell::text("äöüß", 2),
            Cell::Cut {
                start: "äö".to_owned(),
                length: 4
            }
        );
        assert_eq!(Cell::text("", 0), Cell::Text(String::new()));
    }

    #[test]
    fn cells_keep_null_and_an_empty_text_apart_in_json() {
        let row = vec![Cell::Null, Cell::text("", 5), Cell::text("123456", 5)];
        let json = serde_json::to_string(&row).unwrap();
        assert_eq!(json, r#"[null,"",{"cut":"12345","length":6}]"#);
        assert_eq!(serde_json::from_str::<Row>(&json).unwrap(), row);
    }
}
