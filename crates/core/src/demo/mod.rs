//! A small database in memory, for tests and for trying Querent without a server.
//!
//! The connection `demo` exists when the engine runs with `QUERENT_DEMO=1`. With
//! `QUERENT_DEMO=test` there are also connections to the databases that `scripts/test-db.sh`
//! starts, so that a driver can be tried without a connection file.
//!
//! The schema `shop` has the tables `customers`, `products`, `orders` and `order_lines`, the
//! view `customer_totals`, and some functions. The driver understands one statement at a time,
//! in any case, with comments and an optional semicolon at the end:
//!
//! | Statement | What it does |
//! |---|---|
//! | `select * from orders limit 2` | Reads a table or the view. `shop.` and `limit` are optional. |
//! | `select 1`, `select 'text'`, `select null` | Returns the value. |
//! | `select rows(1000000)` | Returns this many rows. |
//! | `select rows(5000, 10)` | The same, spread over 10 seconds. At the row limit it goes on without sending, unless the caller says that it only reads. |
//! | `select text(20000)` | Returns one text of this many characters. |
//! | `select sleep(1.5)` | Waits, then returns one row. |
//! | `select notice('hello')` | Sends a notice, then returns one row. |
//! | `select fail('broken')` | Fails with this message at the position of the text. |
//! | `select fail('broken', 'hello')` | The same, after a notice. |
//! | `select disconnect()` | Loses the connection. |
//! | `insert into orders ...`, also `update`, `delete`, `truncate` | Pretends to write: it reports changed rows but changes nothing. |
//! | `create ...`, `alter ...`, `drop ...` | Pretends to change the schema. |
//! | `begin`, `commit`, `rollback` | Control the transaction. An error makes it fail, as in PostgreSQL. |

mod shop;
mod statement;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use tokio::{
    sync::{Notify, mpsc},
    time::sleep,
};

use self::statement::Statement;
use crate::{
    Access, AgentAccess, Cancel, Cell, Column, DatabaseKind, Driver, Error, ErrorKind, Limits,
    Notice, Output, Profile, ProfileStore, Purpose, Row, Secret, Session, StoreError, Summary,
    TransactionState, ValueKind,
    catalog::{Catalog, ObjectPath},
    facts::{Facts, Question},
};

pub const NAME: &str = "demo";

/// Rows of one batch.
const BATCH: usize = 500;

/// Adds fixed connections to another store. They work while the other one is locked, and win
/// over connections of the same name.
pub struct WithDemo<S> {
    store: S,
    extra: BTreeMap<String, Profile>,
}

impl<S: ProfileStore> WithDemo<S> {
    /// `setting` is the value of `QUERENT_DEMO`.
    pub fn new(store: S, setting: Option<&str>) -> Self {
        let mut extra = BTreeMap::new();
        if matches!(setting, Some("1" | "test")) {
            extra.insert(NAME.to_owned(), profile());
        }
        if setting == Some("test") {
            // The other databases of `compose.yaml` follow with their drivers.
            let postgres = test_database(DatabaseKind::Postgres, 54329);
            extra.insert("test-postgres".to_owned(), postgres);
            let mysql = test_database(DatabaseKind::Mysql, 33069);
            extra.insert("test-mysql".to_owned(), mysql);
        }
        Self { store, extra }
    }
}

impl<S: ProfileStore> ProfileStore for WithDemo<S> {
    fn names(&self) -> Result<Vec<String>, StoreError> {
        let mut names = self.store.names()?;
        names.extend(self.extra.keys().cloned());
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn load(&self, name: &str) -> Result<Profile, StoreError> {
        match self.extra.get(name) {
            Some(profile) => Ok(profile.clone()),
            None => self.store.load(name),
        }
    }

    fn is_locked(&self) -> bool {
        self.store.is_locked()
    }

    fn unlock(&self, passphrase: &Secret) -> Result<(), StoreError> {
        self.store.unlock(passphrase)
    }
}

/// How to reach one of the databases in `compose.yaml`. Also for the live tests of drivers.
pub fn test_database(kind: DatabaseKind, port: u16) -> Profile {
    let querent = || "querent".to_owned();
    Profile {
        host: Some("127.0.0.1".to_owned()),
        port: Some(port),
        database: Some(querent()),
        user: Some(querent()),
        password: Some(Secret::new(querent())),
        agents: AgentAccess::Rows,
        ..Profile::new(kind)
    }
}

/// The profile of the demo connection. Agents may read its rows, there is nothing to hide.
pub fn profile() -> Profile {
    Profile {
        agents: AgentAccess::Rows,
        ..Profile::new(DatabaseKind::Demo)
    }
}

pub fn catalog() -> Catalog {
    shop::catalog()
}

pub struct DemoDriver;

#[async_trait]
impl Driver for DemoDriver {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::Demo
    }

