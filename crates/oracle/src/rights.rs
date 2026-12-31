//! What keeps an agent from writing, and which logins it can't be kept from it with.
//!
//! A read-only transaction of Oracle stops less than its name says. `create table` commits it
//! and runs, and PL/SQL can open another transaction next to it. Since 23ai a session can be
//! read-only, which stops both, but PL/SQL can switch that off. Neither stops jobs, files and
//! the network. So for agents,
//!
//! - only queries run, without PL/SQL in them and without links to other databases,
//! - the login must not have any right to change something. A user that was created as read-only
//!   (`create user ... read only`, since 23ai) may have those that this stops for sure.

use std::collections::BTreeSet;

use querent_core::{Error, ErrorKind};

use crate::{
    call::Bind,
    capabilities,
    server::Server,
    words::{Kind, Statement},
};

/// System privileges that only let somebody read.
const READS: &str = "'CREATE SESSION', 'SELECT ANY TABLE', 'READ ANY TABLE', \
    'SELECT ANY DICTIONARY', 'FLASHBACK ANY TABLE', 'SELECT ANY TRANSACTION', \
    'EXEMPT ACCESS POLICY', 'EXEMPT REDACTION POLICY', 'INHERIT ANY PRIVILEGES', \
    'SELECT ANY CUBE', 'SELECT ANY CUBE DIMENSION', 'SELECT ANY MEASURE FOLDER', \
    'SELECT ANY CUBE BUILD PROCESS', 'SELECT ANY MINING MODEL', 'RESTRICTED SESSION'";

/// And those that are of no use to a read-only user. Jobs run in sessions of their own, which
/// aren't read-only, and links lead to other databases.
const STOPPED: &str = "(privilege like 'CREATE %' and privilege not like '% ANY %' \
    and privilege not like '%JOB%' and privilege not like '%LINK%' \
    and privilege not like '%PLUGGABLE%' and privilege not like '%CREDENTIAL%') \
    or privilege in ('UNLIMITED TABLESPACE', 'DEBUG CONNECT SESSION', 'ON COMMIT REFRESH', \
    'QUERY REWRITE', 'GLOBAL QUERY REWRITE', 'FORCE TRANSACTION', 'EXECUTE DYNAMIC MLE', \
    'INSERT ANY TABLE', 'UPDATE ANY TABLE', 'DELETE ANY TABLE')";

/// Refuses everything but queries for sessions that must not write.
pub fn only_reads(statement: &Statement<'_>, who: &str) -> Result<(), Error> {
    let refuse = |reason: &str| Err(Error::new(ErrorKind::ReadOnly, reason));
    if let Some(unknown) = statement.unknown_character() {
        return refuse(&format!(
            "the statement has the character U+{:04X} outside of quotes. {who} can't use it, \
             because it could hide what the statement does",
            u32::from(unknown)
        ));
    }
    if statement.has_plsql() {
        return refuse(&format!(
            "{who} can't use PL/SQL, not even inside of a query, because it can write even in a \
             read-only transaction"
        ));
    }
    match statement.kind {
        Kind::Query => {}
        Kind::Other if statement.words(1) == ["explain"] => {
            if statement.explains_into() {
                return refuse("`explain plan into` writes to a table. Leave out `into`");
            }
        }
        Kind::Begin | Kind::End => {
            return refuse(&format!(
                "{who} have no transactions of their own: every query runs in a read-only \
                 transaction that is rolled back"
            ));
        }
        _ => {
            return refuse(&format!(
                "{who} can only run queries, which begin with `select` or `with`, and `explain \
                 plan for`"
            ));
        }
    }
    if statement.has_link() {
        return refuse(&format!(
            "{who} can't use links to other databases, where nothing keeps them from writing"
        ));
    }
    Ok(())
}

/// A database that doesn't store Unicode replaces characters that it doesn't know, perhaps with
/// an `@` or a quote. Then the statement isn't the one that `only_reads` has seen.
pub async fn check_characters(server: &mut Server, text: &str) -> Result<(), Error> {
    if server.wire.charset == capabilities::UTF8 {
        return Ok(());
    }
    let others: BTreeSet<char> = text.chars().filter(|c| !c.is_ascii()).collect();
    let others: Vec<char> = others.into_iter().collect();
    // Short enough for a text in any version.
    for part in others.chunks(500) {
        let sent: String = part.iter().collect();
        let back = server
            .ask("select :1 from sys.dual", &[Bind::Text(&sent)])
            .await?;
        if back.first().and_then(|row| row[0].as_deref()) != Some(&sent) {
            return Err(Error::new(
                ErrorKind::ReadOnly,
                "the statement has characters that this database can't store and would replace \
                 with others, which could change what it does",
            ));
        }
    }
    Ok(())
}

/// Whether the user of this session was created as read-only.
pub async fn is_read_only_user(server: &mut Server) -> Result<bool, Error> {
    if server.version[0] < 23 {
        return Ok(false);
    }
    match server
        .ask("select read_only from sys.user_users", &[])
        .await
    {
        Ok(rows) => Ok(rows
            .first()
            .is_some_and(|row| row[0].as_deref() == Some("YES"))),
        // The first releases of 23 don't have it.
        Err(error) if error.code.as_deref() == Some("ORA-00904") => Ok(false),
        Err(error) => Err(error),
    }
}

