//! Turns changes of rows into statements: one for each row, only with the columns that have
//! changed.
//!
//! What is written here is what the user sees and what runs, so values stand in it as they are
//! written in SQL. An `update` or `delete` names its row by the key, and an `update` also by the
//! old values of what it changes, where the database can compare them exactly. The engine reads
//! each row first and compares it with what is on the screen, see `save.rs` there.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use querent_core::{
    Cell, ChangeProblem, NewValue, Origin, Row, RowChange, Span, TablePath, Unset,
    catalog::{Relation, RelationColumn},
};

use crate::{
    Dialect, Index,
    allowed::not_allowed,
    index::RelationId,
    literal::{
        Class, class, depends_on_session, is_sure_key, literal, mistake, quoted, still, twin,
    },
    number::canonical_number,
    write::qualified,
};

/// A longer statement gets a line of its own for its condition.
const LONG: usize = 100;

/// What has to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// What is deleted comes first and what is new last, so that a key can be used again.
    pub steps: Vec<Step>,
    /// The columns of the result that the table has. Rows are read again with these.
    pub own: Vec<usize>,
    /// What else will happen, in words for people.
    pub notes: Vec<String>,
    /// Why this can't run with other settings than those with which the rows were read: a time
    /// without its zone would be another moment.
    pub settings: Vec<ChangeProblem>,
    /// For MySQL: returns the `sql_mode` of the session, and `YES` if the table can undo changes.
    pub look_first: Option<String>,
    /// `select ... from ...`
    read: String,
    key: Vec<KeyColumn>,
    dialect: Dialect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyColumn {
    /// In the result.
    column: usize,
    written: String,
    type_name: String,
    class: Class,
}

/// One statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The number of the change that it is for.
    pub change: usize,
    /// Of the row in the result, unless it is new.
    pub row: Option<usize>,
    pub text: String,
    /// Where values stand in the text.
    pub spans: Vec<Span>,
    /// Finds the row before, by its key alone.
    pub before: Option<String>,
    /// The columns of the result that must not have changed since.
    pub compared: Vec<usize>,
    /// What the user has given, as far as anybody can tell whether the same is stored.
    pub given: Vec<Given>,
    pub after: After,
}

/// A value that the user has given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Given {
    /// The number of the column in the result.
    pub column: usize,
    pub text: String,
    pub kind: GivenKind,
}

/// When two texts are the same value. Other types have ways to write a value that only the database
/// knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GivenKind {
    Text,
    Number,
    /// A `float` of MySQL, which shows six digits and has more.
    ShortFloat,
    /// A date with a time, whose fraction of a second can lose digits.
    Time,
    Json,
}

/// How to find the row afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum After {
    /// It is deleted.
    Gone,
    /// With this condition.
    Where(String),
    /// The statement returns the key.
    Returned,
    /// The statement returns the row, because there is no key to read it with.
    ReturnedRow,
    /// The database tells the number that it has given, for this place in the key. The values of
    /// the others are here.
    Numbered(usize, Vec<Option<String>>),
    /// Only the database could tell, and this one can't.
    Unknown,
}

impl Plan {
    /// Reads the rows that one of the conditions finds. With `lock`, nobody else can change them
    /// until the transaction ends.
    pub fn reading(&self, conditions: &[&str], lock: bool) -> String {
        let conditions = match conditions {
            [one] => (*one).to_owned(),
            several => {
                let several: Vec<String> = several.iter().map(|one| format!("({one})")).collect();
                several.join(" or ")
            }
        };
        // SQLite locks the whole file when the transaction begins.
        let lock = if lock && self.dialect != Dialect::Sqlite {
            " for update"
        } else {
            ""
        };
        format!("{} where {conditions}{lock}", self.read)
    }

