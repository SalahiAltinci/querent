//! Finds the words for a request: asks the database what the names in it stand for, and counts the
//! rows that an `update` or `delete` means. Nothing here runs anything that the agent has written,
//! apart from conditions of which every part is known to compute only.

use std::{sync::Arc, time::Duration};

use querent_core::{
    Access, DatabaseKind, Effect, Error, Limits, Profile, Purpose, Session, TransactionState,
    facts::ObjectName,
};
use querent_protocol::{RpcError, methods::RequestedStatement};
use querent_sql::{Asked, Dialect, Lookup, World, explain};
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::{Engine, internal, results::Collector, session};

/// To sign in and ask. An agent waits for it, and after the proof the user does.
const ANSWER_IN: Duration = Duration::from_secs(30);
/// For each `update` or `delete`.
const COUNT_IN: Duration = Duration::from_secs(3);
/// For all of a request.
const COUNT_ALL_IN: Duration = Duration::from_secs(10);
/// How long a session may take to react.
const PATIENCE: Duration = Duration::from_secs(1);

const NO_ANSWER: &str = "The database gave no answer to what the names in the statements stand \
                         for, so nobody knows whether the words still say what would happen. \
                         Nothing was run. It can be asked for again.";
const CHANGED: &str = "The database has changed since the request was made, so its words don't say \
                       any more what would happen. Nothing was run. It can be asked for again, and \
                       then the words are new.";

/// Makes sure that the words of a request are still true.
pub struct Words {
    asked: Vec<Asked>,
    kind: DatabaseKind,
    follows_keys: bool,
    /// Those that the statements are about, as the database has said before the window opened.
    tables: Vec<ObjectName>,
}

impl Words {
    /// `None` for Redis, whose commands have no names to look up.
    pub fn new(asked: Vec<Asked>, profile: &Profile) -> Option<Self> {
        Dialect::of(profile.kind)?;
        Some(Self {
            asked,
            kind: profile.kind,
            follows_keys: follows_keys(profile),
            tables: Vec::new(),
        })
    }

    /// Before the window opens. Also finds the tables to hold.
    pub async fn look(
        &mut self,
        database: &mut dyn Session,
        shown: &[RequestedStatement],
    ) -> Result<(), &'static str> {
        let lookup = self.compare(database, shown).await?;
        self.tables = lookup.map_or(Vec::new(), |lookup| lookup.tables());
        Ok(())
    }

    /// After the proof, right before the first statement. In a transaction, nobody can give the
    /// tables a trigger any more, if the database has a lock for that.
    pub async fn check(
        &self,
        database: &mut dyn Session,
        shown: &[RequestedStatement],
    ) -> Result<(), &'static str> {
        if database.transaction() != TransactionState::Idle {
            // Waits for others as long as the statements would.
            let held = database.hold(&self.tables).await;
            held.map_err(|_| NO_ANSWER)?;
        }
        self.compare(database, shown).await.map(|_| ())
    }

    /// Only the numbers of rows may differ, which is looked at when the statements run.
    async fn compare(
        &self,
        database: &mut dyn Session,
        shown: &[RequestedStatement],
    ) -> Result<Option<Lookup>, &'static str> {
        let asking = look_up(database, &self.asked, self.kind);
        let Ok(Ok(lookup)) = timeout(ANSWER_IN, asking).await else {
            return Err(NO_ANSWER);
        };
        let explained = explained(self.asked.clone(), self.kind, lookup, self.follows_keys);
        let Ok(Ok((now, lookup))) = explained.await else {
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
        if are_same { Ok(lookup) } else { Err(CHANGED) }
    }
}

fn is_same(one: &Effect, other: &Effect) -> bool {
    (&one.what, &one.of, one.maybe_more, &one.why)
        == (&other.what, &other.of, other.maybe_more, &other.why)
}

/// SQLite knows of keys, and follows them only when it is told to.
fn follows_keys(profile: &Profile) -> bool {
    profile.kind != DatabaseKind::Sqlite
        || profile.options.get("foreign-keys").map(String::as_str) == Some("true")
}

