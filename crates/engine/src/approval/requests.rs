//! The requests of agents, from the moment that the user can see them to their end, and what the
//! user has thought of the ones before.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, OnceLock},
    time::Duration,
};

use querent_protocol::methods::{
    ChangeOutcome, ChangeRequest, ChangeResult, ChangeState, RanBefore,
};
use querent_sql::Asked;
use tokio::{
    sync::{OwnedSemaphorePermit, oneshot},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

/// How long a request waits for the user.
pub const WAIT: Duration = Duration::from_secs(10 * 60);
/// How long the same text can't be asked for again after a refusal, and how long an agent has to
/// wait after `REFUSALS` in a row.
pub const REST: Duration = Duration::from_secs(10 * 60);
pub const REFUSALS: u32 = 3;
/// How long the user is told that the same has run before.
const REMEMBER: Duration = Duration::from_secs(60 * 60);
/// Of the texts that have run or were refused.
const TEXTS: usize = 50;

/// A request that waits for the user.
pub struct Entry {
    pub shown: ChangeRequest,
    /// What the words were made from.
    pub asked: Vec<Asked>,
    /// Which kind of agent it is from, see `Asker::kind`.
    pub kind: String,
    pub since: Instant,
    /// To the agent.
    pub answer: oneshot::Sender<ChangeResult>,
    pub stop: Arc<Stop>,
    /// The statements run now.
    pub begun: CancellationToken,
    pub place: OwnedSemaphorePermit,
}

/// Ends a request that somebody has decided about already.
#[derive(Default)]
pub struct Stop {
    /// A statement that is running gets cancelled.
    pub any: CancellationToken,
    /// Nobody wants to wait for a commit any more either.
    pub impatient: CancellationToken,
    /// Whose wish it was first.
    pub by: OnceLock<By>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Agent,
    User,
    Engine,
}

impl Stop {
    pub fn stop(&self, by: By) {
        // Only the first one counts.
        let _ = self.by.set(by);
        self.any.cancel();
        if by != By::Agent {
            self.impatient.cancel();
        }
    }
}

/// One that somebody has approved.
struct Underway {
    shown: ChangeRequest,
    since: Instant,
    state: ChangeState,
    state_since: Instant,
}

struct Text {
    connection: String,
    /// All statements without the differences that nobody sees.
    text: String,
    at: Instant,
    /// `None` when it was refused.
    outcome: Option<ChangeOutcome>,
}

#[derive(Default)]
struct Habit {
    asked: u32,
    refused: u32,
    /// Since the last change that the user has agreed to.
    refused_in_a_row: u32,
    rests_until: Option<Instant>,
}

#[derive(Default)]
pub struct Requests {
    /// A request is here or belongs to the one task that decides about it, never both. So it
    /// can't be decided twice.
    pub open: BTreeMap<u64, Entry>,
    underway: BTreeMap<u64, Underway>,
    texts: VecDeque<Text>,
    habits: HashMap<String, Habit>,
    pub silenced: bool,
}

/// Blanks and capital letters make no other request.
fn same(texts: impl Iterator<Item = impl AsRef<str>>) -> String {
    let words = texts.flat_map(|text| {
        let words = text.as_ref().split_whitespace().map(str::to_lowercase);
        words.chain([";".to_owned()]).collect::<Vec<_>>()
    });
    words.collect::<Vec<_>>().join(" ")
}

fn text_of(shown: &ChangeRequest) -> String {
    same(shown.statements.iter().map(|one| &one.text))
}

impl Requests {
    /// For how much longer an agent of this kind can't ask, because the user has refused so often.
    pub fn rest(&self, kind: &str) -> Option<Duration> {
        let until = self.habits.get(kind)?.rests_until?;
        let left = until.saturating_duration_since(Instant::now());
        (!left.is_zero()).then_some(left)
    }

    /// For how much longer these statements can't be asked for.
    pub fn refused_before(&self, connection: &str, statements: &[&str]) -> Option<Duration> {
        let text = same(statements.iter());
        let refused = self.texts.iter().rev().find(|one| {
            one.outcome.is_none() && one.connection == connection && one.text == text
        })?;
        let left = REST.saturating_sub(refused.at.elapsed());
        (!left.is_zero()).then_some(left)
    }

    /// Until everything that was refused can be asked for again.
    pub fn longest_rest(&self) -> Duration {
        let texts = self.texts.iter().filter(|one| one.outcome.is_none());
        let texts = texts.map(|one| REST.saturating_sub(one.at.elapsed()));
        let agents = self.habits.keys().filter_map(|kind| self.rest(kind));
        texts.chain(agents).max().unwrap_or_default()
    }

    /// The user takes back that something can't be asked for again.
    pub fn forgive(&mut self) {
        self.texts.retain(|one| one.outcome.is_some());
        for habit in self.habits.values_mut() {
            habit.refused_in_a_row = 0;
            habit.rests_until = None;
        }
    }

    pub fn add(&mut self, request: u64, entry: Entry) {
        self.habits.entry(entry.kind.clone()).or_default().asked += 1;
        self.open.insert(request, entry);
    }

    /// Takes the request out for the task that decides about it. It stays in the list for the user.
    pub fn claim(&mut self, request: u64) -> Option<Entry> {
        let entry = self.open.remove(&request)?;
        let underway = Underway {
            shown: entry.shown.clone(),
            since: entry.since,
            state: ChangeState::Connecting,
            state_since: Instant::now(),
        };
        self.underway.insert(request, underway);
        Some(entry)
    }

    /// Whether a change runs on this connection right now.
    pub fn is_busy(&self, connection: &str) -> bool {
        let mut underway = self.underway.values();
        underway.any(|one| one.shown.connection == connection)
    }

    pub fn set_state(&mut self, request: u64, state: ChangeState) {
        if let Some(one) = self.underway.get_mut(&request) {
            one.state = state;
            one.state_since = Instant::now();
        }
    }

    /// The end of a claimed request.
    pub fn finish(&mut self, request: u64) {
        self.underway.remove(&request);
    }

    /// `is_answer` says that the user has only corrected the agent, which then may ask again.
    pub fn remember_refusal(&mut self, shown: &ChangeRequest, kind: &str, is_answer: bool) {
        let habit = self.habits.entry(kind.to_owned()).or_default();
        habit.refused += 1;
        if !is_answer {
            habit.refused_in_a_row += 1;
            if habit.refused_in_a_row >= REFUSALS {
                habit.rests_until = Some(Instant::now() + REST);
            }
            self.remember(shown, None);
        }
    }

    pub fn remember_run(&mut self, shown: &ChangeRequest, kind: &str, outcome: ChangeOutcome) {
        let habit = self.habits.entry(kind.to_owned()).or_default();
        habit.refused_in_a_row = 0;
        habit.rests_until = None;
        if outcome.may_have_changed() {
            self.remember(shown, Some(outcome));
        }
    }

    fn remember(&mut self, shown: &ChangeRequest, outcome: Option<ChangeOutcome>) {
        self.texts.push_back(Text {
            connection: shown.connection.clone(),
            text: text_of(shown),
            at: Instant::now(),
            outcome,
        });
        while self.texts.len() > TEXTS {
            self.texts.pop_front();
        }
    }

    fn ran_before(&self, shown: &ChangeRequest) -> Option<RanBefore> {
        let text = text_of(shown);
        self.texts.iter().rev().find_map(|one| {
            let is_same = one.connection == shown.connection
                && one.text == text
                && one.at.elapsed() < REMEMBER;
            Some(RanBefore {
                seconds: one.at.elapsed().as_secs(),
                outcome: one.outcome.filter(|_| is_same)?,
            })
        })
    }

    /// The oldest first, whatever their state is.
    pub fn list(&self) -> Vec<ChangeRequest> {
        // The task of an agent can only be gone without a word after a crash.
        let waiting = self.open.values().filter(|one| !one.answer.is_closed());
        let waiting = waiting.map(|entry| {
            let habit = self.habits.get(&entry.kind);
            let waited = entry.since.elapsed();
            ChangeRequest {
                state_seconds: waited.as_secs(),
                waited_seconds: waited.as_secs(),
                left_seconds: WAIT.saturating_sub(waited).as_secs(),
                ran_before: self.ran_before(&entry.shown),
                asked: habit.map_or(1, |habit| habit.asked),
                refused: habit.map_or(0, |habit| habit.refused),
                ..entry.shown.clone()
            }
        });
        let underway = self.underway.values().map(|one| ChangeRequest {
            state: one.state,
            state_seconds: one.state_since.elapsed().as_secs(),
            waited_seconds: one.since.elapsed().as_secs(),
            left_seconds: 0,
            ..one.shown.clone()
        });
        let mut all: Vec<ChangeRequest> = underway.chain(waiting).collect();
        all.sort_by_key(|one| one.request);
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_that_leaves_hurries_no_commit() {
        let stop = Stop::default();
        stop.stop(By::Agent);
        assert!(stop.any.is_cancelled() && !stop.impatient.is_cancelled());
        for by in [By::User, By::Engine] {
            let stop = Stop::default();
            stop.stop(by);
            assert!(stop.any.is_cancelled() && stop.impatient.is_cancelled());
        }
    }
}
