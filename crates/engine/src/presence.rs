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

use tokio::time::sleep;

use crate::is_temporary;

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
    /// is trying to".
    ///
    /// Nothing but the person ends this: no time limit, no agent, no other program. Whoever closed
    /// the window while they type would get the rest of their password, because the next keys go to
    /// whatever is behind it, and every program of the user can read a terminal. So the caller
    /// waits, and then decides whether the answer still counts.
    pub async fn ask(&self, question: &str) -> Proof {
        if let Some(problem) = self.problem() {
            return Proof::Missing(problem);
        }
        match &self.0 {
            Kind::StandIn(folder) => stand_in(folder, question).await,
            Kind::System => system::ask(question).await,
            Kind::Nowhere => Proof::Missing(NOWHERE.to_owned()),
        }
    }
}

/// What the system answers. Only a success without any error is one.
#[cfg_attr(
    not(all(target_os = "macos", not(test))),
    allow(
        dead_code,
        reason = "only macOS answers, but the tests of this run everywhere"
    )
)]
fn proof(success: bool, code: Option<isize>) -> Proof {
    let code = match (success, code) {
        (true, None) => return Proof::Given,
        (_, code) => code.unwrap_or(0),
    };
    // The numbers of `LAError`. `presence/system.rs` compares them with those of the system.
    Proof::Missing(match code {
        USER_CANCEL => return Proof::Cancelled,
        AUTHENTICATION_FAILED => "the password or the finger was wrong".to_owned(),
        PASSCODE_NOT_SET => "this user of the Mac has no password".to_owned(),
        NOT_INTERACTIVE => NO_SCREEN.to_owned(),
        SYSTEM_CANCEL => {
            "the system has closed the window, for example because the screen was locked".to_owned()
        }
        code => format!("the system answers with the error {code}"),
    })
}

const AUTHENTICATION_FAILED: isize = -1;
const USER_CANCEL: isize = -2;
const SYSTEM_CANCEL: isize = -4;
const PASSCODE_NOT_SET: isize = -5;
const NOT_INTERACTIVE: isize = -1004;

const NO_SCREEN: &str = "this engine has no screen, for example because it was started over SSH. \
     `querent stop` ends it, and the next command in a terminal of the Mac itself starts a new one";

const NOWHERE: &str = "an engine in a folder for temporary files doesn't ask the system";

/// The question, for the test that plays the person.
const QUESTION: &str = "presence.question";
/// `yes`, `cancel`, or a text for anything else that can go wrong.
const ANSWER: &str = "presence.answer";
/// So that a test that fails leaves no engine behind that waits forever.
const LONGEST_TEST: Duration = Duration::from_secs(10 * 60);

/// Writes the question into a file and waits for another one with the answer.
async fn stand_in(folder: &Path, question: &str) -> Proof {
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
    let started = tokio::time::Instant::now();
    loop {
        if started.elapsed() > LONGEST_TEST {
            return Proof::Missing("the test has forgotten to answer".to_owned());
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
    use super::Proof;

    const MISSING: &str = "Querent can ask for Touch ID or a password only on macOS so far, and there is no weaker \
         way";

    pub fn problem() -> Option<String> {
        Some(MISSING.to_owned())
    }

    pub async fn ask(_: &str) -> Proof {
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
        assert_eq!(real.ask("x").await, expected);
        assert_eq!(real.problem().unwrap(), NOWHERE);
    }

    #[tokio::test]
    async fn an_answer_from_before_the_question_counts_for_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str| folder.path().join(name);
        fs::write(file(ANSWER), "yes").unwrap();
        let presence = Presence::new(true, folder.path());
        let person = async {
            while !file(QUESTION).exists() {
                sleep(Duration::from_millis(1)).await;
            }
            assert_eq!(fs::read_to_string(file(QUESTION)).unwrap(), "delete it");
            assert!(!file(ANSWER).exists());
            fs::write(file(ANSWER), "cancel").unwrap();
        };
        let (proof, ()) = tokio::join!(presence.ask("delete it"), person);
        assert_eq!(proof, Proof::Cancelled);
        assert!(!file(QUESTION).exists());
    }

    #[test]
    fn only_a_success_without_an_error_is_a_yes() {
        assert_eq!(proof(true, None), Proof::Given);
        assert_eq!(proof(false, Some(USER_CANCEL)), Proof::Cancelled);
        for (success, code) in [
            (false, None),
            (true, Some(0)),
            (true, Some(USER_CANCEL + 1)),
            (false, Some(AUTHENTICATION_FAILED)),
            (false, Some(SYSTEM_CANCEL)),
            (false, Some(PASSCODE_NOT_SET)),
            (false, Some(NOT_INTERACTIVE)),
            (false, Some(-9)),
            (false, Some(1)),
        ] {
            let found = proof(success, code);
            assert!(
                matches!(found, Proof::Missing(_)),
                "{success} {code:?}: {found:?}"
            );
        }
    }
}
