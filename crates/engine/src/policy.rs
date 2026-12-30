//! The rules for agents and for production databases. Every request passes through here. Task
//! 5 completes this module: it recognizes agents by their process and tests the rules.

use std::time::Duration;

use querent_core::{AgentAccess, Profile, Purpose};
use querent_protocol::{
    ClientKind, Method, RpcError, code,
    methods::{
        Close, ConnectionRules, Connections, Definition, GetCatalog, Open, Release, Rows, Run,
        Status,
    },
};

/// What a client counts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Agent,
}

/// What a request wants from a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// To know that it exists.
    Name,
    Schema,
    Rows,
}

impl Role {
    pub fn purpose(self) -> Purpose {
        match self {
            Self::User => Purpose::User,
            Self::Agent => Purpose::Agent,
        }
    }
}

/// Decides once, when the client introduces itself. `claimed` is `None` for a client that asks
/// for something without introducing itself.
pub fn role(claimed: Option<ClientKind>, _process: Option<i32>) -> Role {
    match claimed {
        Some(ClientKind::Agent) => Role::Agent,
        Some(ClientKind::Editor | ClientKind::Cli) | None => Role::User,
    }
}

/// Whether the client may send this request at all.
pub fn check_method(role: Role, method: &str) -> Result<(), RpcError> {
    const FOR_AGENTS: [&str; 9] = [
        Status::NAME,
        Connections::NAME,
        Open::NAME,
        Close::NAME,
        Run::NAME,
        Rows::NAME,
        Release::NAME,
        GetCatalog::NAME,
        Definition::NAME,
    ];
    if role == Role::User || FOR_AGENTS.contains(&method) {
        Ok(())
    } else {
        Err(RpcError::new(
            code::REFUSED,
            format!("agents may not use `{method}`, only the user can"),
        ))
    }
}

pub fn check_connection(
    role: Role,
    name: &str,
    profile: &Profile,
    need: Need,
) -> Result<(), RpcError> {
    let allowed = match role {
        Role::User => return Ok(()),
        Role::Agent => profile.agents,
    };
    match (allowed, need) {
        (AgentAccess::None, _) => Err(no_such_connection(name)),
        (AgentAccess::Schema, Need::Rows) => Err(RpcError::new(
            code::REFUSED,
            format!(
                "agents may see the schema of `{name}` but not its rows. The user can allow \
                 it with `agents = \"rows\"`, using `querent connection edit {name}`"
            ),
        )),
        (AgentAccess::Schema | AgentAccess::Rows, _) => Ok(()),
    }
}

/// The last look at an error about a connection that a client has named. An agent could learn
/// from the kind of the error that a connection exists that it may not know about.
pub fn hide_name(role: Role, name: &str, locked: bool, error: RpcError) -> RpcError {
    match (role, error.code) {
        (Role::User, _) => error,
        // The profile was read, and the agent may know the name.
        (Role::Agent, code::REFUSED) => error,
        // Nobody can tell now what the agent may know, so every name gets the same answer.
        (Role::Agent, _) if locked || error.code == code::LOCKED => self::locked(),
        (Role::Agent, _) => no_such_connection(name),
    }
}

pub fn locked() -> RpcError {
    RpcError::new(
        code::LOCKED,
        "the SSH key is locked. Run `querent unlock` in a terminal",
    )
}

/// Whether a statement may run without asking the user first.
pub fn check_run(
    role: Role,
    connection: &str,
    rules: &ConnectionRules,
    sql: &str,
    confirmed: bool,
) -> Result<(), RpcError> {
    // The sessions of agents can't write, so there is nothing to confirm.
    if role == Role::Agent || !rules.production || confirmed {
        return Ok(());
    }
    if querent_sql::classify(sql, rules.kind).may_write() {
        return Err(RpcError::new(
            code::NEEDS_CONFIRMATION,
            format!("`{connection}` is a production database and this statement may change it"),
        ));
    }
    Ok(())
}

/// How long one statement may take.
pub fn time_limit(role: Role) -> Option<Duration> {
    match role {
        Role::User => None,
        Role::Agent => Some(Duration::from_secs(30)),
    }
}

/// The last look at an error before it goes to a client. Errors from connecting can contain
/// hosts and users, which are not for agents. Task 5 decides what to keep.
pub fn censor(_role: Role, error: RpcError) -> RpcError {
    error
}

/// Also for connections that an agent may not know about.
pub fn no_such_connection(name: &str) -> RpcError {
    RpcError::new(
        code::NOT_FOUND,
        format!("there is no connection named `{name}`"),
    )
}

#[cfg(test)]
mod tests {
    use querent_core::{Access, DatabaseKind};

    use super::*;

    fn profile(agents: AgentAccess) -> Profile {
        Profile {
            agents,
            ..Profile::new(DatabaseKind::Demo)
        }
    }

    #[test]
    fn agents_see_only_what_the_profile_allows() {
        let code = |agents, need| {
            check_connection(Role::Agent, "x", &profile(agents), need)
                .err()
                .map(|error| error.code)
        };
        for need in [Need::Name, Need::Schema, Need::Rows] {
            assert_eq!(code(AgentAccess::None, need), Some(code::NOT_FOUND));
            assert_eq!(code(AgentAccess::Rows, need), None);
            let user = check_connection(Role::User, "x", &profile(AgentAccess::None), need);
            assert!(user.is_ok());
        }
        assert_eq!(code(AgentAccess::Schema, Need::Schema), None);
        assert_eq!(code(AgentAccess::Schema, Need::Rows), Some(code::REFUSED));
    }

    #[test]
    fn agents_cannot_unlock_stop_or_send_something_unknown() {
        for method in ["querent/unlock", "querent/shutdown", "querent/attach", "x"] {
            assert!(check_method(Role::Agent, method).is_err(), "{method}");
            assert!(check_method(Role::User, method).is_ok(), "{method}");
        }
    }

    #[test]
    fn a_write_on_production_needs_a_confirmation() {
        let rules = |production| ConnectionRules {
            kind: DatabaseKind::Demo,
            access: Access::ReadWrite,
            agents: AgentAccess::Rows,
            production,
        };
        let check = |production, confirmed| {
            check_run(
                Role::User,
                "x",
                &rules(production),
                "delete from orders",
                confirmed,
            )
        };
        assert_eq!(
            check(true, false).unwrap_err().code,
            code::NEEDS_CONFIRMATION
        );
        check(true, true).unwrap();
        check(false, false).unwrap();
    }
}
