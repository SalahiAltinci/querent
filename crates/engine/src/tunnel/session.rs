//! A session that keeps its tunnel open, and tells when it was lost together with the tunnel.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use querent_core::{
    Cancel, Converted, Error, ErrorKind, Limits, LoadError, LoadRow, LoadTarget, Output, Session,
    Summary, TransactionState,
    catalog::{Catalog, ObjectPath},
};
use tokio::{sync::mpsc, time::timeout};

use super::Lease;

pub struct Tunneled {
    /// Before the tunnel, because it says goodbye through it.
    session: Box<dyn Session>,
    lease: Lease,
}

impl Tunneled {
    pub fn new(session: Box<dyn Session>, lease: Lease) -> Self {
        Self { session, lease }
    }
}

impl Lease {
    async fn explain_load<T>(&self, result: Result<T, LoadError>) -> Result<T, LoadError> {
        let LoadError { error, row, column } = match result {
            Ok(value) => return Ok(value),
            Err(failure) => failure,
        };
        let explained = self.explain(Err(*error)).await;
        explained.map_err(|error| LoadError {
            error: Box::new(error),
            row,
            column,
        })
    }

    /// Says so when a session was lost because of the tunnel.
    async fn explain<T>(&self, result: Result<T, Error>) -> Result<T, Error> {
        let Err(error) = result else {
            return result;
        };
        let tunnel = &self.0;
        // `ssh` closes the connection a moment before it is gone itself.
        let ended = timeout(Duration::from_millis(200), tunnel.ended.cancelled());
        if error.kind != ErrorKind::Lost || ended.await.is_err() {
            return Err(error);
        }
        let broken = tunnel.broken();
        let mut detail = broken.message;
        if let Some(words) = broken.detail {
            detail += &format!(":\n{words}");
        }
        Err(error.detail(detail))
    }
}

#[async_trait]
impl Session for Tunneled {
    async fn run(
        &mut self,
        statement: &str,
        limits: Limits,
        output: mpsc::Sender<Output>,
    ) -> Result<Summary, Error> {
        let result = self.session.run(statement, limits, output).await;
        self.lease.explain(result).await
    }

    fn canceler(&self) -> Arc<dyn Cancel> {
        self.session.canceler()
    }

    fn transaction(&self) -> TransactionState {
        self.session.transaction()
    }

    fn is_lost(&self) -> bool {
        self.session.is_lost()
    }

    fn keeps_failed_schema_changes(&self) -> bool {
        self.session.keeps_failed_schema_changes()
    }

    async fn catalog(&mut self) -> Result<Catalog, Error> {
        let result = self.session.catalog().await;
        self.lease.explain(result).await
    }

    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error> {
        let result = self.session.definition(object).await;
        self.lease.explain(result).await
    }

    async fn for_files(&mut self) -> Result<(), Error> {
        let result = self.session.for_files().await;
        self.lease.explain(result).await
    }

    async fn load(&mut self, target: &LoadTarget, rows: &[LoadRow]) -> Result<u64, LoadError> {
        let loaded = self.session.load(target, rows).await;
        self.lease.explain_load(loaded).await
    }

    async fn structure(&mut self, target: &LoadTarget, lock: bool) -> Result<String, Error> {
        let result = self.session.structure(target, lock).await;
        self.lease.explain(result).await
    }

    async fn convert(
        &mut self,
        target: &LoadTarget,
        exists: bool,
        rows: &[LoadRow],
    ) -> Result<Vec<Vec<Option<Converted>>>, LoadError> {
        let converted = self.session.convert(target, exists, rows).await;
        self.lease.explain_load(converted).await
    }

    async fn close(self: Box<Self>) {
        self.session.close().await;
        drop(self.lease);
    }
}
