//! The rows that the engine keeps, so that a client can scroll through a result without
//! running its statement again.

use std::{collections::VecDeque, sync::Arc};

use querent_core::{Cell, Column, Notice, Output, Row};
use serde::Serialize;

/// Of one result. When it is full, the statement is stopped.
const MAX_RESULT: usize = 64 * 1024 * 1024;
/// Of all results of one session. The oldest go first.
const MAX_SESSION: usize = 256 * 1024 * 1024;
const MAX_RESULTS: usize = 20;
const MAX_NOTICES: usize = 1000;
/// Of all notices of one statement. They come with its answer, which has to fit into a message.
const MAX_NOTICES_SIZE: usize = 1024 * 1024;
/// Of one answer with rows. JSON can need six bytes for one, and a message must stay below 64 MB.
const MAX_PAGE: usize = 8 * 1024 * 1024;
/// Rows that come with the result itself.
pub const FIRST_ROWS: usize = 200;

/// Puts together what a running statement sends.
#[derive(Default)]
pub struct Collector {
    /// `None` when the statement returns no rows.
    pub columns: Option<Vec<Column>>,
    pub rows: Vec<Row>,
    /// There was no room for a row.
    pub full: bool,
    size: usize,
    notices: Vec<Notice>,
    pub notices_size: usize,
    notices_left_out: usize,
}

impl Collector {
    pub fn add(&mut self, output: Output) {
        match output {
            Output::Columns(columns) => self.columns = Some(columns),
            Output::Rows(rows) => {
                for row in rows {
                    let size = memory(&row);
                    self.full |= self.size + size > MAX_RESULT;
                    if self.full {
                        return;
                    }
                    self.size += size;
                    self.rows.push(row);
                }
            }
            Output::Notice(notice) => {
                let more = [&notice.detail, &notice.hint].into_iter().flatten();
                let size = notice.message.len() + more.map(String::len).sum::<usize>();
                if self.notices.len() < MAX_NOTICES && self.notices_size + size <= MAX_NOTICES_SIZE
                {
                    self.notices_size += size;
                    self.notices.push(notice);
                } else {
                    self.notices_left_out += 1;
                }
            }
        }
    }

    pub fn take_notices(&mut self) -> Vec<Notice> {
        let mut notices = std::mem::take(&mut self.notices);
        if self.notices_left_out > 0 {
            notices.push(Notice {
                severity: "WARNING".to_owned(),
                code: None,
                message: format!(
                    "Querent left out {} notices, because there were too many or they were too \
                     long",
                    self.notices_left_out
                ),
                detail: None,
                hint: None,
            });
        }
        notices
    }

    pub fn into_result(self) -> StoredResult {
        StoredResult {
            rows: self.rows,
            size: self.size,
        }
    }
}

pub struct StoredResult {
    rows: Vec<Row>,
    size: usize,
}

impl StoredResult {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Up to `limit` rows, fewer when they are large, but at least one if there is one.
    pub fn page(&self, offset: usize, limit: usize) -> Page<'_> {
        let rest = self.rows.get(offset..).unwrap_or_default();
        let mut size = 0;
        let mut count = 0;
        for row in rest.iter().take(limit) {
            let larger = size + memory(row);
            if count > 0 && larger > MAX_PAGE {
                break;
            }
            size = larger;
            count += 1;
        }
        Page {
            rows: &rest[..count],
            size,
        }
    }
}

/// Rows for one answer. Serializes like `RowsResult`.
#[derive(Serialize)]
pub struct Page<'a> {
    pub rows: &'a [Row],
    /// Roughly, in bytes.
    #[serde(skip)]
    pub size: usize,
}

/// The last results of one session.
#[derive(Default)]
pub struct Results(VecDeque<(u64, Arc<StoredResult>)>);

impl Results {
    pub fn add(&mut self, id: u64, result: Arc<StoredResult>) {
        self.0.push_back((id, result));
        let mut size: usize = self.0.iter().map(|(_, result)| result.size).sum();
        while self.0.len() > MAX_RESULTS || (size > MAX_SESSION && self.0.len() > 1) {
            let Some((_, oldest)) = self.0.pop_front() else {
                break;
            };
            size -= oldest.size;
        }
    }

    pub fn get(&self, id: u64) -> Option<Arc<StoredResult>> {
        let (_, result) = self.0.iter().find(|(found, _)| *found == id)?;
        Some(Arc::clone(result))
    }

    /// False when there is no such result.
    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.0.len();
        self.0.retain(|(found, _)| *found != id);
        self.0.len() < before
    }
}

/// Roughly what a row takes in memory.
fn memory(row: &Row) -> usize {
    let texts: usize = row
        .iter()
        .map(|cell| cell.as_str().map_or(0, str::len))
        .sum();
    size_of::<Row>() + row.len() * size_of::<Cell>() + texts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(count: usize, length: usize) -> Vec<Row> {
        vec![vec![Cell::Text("x".repeat(length))]; count]
    }

    #[test]
    fn a_result_stops_growing_at_its_limit() {
        let mut collector = Collector::default();
        for _ in 0..70 {
            collector.add(Output::Rows(rows(1, 1024 * 1024)));
        }
        assert!(collector.full);
        assert_eq!(collector.rows.len(), 63);
    }

    #[test]
    fn notices_stop_growing_and_say_so() {
        let notice = |length| {
            Output::Notice(Notice {
                severity: "NOTICE".to_owned(),
                code: None,
                message: "x".repeat(length),
                detail: None,
                hint: None,
            })
        };
        for (count, length, kept) in [(1100, 1, 1000), (100, 1 << 19, 2), (2, 2 << 20, 0)] {
            let mut collector = Collector::default();
            for _ in 0..count {
                collector.add(notice(length));
            }
            let notices = collector.take_notices();
            assert_eq!(notices.len(), kept + 1);
            let left_out = format!("left out {} notices", count - kept);
            assert!(notices[kept].message.contains(&left_out));
        }
    }

    #[test]
    fn a_page_has_few_large_rows_but_always_one() {
        let result = |rows| StoredResult { rows, size: 0 };
        assert_eq!(result(rows(10, 3 << 20)).page(0, 10).rows.len(), 2);
        assert_eq!(result(rows(2, 9 << 20)).page(1, 10).rows.len(), 1);
        assert_eq!(result(rows(10, 1)).page(8, 10).rows.len(), 2);
        assert_eq!(result(rows(10, 1)).page(10, 10).rows.len(), 0);
        assert_eq!(result(rows(10, 1)).page(11, 10).rows.len(), 0);
    }

    #[test]
    fn the_oldest_results_make_room() {
        let mut results = Results::default();
        let add = |results: &mut Results, id, size| {
            let rows = Vec::new();
            results.add(id, Arc::new(StoredResult { rows, size }));
        };
        for id in 0..25 {
            add(&mut results, id, 1);
        }
        assert!(results.get(4).is_none());
        assert!(results.get(5).is_some());
        add(&mut results, 25, MAX_SESSION - 1);
        assert!(results.get(23).is_none());
        assert!(results.get(24).is_some());
        add(&mut results, 26, MAX_SESSION * 2);
        assert!(results.get(25).is_none());
        assert!(results.get(26).is_some());
        assert!(results.remove(26));
        assert!(!results.remove(26));
    }
}
