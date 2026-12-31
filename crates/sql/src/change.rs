//! Turns changes of rows into statements: one for each row, only with the columns that have
//! changed.
//!
//! What is written here is what the user sees and what runs, so values stand in it as they are
//! written in SQL. An `update` or `delete` names its row by the key, and an `update` also by the
//! old values of what it changes, where the database can compare them exactly. The engine reads
//! each row first and compares it with what is on the screen, see `save.rs` there.

use querent_core::{
    Cell, ChangeProblem, NewValue, Origin, Row, RowChange, TablePath, Unset,
    catalog::{Relation, RelationColumn},
};

use crate::{
    Dialect, Index,
    index::RelationId,
    literal::{Class, class, is_sure_key, literal, quoted, still},
    write::qualified,
};

/// What has to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// What is deleted comes first and what is new last, so that a key can be used again.
    pub steps: Vec<Step>,
    /// The columns of the result that the table has. Rows are read again with these.
    pub own: Vec<usize>,
    /// What else will happen, in words for people.
    pub notes: Vec<String>,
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
    /// Finds the row before, by its key alone.
    pub before: Option<String>,
    /// The columns of the result that must not have changed since.
    pub compared: Vec<usize>,
    /// Numbers and texts that the user has given, by the column of the result. Other types have
    /// several ways to write the same value.
    pub given: Vec<(usize, String)>,
    pub after: After,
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
        let parts = self.key.iter().zip(values).map(|(column, value)| {
            let value = (*value)?;
            let value = literal(self.dialect, column.class, &column.type_name, Some(value)).ok()?;
            Some(format!("{} = {value}", column.written))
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
    relation: &'a Relation,
    table: String,
    plan: Plan,
}

/// `row` gives a row of the result by its number.
pub fn plan<'r>(
    index: &Index,
    origin: &Origin,
    changes: &[RowChange],
    row: impl Fn(usize) -> Option<&'r Row>,
) -> Result<Plan, Vec<ChangeProblem>> {
    let all = |message: &str| {
        vec![ChangeProblem {
            change: 0,
            column: None,
            message: message.to_owned(),
            error: None,
        }]
    };
    let Some(table) = &origin.table else {
        return Err(all(origin
            .problem
            .as_deref()
            .unwrap_or("nothing can be changed here")));
    };
    let gone = "the table isn't there any more";
    let id = index
        .exact(&table.schema, &table.relation)
        .ok_or_else(|| all(gone))?;
    let dialect = index.dialect;
    let mut writer = Writer {
        dialect,
        index,
        origin,
        id,
        relation: index.relation(id),
        table: qualified(&table.schema, &table.relation, dialect),
        plan: Plan {
            steps: Vec::new(),
            own: Vec::new(),
            notes: Vec::new(),
            look_first: (dialect == Dialect::Mysql).then(|| look_first(table, dialect)),
            read: String::new(),
            key: Vec::new(),
            dialect,
        },
    };
    writer.prepare().ok_or_else(|| all(gone))?;
    let mut problems = Vec::new();
    let mut seen: Vec<(Vec<&str>, usize)> = Vec::new();
    for (number, change) in changes.iter().enumerate() {
        let problem = |(column, message)| ChangeProblem {
            change: number,
            column,
            message,
            error: None,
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
    writer.note(changes);
    let mut plan = writer.plan;
    plan.steps.sort_by_key(|step| match step.after {
        After::Gone => 0,
        _ if step.row.is_some() => 1,
        _ => 2,
    });
    Ok(plan)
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
    fn column(&self, at: usize) -> Option<&'a RelationColumn> {
        let source = self.origin.columns.get(at)?.source.as_ref()?;
        let table = self.origin.table.as_ref()?;
        if (&source.schema, &source.relation) != (&table.schema, &table.relation) {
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
        if self.plan.key.is_empty() {
            return None;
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
                Some(Cell::Text(value)) if is_sure_key(self.dialect, column.class, value) => {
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

    fn find(&self, row: &Row) -> Option<String> {
        let values: Vec<Option<&str>> = self
            .plan
            .key()
            .map(|at| row.get(at).and_then(Cell::as_str))
            .collect();
        self.plan.with_key(&values)
    }

    fn delete(&self, change: usize, at: usize, row: &Row) -> Result<Option<Step>, Vec<Problem>> {
        if let Some(why) = &self.origin.fixed_rows {
            return Err(vec![(None, why.clone())]);
        }
        let Some(condition) = self.find(row) else {
            return Err(vec![(None, "nobody can find this row again".to_owned())]);
        };
        Ok(Some(Step {
            change,
            row: Some(at),
            text: format!("delete from {} where {condition}", self.table),
            before: Some(condition),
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
        literal(self.dialect, self.class(column), &column.type_name, value)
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
                        conditions.extend(still(
                            self.dialect,
                            self.class(column),
                            &column.type_name,
                            &name,
                            old,
                        ));
                    }
                    sets.push(format!("{name} = {written}"));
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
        let Some(before) = self.find(row) else {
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
        conditions.insert(0, before.clone());
        Ok(Some(Step {
            change,
            row: Some(at),
            text: format!(
                "update {} set {} where {}",
                self.table,
                sets.join(", "),
                conditions.join(" and ")
            ),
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
        for value in values {
            match self.value(value.column, value.value.as_deref()) {
                Ok((column, value)) => {
                    names.push(self.dialect.written(&column.name));
                    written.push(value);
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
        let mut text = format!("insert into {}", self.table);
        text.push_str(&match (names.is_empty(), self.dialect) {
            (false, _) => format!(" ({}) values ({})", names.join(", "), written.join(", ")),
            (true, Dialect::Postgres | Dialect::Sqlite) => " default values".to_owned(),
            (true, Dialect::Mysql) => " () values ()".to_owned(),
            (true, Dialect::Oracle) => {
                let first = self.relation.columns.first();
                let first =
                    first.map_or(String::new(), |column| self.dialect.written(&column.name));
                format!(" ({first}) values (default)")
            }
        });
        if after == After::Returned {
            let key: Vec<&str> = self
                .plan
                .key
                .iter()
                .map(|key| key.written.as_str())
                .collect();
            text.push_str(" returning ");
            text.push_str(&key.join(", "));
        }
        Ok(Step {
            change,
            row: None,
            text,
            before: None,
            compared: Vec::new(),
            given: self.given(values),
            after,
        })
    }

    fn given(&self, values: &[NewValue]) -> Vec<(usize, String)> {
        let is_plain = |class| {
            matches!(
                class,
                Class::Integer | Class::Decimal | Class::Float | Class::Text | Class::National
            )
        };
        let given = values.iter().filter_map(|value| {
            let column = self.column(value.column)?;
            let text = value
                .value
                .clone()
                .filter(|_| is_plain(self.class(column)))?;
            Some((value.column, text))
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

    /// Says which other tables change along, because their foreign keys ask for it.
    fn note(&mut self, changes: &[RowChange]) {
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
                for mut note in notes {
                    if self.dialect == Dialect::Sqlite {
                        note.push_str(", if this connection enforces foreign keys");
                    }
                    if !self.plan.notes.contains(&note) {
                        self.plan.notes.push(note);
                    }
                }
            }
        }
    }
}
