//! The list of databases that this program can talk to.

use std::sync::Arc;

use querent_core::{Driver, demo::DemoDriver};
use querent_mysql::MysqlDriver;
use querent_oracle::OracleDriver;
use querent_postgres::PostgresDriver;
use querent_redis::RedisDriver;
use querent_sqlite::SqliteDriver;

pub fn all() -> Vec<Arc<dyn Driver>> {
    vec![
        Arc::new(DemoDriver),
        Arc::new(PostgresDriver),
        Arc::new(MysqlDriver),
        Arc::new(OracleDriver),
        Arc::new(SqliteDriver),
        Arc::new(RedisDriver),
    ]
}