    /// Finds the row with this key, whose values are written as in a result. `None` if one is
    /// null.
    pub fn with_key(&self, values: &[Option<&str>]) -> Option<String> {
        if self.key.is_empty() {
            return None;
        }
        let parts = self.key.iter().zip(values).map(|(column, value)| {
            let value = (*value)?;
            let value = literal(self.dialect, column.class, &column.type_name, Some(value)).ok()?;
            let text = format!("{} = {value}", column.written);
            // Such a column can also hold a text that looks like these bytes.
            let is_blob = self.dialect == Dialect::Sqlite && column.class == Class::Bytes;
            Some(if is_blob {
                format!("{text} and typeof({}) = 'blob'", column.written)
            } else {
                text
            })
        });
        let parts: Option<Vec<String>> = parts.collect();
        parts.map(|parts| parts.join(" and "))
    }

    /// The same with every value that looks like the one of the key, to notice that there are two.
    fn with_twins(&self, values: &[Option<&str>]) -> Option<String> {
        let parts = self.key.iter().zip(values).map(|(column, value)| {
            let value = (*value)?;
            let (dialect, name) = (self.dialect, &column.written);
            let written = literal(dialect, column.class, &column.type_name, Some(value)).ok()?;
            Some(match twin(dialect, column.class, value) {
                Some(twin) => format!("({name} = {written} or {name} = {twin})"),
                None => format!("{name} = {written}"),
            })
        });
        let parts: Option<Vec<String>> = parts.collect();
        parts.map(|parts| parts.join(" and "))
    }

    /// The columns of the key in the result.
    pub fn key(&self) -> impl Iterator<Item = usize> {
        self.key.iter().map(|column| column.column)
    }
}

struct Writer<'a> {
    dialect: Dialect,
    index: &'a Index,
    origin: &'a Origin,
    id: RelationId,
    target: &'a TablePath,
    relation: &'a Relation,
    table: String,
    plan: Plan,
}

/// A statement while it is written.
#[derive(Default)]
struct Text {
    text: String,
    spans: Vec<Span>,
}

impl Text {
    fn push(&mut self, text: &str) -> &mut Self {
        self.text.push_str(text);
        self
    }

    fn value(&mut self, column: usize, value: &str, is_new: bool) -> &mut Self {
        let start = self.text.len();
        self.text.push_str(value);
        self.spans.push(Span {
            start,
            end: self.text.len(),
            column,
            is_new,
        });
        self
    }
}

