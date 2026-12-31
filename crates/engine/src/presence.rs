//! The proof that a person is at this computer, for a change that an agent has asked for. The
//! system asks for Touch ID or the password, in a window that no other program can answer.
//!
//! An engine for tests never gets there. It uses a stand-in, and three things have to go wrong
//! together before a test shows the real window: `Options::trust_clients`, the folder of the
//! engine, which is a temporary one in every test, and the mark that a process has once an engine
//! for tests was in it.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::is_temporary;

/// How long the window waits for the person who has just pressed a key.
const PATIENCE: Duration = Duration::from_secs(2 * 60);

/// Set for good as soon as a stand-in is made. After that this process has no real window.
static HAS_STAND_IN: AtomicBool = AtomicBool::new(false);

/// Where this engine gets the proof from. It is decided once, when the engine starts, and nothing
/// that a client sends changes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence(Kind);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    /// Files in this folder, for tests: see `stand_in`.
    StandIn(PathBuf),
    System,
    /// An engine that takes nobody for a person because of its word, in a folder for tests.
    Nowhere,
}

/// How the question has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proof {
    Given,
    /// Somebody has closed the window.
    Cancelled,
    /// There is none, for this reason. A part of a sentence.
    Missing(String),
}

impl Presence {
    pub fn new(trust_clients: bool, state_dir: &Path) -> Self {
        Self(if trust_clients {
            HAS_STAND_IN.store(true, Ordering::SeqCst);
            Kind::StandIn(state_dir.to_owned())
        } else if is_temporary(state_dir) {
            Kind::Nowhere
        } else {
            Kind::System
        })
    }

    /// For an engine that hasn't decided yet.
    pub fn nowhere() -> Self {
        Self(Kind::Nowhere)
    }

    /// Why there can't be a proof on this computer at all, if that is known without asking.
    pub fn problem(&self) -> Option<String> {
        match &self.0 {
            Kind::StandIn(_) => None,
            Kind::Nowhere => Some(NOWHERE.to_owned()),
            Kind::System if HAS_STAND_IN.load(Ordering::SeqCst) => Some(NOWHERE.to_owned()),
            Kind::System => system::problem(),
        }
    }

    /// Asks once, and never takes an earlier answer for this one. `question` goes on from "querent
    /// is trying to". The window closes when `stop` fires.
    pub async fn ask(&self, question: &str, stop: &CancellationToken) -> Proof {
        if let Some(problem) = self.problem() {
            return Proof::Missing(problem);
        }
        let closed = stop.child_token();
        // Whatever ends this function closes the window.
        let _close = closed.clone().drop_guard();
        let answer = async {
            match &self.0 {
                Kind::StandIn(folder) => stand_in(folder, question, &closed).await,
                Kind::System => system::ask(question, &closed).await,
                Kind::Nowhere => Proof::Missing(NOWHERE.to_owned()),
            }
        };
        match timeout(PATIENCE, answer).await {
            Ok(_) if stop.is_cancelled() => Proof::Missing("the question was taken back".into()),
            Ok(proof) => proof,
            Err(_) => Proof::Missing("nobody has answered the window of the system".to_owned()),
        }
    }
}

const NOWHERE: &str = "an engine in a folder for temporary files doesn't ask the system";

/// The question, for the test that plays the person.
const QUESTION: &str = "presence.question";
/// `yes`, `cancel`, or a text for anything else that can go wrong.
const ANSWER: &str = "presence.answer";

/// Writes the question into a file and waits for another one with the answer.
async fn stand_in(folder: &Path, question: &str, closed: &CancellationToken) -> Proof {
    /// The question is gone when nobody waits for its answer any more, as the window would be.
    struct Shown(PathBuf);
    impl Drop for Shown {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let failed = |error: std::io::Error| Proof::Missing(format!("the stand-in failed: {error}"));
    let answer = folder.join(ANSWER);
    // One that was there before the question answers nothing.
    let _ = fs::remove_file(&answer);
    let shown = Shown(folder.join(QUESTION));
    let new = shown.0.with_extension("new");
    if let Err(error) = fs::write(&new, question).and_then(|()| fs::rename(&new, &shown.0)) {
        return failed(error);
    }
    loop {
        if closed.is_cancelled() {
            return Proof::Missing("it was closed".to_owned());
        }
        match fs::read_to_string(&answer) {
            // It is being written.
            Ok(text) if text.is_empty() => {}
            Ok(text) => {
                let _ = fs::remove_file(&answer);
                return match text.trim() {
                    "yes" => Proof::Given,
                    "cancel" => Proof::Cancelled,
                    other => Proof::Missing(other.to_owned()),
                };
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return failed(error),
        }
        sleep(Duration::from_millis(10)).await;
    }
}

// Not even compiled into the unit tests of this crate.
#[cfg(all(target_os = "macos", not(test)))]
mod system;

#[cfg(not(all(target_os = "macos", not(test))))]
mod system {
    use super::{CancellationToken, Proof};

    const MISSING: &str = "Querent can ask for Touch ID or a password only on macOS so far, and there is no weaker \
         way";

    pub fn problem() -> Option<String> {
        Some(MISSING.to_owned())
    }

    pub async fn ask(_: &str, _: &CancellationToken) -> Proof {
        Proof::Missing(MISSING.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_engine_that_believes_nobody_outside_of_temporary_folders_asks_the_system() {
        let temporary = Path::new("/tmp/q");
        let usual = Path::new("/usr/querent");
        assert_eq!(Presence::new(false, usual).0, Kind::System);
        assert_eq!(Presence::new(false, temporary).0, Kind::Nowhere);
        for folder in [temporary, usual] {
            let presence = Presence::new(true, folder);
            assert_eq!(presence.0, Kind::StandIn(folder.to_owned()));
        }
    }

    #[tokio::test]
    async fn a_process_with_a_stand_in_never_asks_the_system() {
        let folder = tempfile::tempdir().unwrap();
        let _stand_in = Presence::new(true, folder.path());
        // Also through an engine that would, in the same process.
        let real = Presence(Kind::System);
        let expected = Proof::Missing(NOWHERE.to_owned());
        assert_eq!(real.ask("x", &CancellationToken::new()).await, expected);
        assert_eq!(real.problem().unwrap(), NOWHERE);
    }

    #[tokio::test]
    async fn an_answer_from_before_the_question_counts_for_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str| folder.path().join(name);
        fs::write(file(ANSWER), "yes").unwrap();
        let presence = Presence::new(true, folder.path());
        let stop = CancellationToken::new();
        let person = async {
            while !file(QUESTION).exists() {
                sleep(Duration::from_millis(1)).await;
            }
            assert_eq!(fs::read_to_string(file(QUESTION)).unwrap(), "delete it");
            assert!(!file(ANSWER).exists());
            fs::write(file(ANSWER), "cancel").unwrap();
        };
        let (proof, ()) = tokio::join!(presence.ask("delete it", &stop), person);
        assert_eq!(proof, Proof::Cancelled);
        assert!(!file(QUESTION).exists());
    }

    #[tokio::test(start_paused = true)]
    async fn a_window_that_nobody_answers_closes() {
        let folder = tempfile::tempdir().unwrap();
        let presence = Presence::new(true, folder.path());
        let proof = presence.ask("x", &CancellationToken::new()).await;
        assert!(matches!(proof, Proof::Missing(_)), "{proof:?}");
        assert!(!folder.path().join(QUESTION).exists());
        let stop = CancellationToken::new();
        stop.cancel();
        let proof = presence.ask("x", &stop).await;
        assert!(matches!(proof, Proof::Missing(_)), "{proof:?}");
    }
}