/// Asks the database until every name is known. `None` for Redis, which has no names that could
/// mean something else.
async fn look_up(
    database: &mut dyn Session,
    asked: &[Asked],
    kind: DatabaseKind,
) -> Result<Option<Lookup>, Error> {
    let Some(mut lookup) = Lookup::new(asked, kind) else {
        return Ok(None);
    };
    while let Some(question) = lookup.question() {
        lookup.answer(database.facts(&question).await?);
    }
    Ok(Some(lookup))
}

/// Comparing takes a moment, and others wait meanwhile.
async fn explained(
    mut asked: Vec<Asked>,
    kind: DatabaseKind,
    lookup: Option<Lookup>,
    follows_keys: bool,
) -> Result<Result<(Vec<Asked>, Option<Lookup>), String>, RpcError> {
    let work = tokio::task::spawn_blocking(move || {
        let dialect = Dialect::of(kind).unwrap_or(Dialect::Postgres);
        let world = World::new(dialect, lookup.as_ref(), follows_keys);
        explain(&mut asked, kind, world)?;
        Ok((asked, lookup))
    });
    work.await
        .map_err(|_| internal("reading the statements failed"))
}

impl Engine {
    /// What the statements do, or why the user can't be asked for them.
    pub async fn find_words(
        self: &Arc<Self>,
        connection: &str,
        profile: &Profile,
        asked: Vec<Asked>,
    ) -> Result<Result<Vec<Asked>, String>, RpcError> {
        let (kind, follows_keys) = (profile.kind, follows_keys(profile));
        if Dialect::of(kind).is_none() {
            let found = explained(asked, kind, None, follows_keys).await?;
            return Ok(found.map(|(asked, _)| asked));
        }
        // The user's login runs the statements, so what it can see is what counts.
        let profile = Profile {
            access: Access::ReadOnly,
            ..profile.clone()
        };
        let asking = async {
            let mut database = self.sign_in(connection, &profile, Purpose::User).await?;
            let lookup = look_up(&mut *database, &asked, kind).await?;
            Ok::<_, Error>((database, lookup))
        };
        let (mut database, lookup) = match timeout(ANSWER_IN, asking).await {
            Ok(Ok(found)) => found,
            failed => {
                let why = match failed {
                    Ok(Err(error)) => format!("{:?}", error.kind),
                    _ => "no answer in time".to_owned(),
                };
                info!(connection, why, "names of a request could not be looked up");
                // Not why: that can hold the names of hosts and users.
                return Ok(Err(
                    "the database couldn't be asked with the user's login what the names in the \
                     statements stand for, so the user wasn't asked. Tell them that, and try again \
                     when they can reach the database themselves"
                        .to_owned(),
                ));
            }
        };
        let mut asked = match explained(asked, kind, lookup, follows_keys).await? {
            Ok((asked, _)) => asked,
            Err(why) => return Ok(Err(why)),
        };
        // From here on nothing may refuse the request: the agent could learn from that how many
        // rows its condition means. And a condition runs only where it certainly can't write.
        if database.refuses_writes() {
            count(&mut *database, &mut asked).await;
        }
        if !database.is_lost() && timeout(PATIENCE, database.close()).await.is_err() {
            info!(connection, "session for the words did not close in time");
        }
        Ok(Ok(asked))
    }
}

async fn count(database: &mut dyn Session, asked: &mut [Asked]) {
    let until = Instant::now() + COUNT_ALL_IN;
    for one in asked {
        let Some(count) = one.count.clone() else {
            continue;
        };
        let end = until.min(Instant::now() + COUNT_IN);
        let rows = first_value(database, &count.rows, end).await;
        let rows = rows.flatten().and_then(|text| text.parse().ok());
        // When nothing is left of the time, nobody has seen whether there are others.
        let others = match rows {
            Some(_) => first_value(database, &count.others, end).await,
            None => None,
        };
        one.counted(rows, others.map(|value| value.is_some()));
        if database.is_lost() {
            return;
        }
    }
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
