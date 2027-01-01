//! The rows that the engine keeps, so that a client can scroll through a result without
//! running its statement again.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

use querent_core::{Cell, Column, Notice, Output, Row};
use serde::Serialize;

/// Of one result. When it is full, the statement is stopped.
const MAX_RESULT: usize = 64 * 1024 * 1024;
/// Of all results of one session. The oldest go first.
const MAX_SESSION: usize = 256 * 1024 * 1024;
const MAX_RESULTS: usize = 20;
/// Of those without rows, and of the statements of them together in bytes.
const MAX_BARE: usize = 100;
const MAX_BARE_SIZE: usize = 16 * 1024 * 1024;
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

    /// `cell` and `show_cell` as in `RunParams`.
    pub fn into_result(
        self,
        statement: &str,
        schema: Option<String>,
        cell: usize,
        show_cell: Option<usize>,
    ) -> StoredResult {
        StoredResult {
            statement: statement.to_owned(),
            schema,
            columns: self.columns.unwrap_or_default(),
            rows: self.rows,
            size: self.size,
            cell,
            show_cell,
            ..StoredResult::default()
        }
    }
}

/// What names of tables mean at a moment. Nobody can ask for that, but one can see when it may have
/// changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Names {
    pub session: u64,
    /// How often something in that session can have given a name another meaning.
    pub changes: u64,
}

impl Names {
    /// Whether all names certainly mean the same. In a new session they have their first meaning.
    pub fn are_same(self, other: Self) -> bool {
        self == other || self.changes == 0 && other.changes == 0
    }
}

#[derive(Default)]
pub struct StoredResult {
    pub statement: String,
    /// What the names in the statement meant.
    pub names: Names,
    /// Where the statement has looked for tables without a schema, if only the session knows it.
    pub schema: Option<String>,
    /// The rows can be those of a temporary table with the name of another one.
    pub may_hide: bool,
    /// How often the settings of its session can have changed before.
    pub settings: u64,
    /// As in `RunParams`, for when the statement runs again.
    pub needs_escapes: bool,
    /// The statement had more rows.
    pub truncated: bool,
    /// The database has put the rows in another order than that of the statement, because somebody
    /// wanted it.
    pub is_sorted: bool,
    pub columns: Vec<Column>,
    rows: Vec<Row>,
    /// Where each row was before the engine has sorted them, if it has.
    places: Option<Vec<usize>>,
    size: usize,
    /// How many characters of a cell are here.
    pub cell: usize,
    /// How many characters of a cell the client wants to see.
    show_cell: Option<usize>,
}

impl StoredResult {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Up to `limit` rows, fewer when they are large, but at least one if there is one.
    pub fn page(&self, offset: usize, limit: usize) -> Page<'_> {
        let rest = self.rows.get(offset..).unwrap_or_default();
        let mut size = 0;
        let mut rows = Vec::new();
        for row in rest.iter().take(limit) {
            let row = self.shown(row);
            let larger = size + memory(&row);
            if !rows.is_empty() && larger > MAX_PAGE {
                break;
            }
            size = larger;
            rows.push(row);
        }
        Page { rows, size }
    }

    pub fn rows(&self, offset: usize, limit: usize) -> &[Row] {
        let rest = self.rows.get(offset..).unwrap_or_default();
        &rest[..limit.min(rest.len())]
    }

    /// Whether no two rows have the same values in these columns.
    pub fn is_unique(&self, columns: &[usize]) -> bool {
        let mut seen = HashSet::new();
        self.rows.iter().all(|row| {
            let values: Vec<Option<&str>> = columns
                .iter()
                .map(|at| row.get(*at).and_then(Cell::as_str))
                .collect();
            seen.insert(values)
        })
    }

    /// Whether another row has the same values in these columns as one of `rows`.
    pub fn has_twins(&self, rows: &[usize], columns: &[usize]) -> bool {
        let key = |row: &Row| -> Vec<Option<String>> {
            let cells = columns.iter().map(|at| row.get(*at));
            cells
                .map(|cell| cell.and_then(Cell::as_str).map(str::to_owned))
                .collect()
        };
        let keys: HashSet<_> = rows
            .iter()
            .filter_map(|at| self.rows.get(*at))
            .map(key)
            .collect();
        let same = self.rows.iter().filter(|row| keys.contains(&key(row)));
        same.take(rows.len() + 1).count() > rows.len()
    }

    /// The same result after some of its rows have changed. Those in `new` come at the end.
    pub fn with(
        &self,
        mut changed: HashMap<usize, Row>,
        deleted: &HashSet<usize>,
        new: Vec<Row>,
    ) -> Self {
        let rows = self.rows.iter().enumerate();
        let kept = rows
            .filter(|(at, _)| !deleted.contains(at))
            .map(|(at, row)| changed.remove(&at).unwrap_or_else(|| row.clone()));
        let places = self.places.as_ref().map(|places| {
            let behind = places.iter().max().map_or(0, |last| last + 1);
            let kept = places.iter().enumerate();
            let kept = kept.filter(|(at, _)| !deleted.contains(at));
            let kept = kept.map(|(_, place)| *place);
            kept.chain(behind..behind + new.len()).collect()
        });
        self.with_rows(kept.chain(new).collect(), places)
    }

    /// All but the rows.
    fn bare(&self) -> Self {
        self.with_rows(Vec::new(), None)
    }

    fn with_rows(&self, rows: Vec<Row>, places: Option<Vec<usize>>) -> Self {
        Self {
            statement: self.statement.clone(),
            names: self.names,
            schema: self.schema.clone(),
            may_hide: self.may_hide,
            settings: self.settings,
            needs_escapes: self.needs_escapes,
            truncated: self.truncated,
            is_sorted: self.is_sorted,
            columns: self.columns.clone(),
            size: rows.iter().map(memory).sum(),
            rows,
            places,
            cell: self.cell,
            show_cell: self.show_cell,
        }
    }

    /// The same result with its rows in another order. `keeps_places`: one can still go back to
    /// the one from before.
    pub fn in_order(&self, order: &[usize], keeps_places: bool) -> Self {
        let rows = order.iter().map(|at| self.rows[*at].clone()).collect();
        let places = || order.iter().map(|at| self.place(*at)).collect();
        self.with_rows(rows, keeps_places.then(places))
    }

    /// Where a row was before the engine has sorted them.
    pub fn place(&self, row: usize) -> usize {
        self.places.as_ref().map_or(row, |places| places[row])
    }

    fn shown<'a>(&self, row: &'a Row) -> Cow<'a, Row> {
        let Some(limit) = self.show_cell else {
            return Cow::Borrowed(row);
        };
        // A text can't have more characters than bytes.
        let is_long = |cell: &Cell| cell.as_str().is_some_and(|text| text.len() > limit);
        if !row.iter().any(is_long) {
            return Cow::Borrowed(row);
        }
        let short = |cell: &Cell| match cell {
            Cell::Null => Cell::Null,
            Cell::Text(text) => Cell::text(text, limit),
            Cell::Cut { start, length } => match Cell::text(start, limit) {
                Cell::Text(start) | Cell::Cut { start, .. } => Cell::Cut {
                    start,
                    length: *length,
                },
                Cell::Null => Cell::Null,
            },
        };
        Cow::Owned(row.iter().map(short).collect())
    }
}