    async fn connect(
        &self,
        profile: &Profile,
        purpose: Purpose,
    ) -> Result<Box<dyn Session>, Error> {
        Ok(Box::new(DemoSession {
            purpose,
            read_only: purpose == Purpose::Agent || profile.access == Access::ReadOnly,
            transaction: TransactionState::Idle,
            lost: false,
            running: Arc::default(),
        }))
    }
}

struct DemoSession {
    purpose: Purpose,
    read_only: bool,
    transaction: TransactionState,
    lost: bool,
    running: Arc<Running>,
}

/// Wakes the statement that is running, if there is one.
#[derive(Default)]
struct Running(Mutex<Option<Arc<Notify>>>);

impl Running {
    fn set(&self, statement: Option<Arc<Notify>>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = statement;
    }
}

#[async_trait]
impl Cancel for Running {
    async fn cancel(&self) -> Result<(), Error> {
        let statement = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(statement) = &*statement {
            statement.notify_one();
        }
        Ok(())
    }
}

#[async_trait]
impl Session for DemoSession {
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        let stop = Arc::new(Notify::new());
        self.running.set(Some(Arc::clone(&stop)));
        let too_long = async {
            match limits.time {
                Some(time) => sleep(time).await,
                None => std::future::pending().await,
            }
        };
        let result = tokio::select! {
            result = self.execute(statement, limits, &output) => result,
            () = stop.notified() => {
                Err(Error::new(ErrorKind::Cancelled, "the statement was cancelled"))
            }
            () = too_long => Err(Error::new(ErrorKind::Timeout, "the statement took too long")),
        };
        self.running.set(None);
        if result.is_err() && self.transaction == TransactionState::Open {
            self.transaction = TransactionState::Failed;
        }
        result
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        Arc::clone(&self.running) as Arc<dyn Cancel>
    }

    fn transaction(&self) -> TransactionState {
        self.transaction
    }

    fn is_lost(&self) -> bool {
        self.lost
    }

    fn keeps_failed_schema_changes(&self) -> bool {
        false
    }

    fn refuses_writes(&self) -> bool {
        self.read_only
    }

    async fn facts(&mut self, question: &Question) -> Result<Facts, Error> {
        Ok(shop::facts(question))
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        Ok(catalog())
    }

    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error> {
        shop::definition(object)
    }

    async fn close(self: Box<Self>) {}
}

impl DemoSession {
    async fn execute(
        &mut self,
        text: &str,
        limits: Limits,
        output: &mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        let statement = statement::parse(text)?;
        if self.transaction == TransactionState::Failed
            && !matches!(statement, Statement::Commit | Statement::Rollback)
        {
            return Err(Error::new(
                ErrorKind::Statement,
                "the transaction has failed, statements are ignored until it ends",
            )
            .code("25P02"));
        }
        match statement {
            Statement::Begin | Statement::Commit | Statement::Rollback
                if self.purpose == Purpose::Agent =>
            {
                Err(Error::new(
                    ErrorKind::ReadOnly,
                    "sessions of agents have no transactions of their own",
                ))
            }
            Statement::Begin => {
                self.transaction = TransactionState::Open;
                Ok(Summary::default())
            }
            Statement::Commit | Statement::Rollback => {
                self.transaction = TransactionState::Idle;
                Ok(Summary::default())
            }
            Statement::Write { .. } | Statement::ChangeSchema { temporary: false }
                if self.read_only =>
            {
                Err(Error::new(ErrorKind::ReadOnly, "this session is read-only").code("25006"))
            }
            Statement::Write { affected } => Ok(Summary {
                affected: Some(affected),
                truncated: false,
            }),
            Statement::ChangeSchema { .. } => Ok(Summary::default()),
            Statement::Read { relation, limit } => {
                let (columns, rows) = shop::rows(&relation);
                send(output, Output::Columns(columns)).await;
                let count = rows.len().min(limit);
                let row = |i: usize| -> Row {
                    rows[i]
                        .iter()
                        .map(|cell| match cell {
                            Some(text) => Cell::text(text, limits.cell),
                            None => Cell::Null,
                        })
                        .collect()
                };
                Ok(send_rows(output, limits, count, Duration::ZERO, row).await)
            }
            Statement::Rows { count, time } => {
                let columns = vec![
                    column("n", "integer", ValueKind::Number),
                    column("label", "text", ValueKind::Text),
                ];
                send(output, Output::Columns(columns)).await;
                let row = |i: usize| {
                    vec![
                        Cell::text(&(i + 1).to_string(), limits.cell),
                        Cell::text(&format!("row {}", i + 1), limits.cell),
                    ]
                };
                Ok(send_rows(output, limits, count, time, row).await)
            }
            Statement::Value(value) => Ok(one_value(output, limits, value.as_deref()).await),
            Statement::Sleep(time) => {
                sleep(time).await;
                Ok(one_value(output, limits, Some("done")).await)
            }
            Statement::Notice(message) => {
                send_notice(output, message).await;
                Ok(one_value(output, limits, Some("done")).await)
            }
            Statement::Fail {
                message,
                position,
                notice,
            } => {
                if let Some(notice) = notice {
                    send_notice(output, notice).await;
                }
                Err(Error::new(ErrorKind::Statement, message)
                    .code("P0001")
                    .detail("The statement asked for this error.")
                    .hint("Leave out fail() to avoid it.")
                    .position(position))
            }
            Statement::Disconnect => {
                self.lost = true;
                Err(Error::new(
                    ErrorKind::Lost,
                    "the connection to the database broke",
                ))
            }
        }
    }
}

