//! The list of databases that this program can talk to.

use std::sync::Arc;

use querent_core::{Driver, demo::DemoDriver};
// Until the list below names its driver.
use querent_postgres as _;

pub fn all() -> Vec<Arc<dyn Driver>> {
    vec![
        Arc::new(DemoDriver),
        // One line for each driver, for example `Arc::new(querent_postgres::PostgresDriver),`.
    ]
}
