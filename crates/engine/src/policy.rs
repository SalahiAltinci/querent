//! The rules for agents and for production databases. Every request passes through here. How an
//! agent is recognized is in `caller.rs`.

use std::time::Duration;

use querent_core::{Access, AgentAccess, Error, ErrorKind, Profile, Purpose};
use querent_protocol::{
    ClientKind, Method, RpcError, code,
    methods::{
        Close, ConnectionRules, Connections, Definition, GetCatalog, Open, Release, RequestChange,
        Rows, Run, Status,
    },
};

use querent_sql::StatementClass;
use serde_json::Value;
use tokio::time::{Instant, sleep_until};

use crate::{caller::Sign, signins::MAX_SESSIONS};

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
pub fn role(claimed: Option<ClientKind>, sign: Option<&Sign>) -> Role {
    match claimed {
        _ if sign.is_some() => Role::Agent,
        Some(ClientKind::Agent) => Role::Agent,
        Some(ClientKind::Editor | ClientKind::Cli) | None => Role::User,
    }
}

/// Whether the client may send this request at all.
pub fn check_method(role: Role, method: &str) -> Result<(), RpcError> {
    const FOR_AGENTS: [&str; 10] = [
        Status::NAME,
        Connections::NAME,
        Open::NAME,
        Close::NAME,
        Run::NAME,
        Rows::NAME,
        Release::NAME,
        GetCatalog::NAME,
        Definition::NAME,
        RequestChange::NAME,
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

/// Whether agents may ask the user for a change. Only for a connection that they may see.
pub fn check_request(name: &str, profile: &Profile) -> Result<(), RpcError> {
    if profile.takes_requests() {
        return Ok(());
    }
    let why = if profile.access == Access::ReadOnly {
        format!("nobody may change anything through `{name}`, which is a read-only connection")
    } else {
        format!(
            "the user doesn't let agents ask for changes of `{name}`. They can allow it with \
             `querent connection edit {name}`"
        )
    };
    Err(RpcError::new(code::REFUSED, why))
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

/// Files take time to decrypt, which would tell a hidden connection from a missing one. So the
/// answer comes after a multiple of this time.
const STEP: Duration = Duration::from_millis(100);

pub async fn hide_time(role: Role, started: Instant) {
    if role == Role::Agent {
        let steps = started.elapsed().as_nanos() / STEP.as_nanos() + 1;
        sleep_until(started + STEP * u32::try_from(steps).unwrap_or(1)).await;
    }
}

pub fn too_many() -> RpcError {
    RpcError::new(
        code::REFUSED,
        format!(
            "agents have {MAX_SESSIONS} sessions already, which is the limit for all of them \
             together. Try again when one has ended"
        ),
    )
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
    if !rules.production {
        return Ok(());
    }
    // The usual reason in Oracle, and easy to change.
    let doubt = || {
        let name = querent_sql::possible_call(sql, rules.kind)?;
        Some(format!(
            "`{name}` could be a function, which Oracle also calls without parentheses. If it is \
             a column, put its table in front of it, such as `t.{name}`"
        ))
    };
    if role == Role::Agent {
        // Their sessions can't write, but a rollback doesn't undo everything.
        return if querent_sql::classify(sql, rules.kind) == StatementClass::Read {
            Ok(())
        } else {
            let advice = doubt().unwrap_or_else(|| {
                "If it refuses even a plain `select` without functions, no other way to write it \
                 helps"
                    .to_owned()
            });
            Err(RpcError::new(
                code::REFUSED,
                format!(
                    "`{connection}` is a production database, where agents may only run \
                     statements that certainly change nothing, and Querent isn't certain about \
                     this one. {advice}. If the user lets agents ask for changes here, the tool \
                     `request_change` or `querent request` asks them for this one"
                ),
            ))
        };
    }
    if confirmed {
        return Ok(());
    }
    if querent_sql::classify(sql, rules.kind).may_write() {
        let doubt = doubt().map_or(String::new(), |doubt| format!(". {doubt}"));
        return Err(RpcError::new(
            code::NEEDS_CONFIRMATION,
            format!(
                "`{connection}` is a production database and this statement may change it{doubt}"
            ),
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

/// What an agent learns when there is no connection to the database. The drivers name hosts,
/// users and files in these errors, which are not for agents.
pub fn connecting_failed(connection: &str, profile: &Profile, error: &Error) -> Error {
    let message = match error.kind {
        ErrorKind::Unreachable => "the database server can't be reached",
        ErrorKind::Tunnel => "the SSH server on the way to the database can't be used",
        ErrorKind::Authentication if profile.agent_login.is_some() => {
            "the database refused the user or password that the connection has for agents"
        }
        ErrorKind::Authentication => "the database refused the user or password",
        ErrorKind::Tls => "there is no safe connection to the database server (TLS)",
        ErrorKind::NoDatabase => "the server doesn't have the database of this connection",
        ErrorKind::Timeout => "the database server took too long to answer",
        ErrorKind::Unsupported => "this version of Querent can't use this connection",
        ErrorKind::Profile
            if profile
                .agent_login
                .as_ref()
                .is_some_and(|login| login.password.is_none()) =>
        {
            "the login for agents of this connection has no password"
        }
        ErrorKind::Profile => "something in the settings of this connection is wrong",
        _ => "connecting to the database failed",
    };
    Error {
        code: error.code.clone(),
        ..Error::new(error.kind, message)
    }
    .hint(match error.kind {
        ErrorKind::Authentication => format!(
            "For ten minutes Querent doesn't try this login again for agents, so that the server \
             doesn't lock it. The user can see more with `querent connection test {connection}`, \
             which also ends the wait when it works, and correct the connection with `querent \
             connection edit {connection}`."
        ),
        _ => format!(
            "Trying again at once won't help. The user can see more with `querent connection test \
             {connection}` and correct the connection with `querent connection edit {connection}`."
        ),
    })
}

/// Tells somebody who may be a person why they get less than they expect.
pub fn explain(mut error: RpcError, sign: &Sign) -> RpcError {
    let database = error.database_error();
    let is_about_agents = match (error.code, &database) {
        (code::REFUSED | code::NOT_FOUND, _) => true,
        (code::DATABASE, Some(error)) => {
            // The second is what PostgreSQL says about a write.
            matches!(error.kind, ErrorKind::Profile | ErrorKind::ReadOnly)
                || error.code.as_deref() == Some("25006")
        }
        _ => false,
    };
    if is_about_agents {
        let reason = format!(" (Querent takes this program for an AI agent: {sign})");
        error.message += &reason;
        if let Some(Value::String(message)) =
            error.data.as_mut().and_then(|data| data.get_mut("message"))
        {
            *message += &reason;
        }
    }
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
    use querent_core::DatabaseKind;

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
        for method in [
            "querent/unlock",
            "querent/shutdown",
            "querent/attach",
            "querent/testAgentLogin",
            "querent/sshLogin",
            "querent/sshLoginDone",
            "querent/changeRequests",
            "querent/approveChange",
            "querent/refuseChange",
            "querent/tryApproval",
            "querent/silenceChanges",
            // Each of these belongs to changing rows in Neovim, without the window of the system.
            "querent/origin",
            "querent/exact",
            "querent/changes",
            "querent/save",
            "querent/fill",
            "querent/tableAt",
            "textDocument/didOpen",
            "x",
        ] {
            assert!(check_method(Role::Agent, method).is_err(), "{method}");
            assert!(check_method(Role::User, method).is_ok(), "{method}");
        }
    }

    #[test]
    fn whoever_shows_the_sign_of_an_agent_is_one_whatever_they_say() {
        let kinds = [ClientKind::Editor, ClientKind::Cli, ClientKind::Agent];
        for claimed in kinds.map(Some).into_iter().chain([None]) {
            assert_eq!(role(claimed, Some(&Sign::Orphan)), Role::Agent);
        }
        assert_eq!(role(Some(ClientKind::Agent), None), Role::Agent);
        assert_eq!(role(Some(ClientKind::Editor), None), Role::User);
    }

    #[test]
    fn a_person_who_is_taken_for_an_agent_learns_why() {
        let explained = |error| explain(error, &Sign::Orphan).message;
        let ending = "open a new terminal and try it there.)";
        assert!(explained(no_such_connection("x")).ends_with(ending));
        let write = Error::new(ErrorKind::Statement, "cannot execute DELETE").code("25006");
        let write = explain(write.into(), &Sign::Orphan);
        assert!(write.message.ends_with(ending));
        assert!(write.database_error().unwrap().message.ends_with(ending));
        let typo = Error::new(ErrorKind::Statement, "no such table").code("42P01");
        assert_eq!(explained(typo.into()), "no such table");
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

    #[test]
    fn a_column_that_looks_like_a_function_is_named() {
        let rules = ConnectionRules {
            kind: DatabaseKind::Oracle,
            access: Access::ReadWrite,
            agents: AgentAccess::Rows,
            production: true,
        };
        let check = |role, sql: &str| check_run(role, "x", &rules, sql, false);
        let sql = "select * from orders o, json_table(doc, '$' columns (a number path '$'))";
        for role in [Role::User, Role::Agent] {
            let error = check(role, sql).unwrap_err();
            assert!(
                error.message.contains("such as `t.doc`"),
                "{}",
                error.message
            );
            check(role, &sql.replace("(doc", "(o.doc")).unwrap();
            let error = check(role, "delete from orders").unwrap_err();
            assert!(!error.message.contains("function,"), "{}", error.message);
        }
    }
}