/// - `checks_keys`: the database looks after foreign keys. SQLite does that only when told to
/// - `row` gives a row of the result by its number
pub fn plan<'r>(
    index: &Index,
    origin: &Origin,
    changes: &[RowChange],
    checks_keys: bool,
    row: impl Fn(usize) -> Option<&'r Row> + Copy,
) -> Result<Plan, Vec<ChangeProblem>> {
    let all = |message: &str| {
        vec![ChangeProblem {
            change: 0,
            column: None,
            message: message.to_owned(),
            ..ChangeProblem::default()
        }]
    };
    let only_new = changes.iter().all(|change| change.row().is_none());
    let addable = origin.adds_to.as_ref().filter(|_| only_new);
    let Some(target) = origin.table.as_ref().or(addable) else {
        let problem = origin.problem.as_deref();
        return Err(all(problem.unwrap_or("nothing can be changed here")));
    };
    let gone = "the table isn't there any more";
    let id = index
        .exact(&target.schema, &target.relation)
        .ok_or_else(|| all(gone))?;
    let mut writer = Writer::new(index, origin, target, id);
    writer.prepare().ok_or_else(|| all(gone))?;
    let mut problems = Vec::new();
    let mut seen: Vec<(Vec<&str>, usize)> = Vec::new();
    for (number, change) in changes.iter().enumerate() {
        let problem = |(column, message)| ChangeProblem {
            change: number,
            column,
            message,
            ..ChangeProblem::default()
        };
        let old = match change.row() {
            None => None,
            Some(at) => {
                let Some(row) = row(at) else {
                    let message = "the engine doesn't have this row any more".to_owned();
                    problems.push(problem((None, message)));
                    continue;
                };
                match writer.key_of(row) {
                    Ok(key) if seen.iter().any(|(other, _)| *other == key) => {
                        let message = "this row is on the screen more than once, and has more than \
                                       one change. Make them one after the other";
                        problems.push(problem((None, message.to_owned())));
                        continue;
                    }
                    Ok(key) => seen.push((key, number)),
                    Err(found) => {
                        problems.push(problem(found));
                        continue;
                    }
                }
                Some((at, row))
            }
        };
        let step = match (change, old) {
            (RowChange::Delete { .. }, Some((at, row))) => writer.delete(number, at, row),
            (RowChange::Update { values, .. }, Some((at, row))) => {
                writer.update(number, at, row, values)
            }
            (_, _) => writer.insert(number, change.values()).map(Some),
        };
        match step {
            Ok(step) => writer.plan.steps.extend(step),
            Err(found) => problems.extend(found.into_iter().map(problem)),
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    writer.note(changes, checks_keys);
    writer.note_settings(changes);
    let moves = writer.moves(changes, row);
    let mut plan = writer.plan;
    let (deletes, others): (Vec<Step>, Vec<Step>) = std::mem::take(&mut plan.steps)
        .into_iter()
        .partition(|step| step.after == After::Gone);
    let (updates, inserts) = others.into_iter().partition(|step| step.row.is_some());
    plan.steps = deletes;
    plan.steps.extend(in_order(updates, &moves)?);
    plan.steps.extend::<Vec<Step>>(inserts);
    Ok(plan)
}

/// Values that a result doesn't show in full.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rounded {
    /// Their columns in the result.
    pub columns: Vec<usize>,
    /// Reads for each first the value as the result shows it, then all of it. `None` when nothing
    /// finds the row.
    pub sql: Option<String>,
}

fn is_short_float(dialect: Dialect, column: &RelationColumn) -> bool {
    dialect == Dialect::Mysql && column.type_name.to_lowercase().starts_with("float")
}

/// MySQL shows only six digits of a `float`. As a double number, it has all of them.
pub fn rounded(index: &Index, origin: &Origin, row: &Row) -> Option<Rounded> {
    let target = origin.table.as_ref().or(origin.adds_to.as_ref())?;
    let id = index.exact(&target.schema, &target.relation)?;
    let mut writer = Writer::new(index, origin, target, id);
    writer.prepare()?;
    if index.dialect != Dialect::Mysql {
        return None;
    }
    let columns: Vec<(usize, String)> = (0..origin.columns.len())
        .filter(|at| !matches!(row.get(*at), None | Some(Cell::Null)))
        .filter_map(|at| Some((at, writer.column(at)?)))
        .filter(|(_, column)| is_short_float(index.dialect, column))
        .map(|(at, column)| (at, index.dialect.written(&column.name)))
        .collect();
    if columns.is_empty() {
        return None;
    }
    let is_sure = !writer.plan.key.is_empty() && writer.key_of(row).is_ok();
    let sql = writer.find(row).filter(|_| is_sure).map(|(condition, _)| {
        let read: Vec<String> = columns
            .iter()
            .map(|(_, name)| format!("{name}, {name} + 0e0"))
            .collect();
        format!(
            "select {} from {} where {condition}",
            read.join(", "),
            writer.table
        )
    });
    Some(Rounded {
        columns: columns.into_iter().map(|(at, _)| at).collect(),
        sql,
    })
}

/// Those of a key.
type Values = Vec<Option<String>>;

/// The change of one row makes room for that of another: the first of each pair has to run before
/// the second.
type Moves = Vec<(usize, usize)>;

/// Puts updates into an order in which each finds the place free that it moves to, and otherwise
/// leaves them as they are.
fn in_order(updates: Vec<Step>, moves: &Moves) -> Result<Vec<Step>, Vec<ChangeProblem>> {
    // How many have to run before each one, and which come after it.
    let mut before: HashMap<usize, usize> = HashMap::new();
    let mut after: HashMap<usize, Vec<usize>> = HashMap::new();
    for (first, then) in moves {
        *before.entry(*then).or_default() += 1;
        after.entry(*first).or_default().push(*then);
    }
    let mut waiting: BTreeMap<usize, Step> = updates
        .into_iter()
        .map(|step| (step.change, step))
        .collect();
    let is_free = |change: &&usize| !before.contains_key(change);
    let mut free: BTreeSet<usize> = waiting.keys().filter(is_free).copied().collect();
    let mut ordered = Vec::new();
    while let Some(change) = free.pop_first() {
        ordered.extend(waiting.remove(&change));
        for then in after.remove(&change).unwrap_or_default() {
            if let Some(count) = before.get_mut(&then) {
                *count -= 1;
                if *count == 0 {
                    free.insert(then);
                }
            }
        }
    }
    if waiting.is_empty() {
        return Ok(ordered);
    }
    let message = "this change and others trade a value that has to be unique. Querent changes one \
                   row after the other and checks each, so that can't be done at once, also where \
                   the constraint would wait for the commit. Give one of them another value and \
                   save, then the rest";
    Err(waiting
        .into_keys()
        .map(|change| ChangeProblem {
            change,
            message: message.to_owned(),
            ..ChangeProblem::default()
        })
        .collect())
}

/// Not all tables of MySQL are transactional, and a setting decides what a backslash means.
fn look_first(table: &TablePath, dialect: Dialect) -> String {
    format!(
        "select @@sql_mode, (select e.transactions from information_schema.tables t \
         join information_schema.engines e on e.engine = t.engine \
         where t.table_schema = {} and t.table_name = {})",
        // Without a backslash the setting doesn't matter, and with one nothing is found.
        quoted(&table.schema, dialect),
        quoted(&table.relation, dialect)
    )
}

/// About a column, if it is about one.
type Problem = (Option<usize>, String);

impl<'a> Writer<'a> {
    fn new(index: &'a Index, origin: &'a Origin, target: &'a TablePath, id: RelationId) -> Self {
        let dialect = index.dialect;
        Self {
            dialect,
            index,
            origin,
            id,
            relation: index.relation(id),
            target,
            table: qualified(&target.schema, &target.relation, dialect),
            plan: Plan {
                steps: Vec::new(),
                own: Vec::new(),
                notes: Vec::new(),
                settings: Vec::new(),
                look_first: (dialect == Dialect::Mysql).then(|| look_first(target, dialect)),
                read: String::new(),
                key: Vec::new(),
                dialect,
            },
        }
    }

    fn column(&self, at: usize) -> Option<&'a RelationColumn> {
        let source = self.origin.columns.get(at)?.source.as_ref()?;
        let target = self.target;
        if (&source.schema, &source.relation) != (&target.schema, &target.relation) {
            return None;
        }
        let mut columns = self.relation.columns.iter();
        columns.find(|column| column.name == source.column)
    }

    fn class(&self, column: &RelationColumn) -> Class {
        class(self.index, &column.type_name)
    }

    fn prepare(&mut self) -> Option<()> {
        for at in &self.origin.key {
            let column = self.column(*at)?;
            self.plan.key.push(KeyColumn {
                column: *at,
                written: self.dialect.written(&column.name),
                type_name: column.type_name.clone(),
                class: self.class(column),
            });
        }
        let mut names = Vec::new();
        for at in 0..self.origin.columns.len() {
            if let Some(column) = self.column(at) {
                self.plan.own.push(at);
                names.push(self.dialect.written(&column.name));
            }
        }
        self.plan.read = format!("select {} from {}", names.join(", "), self.table);
        Some(())
    }

    /// The key of a row, if it certainly finds this row and no other.
    fn key_of<'r>(&self, row: &'r Row) -> Result<Vec<&'r str>, Problem> {
        let name = self.dialect.written(&self.relation.name);
        let mut key = Vec::new();
        for column in &self.plan.key {
            let at = Some(column.column);
            match row.get(column.column) {
                Some(Cell::Text(value))
                    if is_sure_key(self.dialect, column.class, &column.type_name, value) =>
                {
                    key.push(value.as_str());
                }
                Some(Cell::Text(_)) => {
                    let message = format!(
                        "another row could have a `{}` that looks the same, so this one can't be \
                         changed here",
                        column.written
                    );
                    return Err((at, message));
                }
                Some(Cell::Cut { .. }) => {
                    let message =
                        format!("`{}` is too long to find the row with it", column.written);
                    return Err((at, message));
                }
                Some(Cell::Null) | None => {
                    return Err((at, format!("there is no row of `{name}` here")));
                }
            }
        }
        Ok(key)
    }

    /// The condition that finds a row, and the one that also finds what looks the same.
    fn find(&self, row: &Row) -> Option<(String, String)> {
        let values: Vec<Option<&str>> = self
            .plan
            .key()
            .map(|at| row.get(at).and_then(Cell::as_str))
            .collect();
        Some((self.plan.with_key(&values)?, self.plan.with_twins(&values)?))
    }

    fn delete(&self, change: usize, at: usize, row: &Row) -> Result<Option<Step>, Vec<Problem>> {
        if let Some(why) = &self.origin.fixed_rows {
            return Err(vec![(None, why.clone())]);
        }
        let Some((condition, before)) = self.find(row) else {
            return Err(vec![(None, "nobody can find this row again".to_owned())]);
        };
        Ok(Some(Step {
            change,
            row: Some(at),
            text: format!("delete from {} where {condition}", self.table),
            spans: Vec::new(),
            before: Some(before),
            compared: self.plan.own.clone(),
            given: Vec::new(),
            after: After::Gone,
        }))
    }

    /// The column that somebody wants to give a value, and the value as it is written.
    fn value(
        &self,
        at: usize,
        value: Option<&str>,
    ) -> Result<(&'a RelationColumn, String), Problem> {
        let known = self.origin.columns.get(at);
        if let Some(problem) = known.and_then(|column| column.problem.as_ref()) {
            return Err((Some(at), problem.clone()));
        }
        let Some(column) = self.column(at) else {
            return Err((Some(at), "this column can't be changed".to_owned()));
        };
        let (dialect, class) = (self.dialect, self.class(column));
        let is_null = value.is_none_or(|value| value.is_empty() && dialect == Dialect::Oracle);
        // A trigger could still fill it.
        let must_be_there = !column.nullable && column.identity.is_none();
        if is_null && must_be_there && self.relation.triggers.is_empty() {
            let name = dialect.written(&column.name);
            return Err((Some(at), format!("`{name}` can't be null")));
        }
        if let Some(mistake) =
            value.and_then(|value| mistake(dialect, class, &column.type_name, value))
        {
            return Err((Some(at), mistake));
        }
        if let Some(problem) =
            value.and_then(|value| not_allowed(self.index, self.relation, column, value))
        {
            return Err((Some(at), problem));
        }
        literal(dialect, class, &column.type_name, value)
            .map(|written| (column, written))
            .map_err(|problem| (Some(at), problem))
    }

    fn update(
        &self,
        change: usize,
        at: usize,
        row: &Row,
        values: &[NewValue],
    ) -> Result<Option<Step>, Vec<Problem>> {
        let mut problems = Vec::new();
        let (mut sets, mut conditions, mut compared) = (Vec::new(), Vec::new(), Vec::new());
        let mut key: Vec<Option<&str>> = Vec::new();
        for value in values {
            let old = match row.get(value.column) {
                Some(Cell::Cut { .. }) => {
                    let message =
                        "only the beginning of this value is here, so it can't be changed";
                    problems.push((Some(value.column), message.to_owned()));
                    continue;
                }
                Some(Cell::Text(old)) if old.contains('\u{fffd}') => {
                    let message =
                        "this value has characters that can't be read, and would lose them";
                    problems.push((Some(value.column), message.to_owned()));
                    continue;
                }
                Some(cell) => cell.as_str(),
                None => None,
            };
            if old == value.value.as_deref() {
                continue;
            }
            match self.value(value.column, value.value.as_deref()) {
                Ok((column, written)) => {
                    let name = self.dialect.written(&column.name);
                    // That of a key which changes is there already.
                    if !self.plan.key().any(|at| at == value.column) {
                        let class = self.class(column);
                        let still = still(self.dialect, class, &column.type_name, &name, old);
                        conditions.extend(still.map(|still| (value.column, still)));
                    }
                    sets.push((value.column, name, written));
                    compared.push(value.column);
                }
                Err(problem) => problems.push(problem),
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        } else if sets.is_empty() {
            return Ok(None);
        }
        let Some((condition, before)) = self.find(row) else {
            return Err(vec![(None, "nobody can find this row again".to_owned())]);
        };
        for at in self.plan.key() {
            let new = values.iter().find(|value| value.column == at);
            key.push(match new {
                Some(new) => new.value.as_deref(),
                None => row.get(at).and_then(Cell::as_str),
            });
            if !compared.contains(&at) {
                compared.push(at);
            }
        }
        let write = |space: &str| {
            let mut text = Text::default();
            text.push("update ").push(self.or_abort());
            text.push(&self.table).push(" set ");
            for (number, (column, name, value)) in sets.iter().enumerate() {
                text.push(if number > 0 { ", " } else { "" });
                text.push(name).push(" = ").value(*column, value, true);
            }
            text.push(space).push("where ").push(&condition);
            for (column, (condition, begin)) in &conditions {
                let (start, value) = condition.split_at(*begin);
                text.push(" and ").push(start);
                if !value.is_empty() {
                    text.value(*column, value, false);
                }
            }
            text
        };
        let mut text = write(" ");
        if text.text.len() > LONG {
            text = write("\n");
        }
        Ok(Some(Step {
            change,
            row: Some(at),
            text: text.text,
            spans: text.spans,
            before: Some(before),
            compared,
            given: self.given(values),
            after: self
                .plan
                .with_key(&key)
                .map_or(After::Unknown, After::Where),
        }))
    }

    fn insert(&self, change: usize, values: &[NewValue]) -> Result<Step, Vec<Problem>> {
        if let Some(why) = &self.origin.fixed_rows {
            return Err(vec![(None, why.clone())]);
        }
        let mut problems = Vec::new();
        let (mut names, mut written) = (Vec::new(), Vec::new());
        for NewValue { column: at, value } in values {
            match self.value(*at, value.as_deref()) {
                Ok((column, value)) => {
                    names.push(self.dialect.written(&column.name));
                    written.push((*at, value));
                }
                Err(problem) => problems.push(problem),
            }
        }
        for (at, column) in self.origin.columns.iter().enumerate() {
            let has_value = values.iter().any(|value| value.column == at);
            if let (Unset::Needed, false, Some(its)) = (column.unset, has_value, self.column(at)) {
                let name = self.dialect.written(&its.name);
                problems.push((Some(at), format!("`{name}` needs a value")));
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        let after = self.after_insert(values);
        let write = |space: &str| {
            let mut text = Text::default();
            text.push("insert ").push(self.or_abort());
            text.push("into ").push(&self.table);
            match (names.is_empty(), self.dialect) {
                (false, _) => {
                    text.push(" (").push(&names.join(", ")).push(")");
                    text.push(space).push("values (");
                    for (number, (column, value)) in written.iter().enumerate() {
                        text.push(if number > 0 { ", " } else { "" });
                        text.value(*column, value, true);
                    }
                    text.push(")");
                }
                (true, Dialect::Postgres | Dialect::Sqlite) => {
                    text.push(" default values");
                }
                (true, Dialect::Mysql) => {
                    text.push(" () values ()");
                }
                (true, Dialect::Oracle) => {
                    let first = self.relation.columns.first();
                    let first = first.map(|column| self.dialect.written(&column.name));
                    text.push(" (").push(&first.unwrap_or_default());
                    text.push(") values (default)");
                }
            }
            let returned: Vec<String> = match after {
                After::Returned => self
                    .plan
                    .key
                    .iter()
                    .map(|key| key.written.clone())
                    .collect(),
                After::ReturnedRow => self.own_names(),
                _ => Vec::new(),
            };
            if !returned.is_empty() {
                text.push(space)
                    .push("returning ")
                    .push(&returned.join(", "));
            }
            text
        };
        let mut text = write(" ");
        if text.text.len() > LONG {
            text = write("\n");
        }
        Ok(Step {
            change,
            row: None,
            text: text.text,
            spans: text.spans,
            before: None,
            compared: Vec::new(),
            given: self.given(values),
            after,
        })
    }

    /// A table of SQLite can say that a value which must be unique takes the place of the other row,
    /// `unique on conflict replace`. That would delete a row that nobody has seen.
    fn or_abort(&self) -> &'static str {
        match self.dialect {
            Dialect::Sqlite => "or abort ",
            _ => "",
        }
    }

    fn own_names(&self) -> Vec<String> {
        let own = self.plan.own.iter().filter_map(|at| self.column(*at));
        own.map(|column| self.dialect.written(&column.name))
            .collect()
    }

    fn given(&self, values: &[NewValue]) -> Vec<Given> {
        let given = values.iter().filter_map(|value| {
            let column = self.column(value.column)?;
            let text = value.value.clone()?;
            // A text that SQLite takes for a number loses its zeros.
            let has_zeros = self.dialect == Dialect::Sqlite
                && text.len() > 1
                && text.starts_with('0')
                && text.bytes().all(|byte| byte.is_ascii_digit());
            let is_json = ["json", "jsonb"].contains(&&*column.type_name.to_lowercase());
            let kind = match self.class(column) {
                _ if is_json => GivenKind::Json,
                Class::Text | Class::National | Class::Large => GivenKind::Text,
                Class::Integer | Class::Decimal | Class::Float if has_zeros => GivenKind::Text,
                Class::Float if is_short_float(self.dialect, column) => GivenKind::ShortFloat,
                Class::Day | Class::Moment => GivenKind::Time,
                Class::Integer | Class::Decimal | Class::Float => GivenKind::Number,
                _ => return None,
            };
            Some(Given {
                column: value.column,
                text,
                kind,
            })
        });
        given.collect()
    }

    fn after_insert(&self, values: &[NewValue]) -> After {
        let given: Vec<Option<&str>> = self
            .plan
            .key()
            .map(|at| {
                let value = values.iter().find(|value| value.column == at);
                value.and_then(|value| value.value.as_deref())
            })
            .collect();
        if let Some(condition) = self.plan.with_key(&given) {
            return After::Where(condition);
        }
        match self.dialect {
            Dialect::Postgres | Dialect::Sqlite if given.is_empty() => After::ReturnedRow,
            Dialect::Postgres | Dialect::Sqlite => After::Returned,
            Dialect::Mysql => {
                let mut missing = (0..given.len()).filter(|at| given[*at].is_none());
                match (missing.next(), missing.next()) {
                    (Some(at), None)
                        if self
                            .column(self.plan.key[at].column)
                            .is_some_and(|column| column.identity.is_some()) =>
                    {
                        let others = given.iter().map(|value| value.map(str::to_owned));
                        After::Numbered(at, others.collect())
                    }
                    _ => After::Unknown,
                }
            }
            // The driver knows the place of the row that was written last.
            Dialect::Oracle => After::Unknown,
        }
    }

    fn note_settings(&mut self, changes: &[RowChange]) {
        for (number, change) in changes.iter().enumerate() {
            for value in change.values() {
                let (Some(column), Some(text)) = (self.column(value.column), &value.value) else {
                    continue;
                };
                let (class, name) = (self.class(column), &column.type_name);
                if depends_on_session(self.dialect, class, name, text) {
                    let message = format!(
                        "what this `{name}` means depends on the settings of the session, such as \
                         its time zone, and they can be others than when these rows were read"
                    );
                    self.plan.settings.push(ChangeProblem {
                        change: number,
                        column: Some(value.column),
                        message,
                        ..ChangeProblem::default()
                    });
                }
            }
        }
    }

    /// Which updates take the place of a row that another one moves away.
    fn moves<'r>(&self, changes: &[RowChange], row: impl Fn(usize) -> Option<&'r Row>) -> Moves {
        let primary = self.relation.primary_key.iter().map(|key| &key.columns);
        let unique = self.relation.unique_keys.iter().map(|key| &key.columns);
        let mut keys: Vec<Vec<usize>> = Vec::new();
        for names in primary.chain(unique) {
            let places = names.iter().map(|name| {
                let mut own = self.plan.own.iter();
                own.find(|at| self.column(**at).is_some_and(|column| column.name == *name))
            });
            // One that isn't in the result doesn't change either.
            keys.push(places.flatten().copied().collect());
        }
        let same_way = |text: &str| canonical_number(text).unwrap_or_else(|| text.to_owned());
        let mut moves = Vec::new();
        for key in keys.iter().filter(|key| !key.is_empty()) {
            // Before and after, by the number of the change.
            let mut places: Vec<(usize, Values, Values)> = Vec::new();
            for (number, change) in changes.iter().enumerate() {
                let RowChange::Update { row: at, values } = change else {
                    continue;
                };
                let Some(row) = row(*at) else { continue };
                let old = |at: &usize| row.get(*at).and_then(Cell::as_str).map(same_way);
                let new = |at: &usize| match values.iter().find(|value| value.column == *at) {
                    Some(value) => value.value.as_deref().map(same_way),
                    None => old(at),
                };
                let (before, after) =
                    (key.iter().map(old).collect(), key.iter().map(new).collect());
                if before != after {
                    places.push((number, before, after));
                }
            }
            let by_place: HashMap<&Values, usize> = places
                .iter()
                .map(|(number, before, _)| (before, *number))
                .collect();
            // Any number of rows can have no value.
            let whole = places
                .iter()
                .filter(|(_, _, after)| after.iter().all(Option::is_some));
            for (number, _, after) in whole {
                if let Some(first) = by_place.get(after) {
                    moves.push((*first, *number));
                }
            }
        }
        moves
    }

    /// Says which other tables change along, because their foreign keys ask for it.
    fn note(&mut self, changes: &[RowChange], checks_keys: bool) {
        if !checks_keys {
            let has_keys =
                !self.relation.foreign_keys.is_empty() || !self.index.referrers(self.id).is_empty();
            if has_keys {
                self.plan.notes.push(
                    "This connection doesn't check foreign keys, so nothing notices a value that \
                     points nowhere"
                        .to_owned(),
                );
            }
            return;
        }
        let has_deleted = changes
            .iter()
            .any(|change| matches!(change, RowChange::Delete { .. }));
        let changed: Vec<&str> = changes
            .iter()
            .filter(|change| change.row().is_some())
            .flat_map(RowChange::values)
            .filter_map(|value| Some(self.column(value.column)?.name.as_str()))
            .collect();
        for other in self.index.referrers(self.id) {
            let other = self.index.relation(*other);
            let name = self.dialect.written(&other.name);
            for key in &other.foreign_keys {
                if self.index.exact(&key.target_schema, &key.target_relation) != Some(self.id) {
                    continue;
                }
                let what = |action: &str| match action.to_ascii_lowercase().as_str() {
                    "cascade" => None,
                    "set null" => Some("to null"),
                    _ => Some("to their default"),
                };
                let mut notes = Vec::new();
                if let Some(action) = key.on_delete.as_deref().filter(|_| has_deleted) {
                    notes.push(match what(action) {
                        None => format!("Rows of `{name}` that belong to a deleted row go with it"),
                        Some(to) => format!(
                            "In rows of `{name}` that belong to a deleted row, the database sets \
                             the reference {to}"
                        ),
                    });
                }
                let is_moved = key
                    .target_columns
                    .iter()
                    .any(|column| changed.contains(&column.as_str()));
                if let Some(action) = key.on_update.as_deref().filter(|_| is_moved) {
                    notes.push(match what(action) {
                        None => format!("Rows of `{name}` follow a key that changes"),
                        Some(to) => format!(
                            "In rows of `{name}` that point to a key that changes, the database \
                             sets the reference {to}"
                        ),
                    });
                }
                for note in notes {
                    if !self.plan.notes.contains(&note) {
                        self.plan.notes.push(note);
                    }
                }
            }
        }
    }
}