/// Rows for one answer. Serializes like `RowsResult`.
#[derive(Serialize)]
pub struct Page<'a> {
    pub rows: Vec<Cow<'a, Row>>,
    /// Roughly, in bytes.
    #[serde(skip)]
    pub size: usize,
}

/// The last results of one session.
#[derive(Default)]
pub struct Results {
    list: VecDeque<(u64, Arc<StoredResult>)>,
    /// Those with changes that somebody hasn't saved yet. They stay as long as there are others
    /// to throw away.
    held: HashSet<u64>,
    /// Those that were thrown away, without their rows. Their statements can still run again with
    /// something around them.
    bare: VecDeque<(u64, Arc<StoredResult>)>,
}

impl Results {
    pub fn add(&mut self, id: u64, result: Arc<StoredResult>) {
        self.list.push_back((id, result));
        let mut size: usize = self.list.iter().map(|(_, result)| result.size).sum();
        while self.list.len() > MAX_RESULTS || (size > MAX_SESSION && self.list.len() > 1) {
            // Not the one that has just come.
            let mut others = self.list.iter().take(self.list.len() - 1);
            let oldest = others.position(|(id, _)| !self.held.contains(id));
            let Some((id, gone)) = self.list.remove(oldest.unwrap_or(0)) else {
                break;
            };
            self.held.remove(&id);
            size -= gone.size;
            self.bare.push_back((id, Arc::new(gone.bare())));
        }
        let statements = self.bare.iter().map(|(_, result)| result.statement.len());
        let mut size: usize = statements.sum();
        while (self.bare.len() > MAX_BARE || size > MAX_BARE_SIZE)
            && let Some((_, gone)) = self.bare.pop_front()
        {
            size -= gone.statement.len();
        }
    }

    pub fn get(&self, id: u64) -> Option<Arc<StoredResult>> {
        let (_, result) = self.list.iter().find(|(found, _)| *found == id)?;
        Some(Arc::clone(result))
    }

    /// As `get`, but also when the rows are gone, and then without them.
    pub fn get_bare(&self, id: u64) -> Option<Arc<StoredResult>> {
        let bare = || self.bare.iter().find(|(found, _)| *found == id);
        let bare = || bare().map(|(_, result)| Arc::clone(result));
        self.get(id).or_else(bare)
    }

    pub fn hold(&mut self, id: u64) {
        if self.list.iter().any(|(found, _)| *found == id) {
            self.held.insert(id);
        }
    }

