//! Finds the words for a request: looks up its names in the catalog, and counts the rows that an
//! `update` or `delete` means. Nothing here runs anything that the agent has written, apart from
//! conditions of which every part is known to compute only.

use std::{sync::Arc, time::Duration};

use querent_core::{
    Access, DatabaseKind, Effect, Limits, Profile, Purpose, Session, catalog::Catalog,
};
use querent_protocol::{RpcError, methods::RequestedStatement};
use querent_sql::{Asked, Dialect, World, explain};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::{Engine, internal, results::Collector, session};

/// After that the words say that nobody knows what the names stand for.
const CATALOG_IN: Duration = Duration::from_secs(30);
/// For each `update` or `delete`.
const COUNT_IN: Duration = Duration::from_secs(3);
/// For all of a request.
const COUNT_ALL_IN: Duration = Duration::from_secs(10);
/// How long a session may take to react.
const PATIENCE: Duration = Duration::from_secs(1);

impl Engine {
    /// The catalog of the user, whose login runs the statements. `None` when it can't be had.
    async fn catalog_for_words(
        self: &Arc<Self>,
        connection: &str,
        profile: &Profile,
        refresh: bool,
    ) -> Option<Arc<Catalog>> {
        // Redis has no names that could mean something else.
        Dialect::of(profile.kind)?;
        let load = self.catalog(connection, profile.clone(), Purpose::User, refresh);
        timeout(CATALOG_IN, load).await.ok()?.ok()
    }

    /// What the statements do, and whether their names could be looked up, or why the user can't be
    /// asked for them.
    pub async fn find_words(
        self: &Arc<Self>,
        connection: &str,
        profile: &Profile,
        asked: Vec<Asked>,
    ) -> Result<Result<(Vec<Asked>, bool), String>, RpcError> {
        // Somebody can have changed something since the last time, also without Querent.
        let catalog = self.catalog_for_words(connection, profile, true).await;
        let is_known = catalog.is_some();
        let found = explained(asked, profile, catalog).await?;
        let mut asked = match found {
            Ok(asked) => asked,
            Err(why) => return Ok(Err(why)),
        };
        // From here on nothing may refuse the request: the agent could learn from that how many
        // rows its condition means.
        if asked.iter().any(|one| one.count.is_some()) {
            self.count(connection, profile, &mut asked).await;
        }
        Ok(Ok((asked, is_known)))
    }

    /// Whether the words still say what the statements do, or why not. Only the numbers of rows may
    /// differ, which is looked at when they run.
    pub async fn are_words_true(
        self: &Arc<Self>,
        connection: &str,
        profile: &Profile,
        asked: &[Asked],
        shown: &[RequestedStatement],
    ) -> Result<(), &'static str> {
        // Whatever Querent has changed itself since then has made the old one outdated.
        let catalog = self.catalog_for_words(connection, profile, false).await;
        if catalog.is_none() {
            return Err(
                "The names in the statements couldn't be looked up in the database again, so \
                 nobody knows whether the words still say what would happen. Nothing was run. It \
                 can be asked for again.",
            );
        }
        const CHANGED: &str = "The database has changed since the request was made, so its words \
                               don't say any more what would happen. Nothing was run. It can be \
                               asked for again, and then the words are new.";
        let Ok(Ok(now)) = explained(asked.to_vec(), profile, catalog).await else {
            return Err(CHANGED);
        };
        let are_same = now.len() == shown.len()
            && now.iter().zip(shown).all(|(now, shown)| {
                now.effects.len() == shown.does.len()
                    && now.effects.iter().all(|one| {
                        let mut shown = shown.does.iter();
                        shown.any(|other| is_same(one, other))
                    })
            });
        if are_same { Ok(()) } else { Err(CHANGED) }
    }

    async fn count(self: &Arc<Self>, connection: &str, profile: &Profile, asked: &mut [Asked]) {
        let until = Instant::now() + COUNT_ALL_IN;
        let profile = Profile {
            access: Access::ReadOnly,
            ..profile.clone()
        };
        let signed_in = self.sign_in(connection, &profile, Purpose::User);
        let Ok(Ok(mut database)) = timeout_at(until, signed_in).await else {
            return;
        };
        for one in asked {
            let Some(count) = one.count.clone() else {
                continue;
            };
            let end = until.min(Instant::now() + COUNT_IN);
            let rows = first_value(&mut *database, &count.rows, end).await;
            let rows = rows.flatten().and_then(|text| text.parse().ok());
            // When nothing is left of the time, nobody has seen whether there are others.
            let others = match rows {
                Some(_) => first_value(&mut *database, &count.others, end).await,
                None => None,
            };
            one.counted(rows, others.map(|value| value.is_some()));
            if database.is_lost() {
                return;
            }
        }
        if timeout(PATIENCE, database.close()).await.is_err() {
            info!(connection, "session for counting did not close in time");
        }
    }
}

fn is_same(one: &Effect, other: &Effect) -> bool {
    (&one.what, &one.of, one.maybe_more) == (&other.what, &other.of, other.maybe_more)
}

/// Comparing with a large catalog takes a moment, and others wait meanwhile.
async fn explained(
    mut asked: Vec<Asked>,
    profile: &Profile,
    catalog: Option<Arc<Catalog>>,
) -> Result<Result<Vec<Asked>, String>, RpcError> {
    let kind = profile.kind;
    // SQLite knows of keys, and follows them only when it is told to.
    let follows_keys = kind != DatabaseKind::Sqlite
        || profile.options.get("foreign-keys").map(String::as_str) == Some("true");
    let work = tokio::task::spawn_blocking(move || {
        let dialect = Dialect::of(kind).unwrap_or(Dialect::Postgres);
        let world = World::new(dialect, catalog.as_deref(), follows_keys);
        explain(&mut asked, kind, world).map(|()| asked)
    });
    work.await
        .map_err(|_| internal("reading the statements failed"))
}

/// The first value of the first row, or `Some(None)` without a row. `None` when there was no
/// answer in time.
async fn first_value(
    database: &mut dyn Session,
    sql: &str,
    end: Instant,
) -> Option<Option<String>> {
    let time = end.checked_duration_since(Instant::now())?;
    let limits = Limits {
        rows: 1,
        cell: 30,
        time: Some(time),
        may_write: false,
    };
    let stop = CancellationToken::new();
    let mut collector = Collector::default();
    let ended = {
        let run = session::run(database, sql, limits, &stop, &mut collector);
        let mut run = std::pin::pin!(run);
        tokio::select! {
            ended = &mut run => ended,
            // The driver has its own limit. This is for a server that doesn't answer.
            () = tokio::time::sleep_until(end + PATIENCE) => {
                stop.cancel();
                run.await
            }
        }
    };
    match ended {
        session::Ended::Normally(Ok(_)) => {
            let row = collector.rows.first();
            Some(row.and_then(|row| row.first()?.as_str().map(ToOwned::to_owned)))
        }
        _ => None,
    }
}