async fn send_notice(output: &mpsc::Sender<Output>, message: String) {
    let notice = Notice {
        severity: "NOTICE".to_owned(),
        code: None,
        message,
        detail: None,
        hint: None,
    };
    send(output, Output::Notice(notice)).await;
}

async fn one_value(output: &mpsc::Sender<Output>, limits: Limits, value: Option<&str>) -> Summary {
    let columns = vec![column("value", "text", ValueKind::Text)];
    send(output, Output::Columns(columns)).await;
    send_rows(output, limits, 1, Duration::ZERO, |_| {
        vec![value.map_or(Cell::Null, |value| Cell::text(value, limits.cell))]
    })
    .await
}

/// Sends the first rows out of `count`, evenly spread over `time`.
async fn send_rows(
    output: &mpsc::Sender<Output>,
    limits: Limits,
    count: usize,
    time: Duration,
    row: impl Fn(usize) -> Row,
) -> Summary {
    let wanted = count.min(limits.rows);
    let batches = count.div_ceil(BATCH).max(1);
    let pause = time / u32::try_from(batches).unwrap_or(u32::MAX);
    let mut sent = 0;
    let mut enough = wanted == 0;
    for _ in 0..batches {
        // What is left is only the time that a real statement would take.
        if enough && (!limits.may_write || pause.is_zero()) {
            break;
        }
        if !pause.is_zero() {
            sleep(pause).await;
        }
        if !enough {
            let end = (sent + BATCH).min(wanted);
            if send(output, Output::Rows((sent..end).map(&row).collect())).await {
                sent = end;
            }
            enough = sent == wanted || output.is_closed();
        }
    }
    Summary {
        affected: None,
        truncated: sent < count,
    }
}

/// False when the receiver has enough.
async fn send(output: &mpsc::Sender<Output>, message: Output) -> bool {
    output.send(message).await.is_ok()
}