    /// False when there is no such result.
    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.list.len();
        self.list.retain(|(found, _)| *found != id);
        self.bare.retain(|(found, _)| *found != id);
        self.held.remove(&id);
        self.list.len() < before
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
    fn rows_that_are_thrown_away_leave_their_statement_behind() {
        let mut results = Results::default();
        let add = |results: &mut Results, id: u64| {
            let result = StoredResult {
                statement: format!("select {id}"),
                names: Names {
                    session: 7,
                    changes: id,
                },
                rows: rows(2, 10),
                ..StoredResult::default()
            };
            results.add(id, Arc::new(result));
        };
        for id in 1..=25 {
            add(&mut results, id);
        }
        assert!(results.get(5).is_none() && results.get(6).is_some());
        let bare = results.get_bare(5).unwrap();
        assert_eq!((bare.statement.as_str(), bare.len()), ("select 5", 0));
        assert_eq!(bare.names.changes, 5);
        assert_eq!(results.get_bare(6).unwrap().len(), 2);
        results.remove(5);
        assert!(results.get_bare(5).is_none());
        for id in 26..=200 {
            add(&mut results, id);
        }
        assert!(results.get_bare(80).is_none() && results.get_bare(81).is_some());
    }

    #[test]
    fn names_mean_the_same_as_long_as_nothing_has_happened() {
        let names = |session, changes| Names { session, changes };
        assert!(names(1, 3).are_same(names(1, 3)));
        assert!(names(1, 0).are_same(names(2, 0)));
        for other in [names(1, 4), names(2, 3), names(2, 0)] {
            assert!(!names(1, 3).are_same(other) && !other.are_same(names(1, 3)));
        }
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
        let result = |rows| StoredResult {
            rows,
            ..StoredResult::default()
        };
        assert_eq!(result(rows(10, 3 << 20)).page(0, 10).rows.len(), 2);
        assert_eq!(result(rows(2, 9 << 20)).page(1, 10).rows.len(), 1);
        assert_eq!(result(rows(10, 1)).page(8, 10).rows.len(), 2);
        assert_eq!(result(rows(10, 1)).page(10, 10).rows.len(), 0);
        assert_eq!(result(rows(10, 1)).page(11, 10).rows.len(), 0);
    }

    #[test]
    fn a_page_shows_the_beginning_of_long_values_and_their_real_length() {
        let cut = Cell::Cut {
            start: "äöüß".to_owned(),
            length: 900,
        };
        let row = vec![Cell::Null, Cell::text("äöü", 9), Cell::text("ab", 9), cut];
        let mut result = StoredResult {
            rows: vec![row.clone()],
            show_cell: Some(2),
            ..StoredResult::default()
        };
        let short = |start: &str, length| Cell::Cut {
            start: start.to_owned(),
            length,
        };
        let expected = vec![
            Cell::Null,
            short("äö", 3),
            Cell::text("ab", 9),
            short("äö", 900),
        ];
        assert_eq!(*result.page(0, 1).rows[0], expected);
        assert_eq!(result.rows(0, 1)[0], row);
        result.show_cell = None;
        assert_eq!(*result.page(0, 1).rows[0], row);
    }

    #[test]
    fn the_oldest_results_make_room() {
        let mut results = Results::default();
        let add = |results: &mut Results, id, size| {
            let result = StoredResult {
                size,
                ..StoredResult::default()
            };
            results.add(id, Arc::new(result));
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

    #[test]
    fn a_result_with_changes_that_are_not_saved_stays() {
        let mut results = Results::default();
        let add = |results: &mut Results, id| results.add(id, Arc::default());
        add(&mut results, 0);
        results.hold(0);
        for id in 1..=20 {
            add(&mut results, id);
        }
        assert!(results.get(0).is_some() && results.get(1).is_none());
        results.remove(0);
        for id in 21..=41 {
            add(&mut results, id);
            results.hold(id);
        }
        assert!(results.get(21).is_none() && results.get(41).is_some());
    }

    #[test]
    fn a_result_takes_over_changes_of_its_rows() {
        let row = |text: &str| vec![Cell::Text(text.to_owned()), Cell::Null];
        let result = StoredResult {
            rows: vec![row("a"), row("b"), row("c")],
            ..StoredResult::default()
        };
        assert!(result.is_unique(&[0]) && !result.is_unique(&[1]));
        assert!(!result.has_twins(&[0, 1], &[0]) && result.has_twins(&[0], &[1]));
        let sorted = result.in_order(&[2, 0, 1], true);
        let changed = HashMap::from([(2, row("C"))]);
        let result = result.with(changed, &HashSet::from([0]), vec![row("d")]);
        assert_eq!(result.rows(0, 9), [row("b"), row("C"), row("d")]);

        let changed = HashMap::from([(0, row("C"))]);
        let sorted = sorted.with(changed, &HashSet::from([1]), vec![row("d"), row("e")]);
        assert_eq!(sorted.rows(0, 9), [row("C"), row("b"), row("d"), row("e")]);
        let places: Vec<usize> = (0..4).map(|at| sorted.place(at)).collect();
        assert_eq!(places, [2, 1, 3, 4]);
    }
}
