//! The list of databases that this program can talk to.

use std::sync::Arc;

use querent_core::{Driver, demo::DemoDriver};
use querent_oracle::OracleDriver;
use querent_postgres::PostgresDriver;

pub fn all() -> Vec<Arc<dyn Driver>> {
    vec![
        Arc::new(DemoDriver),
        Arc::new(PostgresDriver),
        Arc::new(OracleDriver),
    ]
}
