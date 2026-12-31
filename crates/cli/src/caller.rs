//! Whether this program works for an AI agent. The engine finds out by itself too, but some
//! commands never ask it.

use std::sync::OnceLock;

use querent_engine::caller::{self, Sign};
use querent_protocol::ClientKind;

use crate::Failure;

static SIGN: OnceLock<Option<Sign>> = OnceLock::new();

/// At the start of the program. `trust` is for tests.
pub fn look(trust: bool) {
    SIGN.get_or_init(|| if trust { None } else { caller::own_sign() });
}

/// Why it counts as an agent, if it does.
pub fn sign() -> Option<&'static Sign> {
    SIGN.get_or_init(caller::own_sign).as_ref()
}

/// What to tell the engine, for a program that is this if a person has started it.
pub fn kind(person: ClientKind) -> ClientKind {
    sign().map_or(person, |_| ClientKind::Agent)
}

/// For everything that only the user may do. Comes before anything else, so that the answer tells
/// nothing about the connections.
pub fn refuse_agents(command: &str) -> Result<(), Failure> {
    match sign() {
        None => Ok(()),
        Some(sign) => Err(format!(
            "only the user can use `querent {command}`, and Querent takes this program for an AI \
             agent: {sign}"
        )
        .into()),
    }
}