/// Refuses a login that may change something.
pub async fn check(server: &mut Server) -> Result<(), Error> {
    let read_only = is_read_only_user(server).await?;
    let user = server
        .ask(
            "select sys_context('userenv', 'session_user') from sys.dual",
            &[],
        )
        .await?;
    let user = user
        .into_iter()
        .flatten()
        .next()
        .flatten()
        .ok_or_else(|| Error::new(ErrorKind::Internal, "the server doesn't say who we are"))?;
    for question in questions(server.version[0], read_only) {
        let found = server.ask(&question, &[Bind::Text(&user)]).await?;
        if let Some(reason) = found.into_iter().flatten().next().flatten() {
            return Err(too_powerful(&user, &reason, server.version[0]));
        }
    }
    Ok(())
}

/// Queries of which each returns the reasons to refuse the login, of which one is enough.
fn questions(version: u32, read_only: bool) -> Vec<String> {
    let allowed = if read_only {
        format!("privilege in ({READS}) or {STOPPED}")
    } else {
        format!("privilege in ({READS})")
    };
    let roles = "select role from sys.session_roles";
    let one = "and rownum = 1";
    // The parameter is needed in each query.
    let me = "exists (select 1 from sys.dual where :1 is not null)";
    let mut all = vec![format!(
        "select 'it has the privilege `' || lower(privilege) || '`' from (\
         select privilege from sys.session_privs \
         union select privilege from sys.user_sys_privs) \
         where not ({allowed}) and {me} {one}"
    )];
    // Of such a role, nobody but the administrator sees all rights.
    all.push(format!(
        "select 'it has the role ' || granted_role || ', which isn''t enabled, so what it may \
         do can''t be checked' from sys.user_role_privs \
         where granted_role not in ({roles}) and {me} {one}"
    ));
    if version >= 23 {
        all.push(format!(
            "select 'it has the privilege `' || lower(privilege) || '` on the schema ' || schema \
             from (select privilege, schema from sys.user_schema_privs \
             union select privilege, schema from sys.role_schema_privs) \
             where not ({allowed}) and {me} {one}"
        ));
    }
    let owned = if read_only {
        // What these do isn't part of the transaction of the session.
        "object_type in ('SEQUENCE', 'DATABASE LINK', 'JOB', 'PROGRAM', 'CHAIN')"
    } else {
        "object_type <> 'SYNONYM'"
    };
    all.push(format!(
        "select 'it owns the ' || lower(object_type) || ' ' || object_name \
         from sys.user_objects where {owned} and {me} {one}"
    ));
    let oracle = "(select username from sys.all_users where oracle_maintained = 'Y')";
    let harmless = "privilege in ('SELECT', 'READ', 'FLASHBACK', 'MERGE VIEW', 'QUERY REWRITE', \
        'INHERIT PRIVILEGES', 'INHERIT REMOTE PRIVILEGES', 'KEEP SEQUENCE') \
        and type <> 'SEQUENCE' or type = 'TYPE'";
    let harmless = if read_only {
        // Its own code could still reach files, jobs and the network.
        format!(
            "{harmless} or type in ('TABLE', 'VIEW', 'MATERIALIZED VIEW') \
             or privilege in ('EXECUTE', 'DEBUG') and type not in ('DIRECTORY', 'SEQUENCE') \
             and table_schema not in {oracle}"
        )
    } else {
        harmless.to_owned()
    };
    all.push(format!(
        "select 'it may ' || lower(privilege) || ' the ' || lower(type) || ' ' \
         || table_schema || '.' || table_name from (\
         select privilege, type, table_schema, table_name from sys.all_tab_privs \
         where grantee = :1 or grantee in ({roles}) \
         or grantee = 'PUBLIC' and table_schema not in {oracle}) \
         where not ({harmless}) {one}"
    ));
    if !read_only {
        all.push(format!(
            "select 'it may ' || lower(privilege) || ' columns of ' || table_schema || '.' \
             || table_name from sys.all_col_privs \
             where (grantee = :1 or grantee in ({roles}) \
             or grantee = 'PUBLIC' and table_schema not in {oracle}) \
             and privilege not in ('SELECT', 'READ') {one}"
        ));
    }
    all.push(format!(
        "select 'it may connect to the host ' || host from sys.user_host_aces \
         where status = 'GRANTED' and {me} {one}"
    ));
    all
}

fn too_powerful(user: &str, reason: &str, version: u32) -> Error {
    let example = if version >= 23 {
        "create user querent_agent identified by \"...\" read only;\n\
         grant create session to querent_agent;\n\
         grant read any table on schema app to querent_agent;"
    } else {
        "create user querent_agent identified by \"...\";\n\
         grant create session to querent_agent;\n\
         grant read on app.customers to querent_agent;"
    };
    Error::new(
        ErrorKind::Profile,
        format!(
            "agents can't run statements with the login {user}, because the database can't keep \
             it from changing things: {reason}"
        ),
    )
    .hint(format!(
        "Create a login that can only read, and name it in `agent-login` of the connection:\n\
         {example}"
    ))
}
