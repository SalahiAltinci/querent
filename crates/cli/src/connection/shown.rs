//! What a person may see of a connection: everything but passwords, also where they don't belong.

use std::fmt::Write;

use querent_core::{AgentChanges, DatabaseKind, Profile};
use querent_vault::check_host;

use super::questions::{self, name_of};
use crate::terminal::{printable, toml_text};

const HIDDEN: &str = "not shown, because it could contain a password";

/// Whether a text looks like a URL or a list of settings, where a password can be in the middle.
fn may_hide_a_password(text: &str) -> bool {
    let mut text = text.to_lowercase();
    text.retain(|c| !c.is_whitespace());
    ["://", "password=", "passwd=", "pwd="]
        .iter()
        .any(|sign| text.contains(sign))
}

/// The value for the brackets of a question.
pub fn in_brackets(text: &str) -> String {
    if may_hide_a_password(text) {
        HIDDEN.to_owned()
    } else {
        printable(text)
    }
}

/// `key = value`, always on one line. `None` when there is no value.
fn line(key: &str, value: Option<&str>) -> Option<String> {
    let value = value?;
    Some(if may_hide_a_password(value) {
        format!("# {key}: {HIDDEN}")
    } else {
        format!("{key} = {}", toml_text(value))
    })
}

fn host_line(key: &str, host: Option<&str>) -> Option<String> {
    match host {
        Some(host) if check_host(host).is_err() => Some(format!("# {key}: {HIDDEN}")),
        host => line(key, host),
    }
}

/// The names of the options. Some values are secrets, and only a driver knows which.
fn options_line(profile: &Profile) -> Option<String> {
    let names: Vec<String> = profile.options.keys().map(|name| toml_text(name)).collect();
    (!names.is_empty()).then(|| format!("# options, without their values: {}", names.join(", ")))
}

/// The whole connection as TOML. What isn't shown is mentioned in comments. Every value stays on
/// its line, so none can look like more than it is.
pub fn toml(name: &str, profile: &Profile) -> String {
    // Without `..`, a new field can't be forgotten here.
    let Profile {
        kind,
        host,
        port,
        database,
        user,
        password,
        tls,
        ca_file,
        access,
        agents,
        agent_changes,
        production,
        agent_login,
        ssh,
        tunnel_socket: _,
        options: _,
    } = profile;
    let set = |is_set| {
        if is_set {
            "set, but not shown"
        } else {
            "not set"
        }
    };
    let ca_file = ca_file.as_ref().map(|path| path.display().to_string());
    let mut lines = vec![
        line("name", Some(name)),
        line("kind", Some(kind.as_str())),
        host_line("host", host.as_deref()),
        port.map(|port| format!("port = {port}")),
        line("database", database.as_deref()),
        line("user", user.as_deref()),
        Some(format!("# password: {}", set(password.is_some()))),
        line("tls", Some(name_of(&questions::TLS, *tls))),
        line("ca-file", ca_file.as_deref()),
        line("access", Some(name_of(&questions::ACCESS, *access))),
        line("agents", Some(name_of(&questions::AGENTS, *agents))),
        (*agent_changes == AgentChanges::Ask).then(|| "agent-changes = \"ask\"".to_owned()),
        Some(format!("production = {production}")),
        options_line(profile),
    ];
    if let Some(login) = agent_login {
        lines.extend([
            Some("\n[agent-login]".to_owned()),
            line("user", Some(&login.user)),
            Some(format!("# password: {}", set(login.password.is_some()))),
        ]);
    }
    if let Some(ssh) = ssh {
        lines.extend([
            Some("\n[ssh]".to_owned()),
            host_line("host", Some(&ssh.host)),
            ssh.port.map(|port| format!("port = {port}")),
            line("user", ssh.user.as_deref()),
        ]);
    }
    let lines: Vec<String> = lines.into_iter().flatten().collect();
    lines.join("\n")
}

