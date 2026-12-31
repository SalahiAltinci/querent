//! Whether the engine can do its work where it has been started. It keeps the sandbox of whoever
//! started it, and an agent often has one, but everybody uses the same engine later.

use querent_core::{Error, ErrorKind};

use crate::caller::{self, Sign};

const WAY_OUT: &str =
    "`querent stop` ends it, and the next command in your terminal starts a new one";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Fine,
    /// It can't look at the processes above itself, so it won't see those above its clients.
    Blind(Sign),
    /// It may not reach every server.
    Agent(Sign),
}

impl Origin {
    /// Looks at this process, before the program that has started it is gone.
    pub fn find() -> Self {
        match caller::own_sign() {
            Some(sign @ (Sign::Unreadable(_) | Sign::Unknown)) => Self::Blind(sign),
            Some(sign @ (Sign::Program { .. } | Sign::Variable { .. })) => Self::Agent(sign),
            // Nothing that would limit the engine.
            Some(Sign::Relay { .. } | Sign::Orphan) | None => Self::Fine,
        }
    }

    /// For the user, who wonders why something doesn't work.
    pub fn note(&self) -> Option<String> {
        match self {
            Self::Fine => None,
            Self::Blind(_) => Some(format!(
                "this engine may not look at other processes, probably because it was started in \
                 a sandbox. So it takes everybody for an AI agent. {WAY_OUT}"
            )),
            Self::Agent(Sign::Program { agent, .. } | Sign::Variable { agent, .. }) => {
                Some(format!(
                    "this engine was started by {agent}, and lives in its sandbox if it has one. \
                     If a server can't be reached because of that, {WAY_OUT}"
                ))
            }
            Self::Agent(_) => None,
        }
    }

    /// Adds the way out to an error that a sandbox without network can cause.
    pub fn explain(&self, error: Error) -> Error {
        match self.note() {
            Some(note)
                if matches!(error.kind, ErrorKind::Unreachable | ErrorKind::Tunnel)
                    && error.hint.is_none() =>
            {
                error.hint(note)
            }
            _ => error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreachable_server_can_be_the_fault_of_the_one_who_started_the_engine() {
        let sign = Sign::Program {
            agent: "claude",
            name: "claude".to_owned(),
            process: 5,
        };
        let unreachable = || Error::new(ErrorKind::Unreachable, "no answer");
        let hint = Origin::Agent(sign).explain(unreachable()).hint.unwrap();
        assert!(hint.contains("started by claude") && hint.contains("`querent stop`"));
        assert_eq!(Origin::Fine.explain(unreachable()).hint, None);
        let blind = Origin::Blind(Sign::Unknown);
        let typo = Error::new(ErrorKind::Statement, "no such table");
        assert_eq!(blind.explain(typo).hint, None);
    }
}