fn column(name: &str, type_name: &str, kind: ValueKind) -> Column {
    Column {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        kind,
        source: None,
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::Instant;

    use super::*;
    use crate::catalog::ObjectKind;

    async fn session(purpose: Purpose) -> Box<dyn Session> {
        DemoDriver.connect(&profile(), purpose).await.unwrap()
    }

    /// Runs a statement and collects what it sends.
    async fn run(
        session: &mut dyn Session,
        statement: &str,
        limits: Limits,
    ) -> (Result<Summary, Error>, Vec<Output>) {
        let (sender, mut receiver) = mpsc::channel(4);
        let collect = async {
            let mut outputs = Vec::new();
            while let Some(output) = receiver.recv().await {
                outputs.push(output);
            }
            outputs
        };
        tokio::join!(session.run(statement, limits, sender), collect)
    }

    fn rows(outputs: &[Output]) -> Vec<&Row> {
        outputs
            .iter()
            .filter_map(|output| match output {
                Output::Rows(rows) => Some(rows),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[tokio::test]
    async fn reads_every_relation_of_its_catalog() {
        let mut session = session(Purpose::User).await;
        for relation in &session.catalog().await.unwrap().schemas[0].relations {
            let statement = format!("SELECT * FROM shop.{} ; -- all of it", relation.name);
            let (summary, outputs) = run(&mut *session, &statement, Limits::default()).await;
            assert!(!summary.unwrap().truncated);
            let Output::Columns(columns) = &outputs[0] else {
                panic!("no columns first: {outputs:?}")
            };
            let names: Vec<_> = columns.iter().map(|column| &column.name).collect();
            let expected: Vec<_> = relation.columns.iter().map(|column| &column.name).collect();
            assert_eq!(names, expected);
            assert!(rows(&outputs).len() >= 3);
            assert!(rows(&outputs).iter().all(|row| row.len() == columns.len()));
        }
    }

    #[tokio::test]
    async fn stops_at_the_row_limit_and_when_nobody_listens() {
        let mut session = session(Purpose::User).await;
        let limits = Limits {
            rows: 1200,
            ..Limits::default()
        };
        let (summary, outputs) = run(&mut *session, "select rows(2000)", limits).await;
        assert!(summary.unwrap().truncated);
        assert_eq!(rows(&outputs).len(), 1200);

        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);
        let summary = session.run("select rows(2000)", limits, sender).await;
        assert!(summary.unwrap().truncated);
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_statement_that_may_write_goes_on_after_the_limit() {
        let mut session = session(Purpose::User).await;
        for (may_write, seconds) in [(true, 10), (false, 1)] {
            let limits = Limits {
                rows: BATCH,
                may_write,
                ..Limits::default()
            };
            let started = Instant::now();
            let statement = "select rows(5000, 10)";
            let (summary, outputs) = run(&mut *session, statement, limits).await;
            assert!(summary.unwrap().truncated);
            assert_eq!(rows(&outputs).len(), BATCH);
            assert_eq!(started.elapsed().as_secs(), seconds);

            let (sender, receiver) = mpsc::channel(1);
            drop(receiver);
            let started = Instant::now();
            session.run(statement, limits, sender).await.unwrap();
            assert_eq!(started.elapsed().as_secs(), seconds);
        }
    }

    #[tokio::test]
    async fn an_error_fails_the_transaction_until_it_ends() {
        let mut session = session(Purpose::User).await;
        let limits = Limits::default();
        run(&mut *session, "begin", limits).await.0.unwrap();
        assert_eq!(session.transaction(), TransactionState::Open);
        let error = run(&mut *session, "/* ä */ select fail('no')", limits)
            .await
            .0
            .unwrap_err();
        assert_eq!((error.message.as_str(), error.position), ("no", Some(20)));
        assert_eq!(session.transaction(), TransactionState::Failed);
        run(&mut *session, "select 1", limits).await.0.unwrap_err();
        run(&mut *session, "rollback", limits).await.0.unwrap();
        assert_eq!(session.transaction(), TransactionState::Idle);
    }

    #[tokio::test]
    async fn agents_and_read_only_profiles_cannot_write() {
        let read_only = Profile {
            access: Access::ReadOnly,
            ..profile()
        };
        let sessions = [
            session(Purpose::Agent).await,
            DemoDriver.connect(&read_only, Purpose::User).await.unwrap(),
        ];
        for mut session in sessions {
            for statement in ["delete from orders", "drop table orders"] {
                let result = run(&mut *session, statement, Limits::default()).await.0;
                assert_eq!(result.unwrap_err().kind, ErrorKind::ReadOnly);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_statement_can_be_cancelled_and_timed_out() {
        let mut session = session(Purpose::User).await;
        let canceler = session.canceler();
        canceler.cancel().await.unwrap();
        let limits = Limits {
            time: Some(Duration::from_secs(5)),
            ..Limits::default()
        };
        let result = run(&mut *session, "select sleep(1)", limits).await.0;
        assert!(result.is_ok(), "an early cancel must not hit it");

        let result = run(&mut *session, "select sleep(9)", limits).await.0;
        assert_eq!(result.unwrap_err().kind, ErrorKind::Timeout);

        let stop = async {
            sleep(Duration::from_secs(1)).await;
            canceler.cancel().await.unwrap();
        };
        let ((result, _), ()) = tokio::join!(
            run(&mut *session, "select sleep(9)", Limits::default()),
            stop
        );
        assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled);
        run(&mut *session, "select 1", limits).await.0.unwrap();
    }

    #[tokio::test]
    async fn every_object_of_the_catalog_has_a_definition() {
        let mut session = session(Purpose::User).await;
        let schema = session.catalog().await.unwrap().schemas.remove(0);
        for relation in &schema.relations {
            let path = ObjectPath::new(ObjectKind::Relation, "shop", &relation.name);
            let sql = session.definition(&path).await.unwrap();
            assert!(sql.starts_with("CREATE "), "{sql}");
        }
        for routine in &schema.routines {
            let path = ObjectPath::new(ObjectKind::Routine, "shop", &routine.name);
            session.definition(&path).await.unwrap();
        }
        let path = ObjectPath::new(ObjectKind::Relation, "shop", "nothing");
        let error = session.definition(&path).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound);
    }
}