/// Enough to notice that this is another connection than the one that was meant.
pub fn summary(profile: &Profile) -> String {
    let login = profile.agent_login.as_ref();
    let lines = [
        line("kind", Some(profile.kind.as_str())),
        host_line("ssh.host", profile.ssh.as_ref().map(|ssh| &*ssh.host)),
        host_line("host", profile.host.as_deref()),
        line("database", profile.database.as_deref()),
        line("user", profile.user.as_deref()),
        line("user for agents", login.map(|login| &*login.user)),
        profile.production.then(|| "production = true".to_owned()),
    ];
    indented(lines)
}

/// Values that have a say in where a password goes, but that few people look at.
pub fn without_question(profile: &Profile) -> Option<String> {
    let ssh = profile.ssh.as_ref();
    let ca_file = profile.ca_file.as_ref();
    let lines = [
        host_line("ssh.host", ssh.map(|ssh| &*ssh.host)),
        ssh.and_then(|ssh| ssh.port)
            .map(|port| format!("ssh.port = {port}")),
        line("ssh.user", ssh.and_then(|ssh| ssh.user.as_deref())),
        line(
            "ca-file",
            ca_file.map(|path| path.display().to_string()).as_deref(),
        ),
        options_line(profile),
    ];
    let text = indented(lines);
    (!text.is_empty()).then_some(text)
}

fn indented(lines: impl IntoIterator<Item = Option<String>>) -> String {
    let mut text = String::new();
    for line in lines.into_iter().flatten() {
        // Writing to a `String` can't fail.
        let _ = writeln!(text, "  {line}");
    }
    text.trim_end().to_owned()
}

pub fn has_server(kind: DatabaseKind) -> bool {
    !matches!(kind, DatabaseKind::Demo | DatabaseKind::Sqlite)
}

#[cfg(test)]
mod tests {
    use querent_core::{Login, Secret, SshTunnel};

    use super::*;

    fn profile() -> Profile {
        let secret = || Some(Secret::new("hunter2".to_owned()));
        Profile {
            host: Some("db.example.com".to_owned()),
            port: Some(1),
            database: Some("a\"\\\n# password: not set\u{202e}\u{e0041}ü".to_owned()),
            user: Some("app".to_owned()),
            password: secret(),
            ca_file: Some("/ca.pem".into()),
            agent_login: Some(Login {
                user: "reader".to_owned(),
                password: secret(),
            }),
            ssh: Some(SshTunnel {
                host: "jump".to_owned(),
                port: Some(22),
                user: Some("me".to_owned()),
            }),
            ..Profile::new(DatabaseKind::Postgres)
        }
    }

    #[test]
    fn what_is_shown_is_the_same_connection_without_passwords() {
        let shown = toml("shop", &profile());
        assert!(
            !shown.contains("hunter2") && !shown.contains('\u{202e}'),
            "{shown}"
        );
        // The value didn't add a line of its own.
        assert!(!shown.contains("\n# password: not set"), "{shown}");
        let read = querent_vault::parse(shown.as_bytes()).unwrap();
        assert_eq!(read.name.as_deref(), Some("shop"));
        let mut expected = profile();
        expected.password = None;
        expected.agent_login.as_mut().unwrap().password = None;
        assert_eq!(read.profile, expected);
    }

    #[test]
    fn a_password_in_the_wrong_place_is_not_shown() {
        let url = || "postgres://app:hunter2@db/shop".to_owned();
        let mut wrong = profile();
        wrong.host = Some("app:hunter2@db".to_owned());
        wrong.database = Some(url());
        wrong.user = Some("Password = hunter2".to_owned());
        wrong.ssh.as_mut().unwrap().host = "me:hunter2@jump".to_owned();
        wrong.agent_login.as_mut().unwrap().user = url();
        wrong
            .options
            .insert("sslpassword".to_owned(), "hunter2".to_owned());
        wrong
            .options
            .insert("x\n# host".to_owned(), "hunter2".to_owned());
        for shown in [
            toml("shop", &wrong),
            summary(&wrong),
            without_question(&wrong).unwrap(),
            in_brackets(&url()),
        ] {
            assert!(!shown.contains("hunter2"), "{shown}");
            assert!(!shown.contains("\n# host\""), "{shown}");
            assert!(shown.contains("not shown"), "{shown}");
        }
        assert!(toml("shop", &wrong).contains("\"sslpassword\""));
    }
}
