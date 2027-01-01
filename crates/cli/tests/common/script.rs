//! Files with statements, and one session that runs them, as `psql` or `mysql` would.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use querent_core::{
    DatabaseKind, Driver, Limits, Output, Profile, Purpose, Session, TransactionState,
    demo::test_database,
};
use querent_mysql::MysqlDriver;
use querent_oracle::OracleDriver;
use querent_postgres::PostgresDriver;
use querent_sql::{Dialect, split};
use tokio::{
    runtime::{Builder, Runtime},
    sync::mpsc,
};

use super::{PATIENCE, Terminal};

/// A session next to those of the program, which can keep a lock for as long as it likes.
pub struct Server {
    runtime: Runtime,
    session: Box<dyn Session>,
}

impl Server {
    pub fn connect(kind: DatabaseKind, port: u16) -> Self {
        Self::connect_as(test_database(kind, port))
    }

    pub fn connect_as(profile: Profile) -> Self {
        let driver: Box<dyn Driver> = match profile.kind {
            DatabaseKind::Postgres => Box::new(PostgresDriver),
            DatabaseKind::Oracle => Box::new(OracleDriver),
            _ => Box::new(MysqlDriver),
        };
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let session = runtime.block_on(driver.connect(&profile, Purpose::User));
        Self {
            session: session.unwrap(),
            runtime,
        }
    }

    /// Returns the first value, if there is one.
    pub fn run(&mut self, statement: &str) -> String {
        let (sender, mut output) = mpsc::channel(100);
        let ran = self.session.run(statement, Limits::default(), sender);
        let ran = self.runtime.block_on(ran);
        ran.unwrap_or_else(|error| panic!("{statement}: {error:?}"));
        let mut first = String::new();
        while let Ok(output) = output.try_recv() {
            if let Output::Rows(rows) = output
                && first.is_empty()
            {
                first = rows[0][0].as_str().unwrap().to_owned();
            }
        }
        first
    }

    /// Asks until somebody waits, because nobody knows how long that takes. The program in the
    /// terminal goes on only when somebody reads what it writes.
    pub fn wait_for(&mut self, question: &str, answer: &str, terminal: &mut Terminal) {
        let start = Instant::now();
        while self.run(question) != answer {
            terminal.catch_up();
            let (waited, seen) = (start.elapsed(), terminal.seen());
            assert!(waited < PATIENCE, "{question}: {seen}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn close(self) {
        assert_eq!(self.session.transaction(), TransactionState::Idle);
        self.runtime.block_on(self.session.close());
    }
}

/// Runs each statement of a file. Returns the last value.
pub fn run_all(kind: DatabaseKind, port: u16, script: &str) -> String {
    let mut server = Server::connect(kind, port);
    let mut last = String::new();
    let mut statements: Vec<&str> = split(script, Dialect::of(kind))
        .into_iter()
        .map(|piece| &script[piece.body])
        .filter(|statement| !statement.is_empty())
        .collect();
    if kind == DatabaseKind::Oracle {
        // Nothing else commits there.
        statements.push("commit");
    }
    for statement in statements {
        let value = server.run(statement);
        if !value.is_empty() {
            last = value;
        }
    }
    server.close();
    last
}
