//! What becomes of the old values when a connection is changed.

use querent_core::{Login, Profile, Secret};

use super::shown::has_server;
use crate::terminal::quoted;

pub const AGENT_PASSWORD: &str = "the password for AI agents";

/// Fills in the secrets that a text for `edit --stdin` doesn't mention: `show` can't print them,
/// so whoever changes its output doesn't have them. An empty text removes one. Returns what was
/// kept.
pub fn keep_secrets(old: &Profile, new: &mut Profile) -> Vec<String> {
    let mut kept = Vec::new();
    // Another kind of database has another meaning for all of this.
    let is_same_kind = old.kind == new.kind;
    if (is_same_kind || has_server(new.kind)) && keep(&old.password, &mut new.password) {
        kept.push("the password".to_owned());
    }
    // The password of one user is no use to another.
    if let (Some(old), Some(new)) = (&old.agent_login, &mut new.agent_login)
        && old.user == new.user
        && keep(&old.password, &mut new.password)
    {
        kept.push(AGENT_PASSWORD.to_owned());
    }
    if is_same_kind {
        for (name, value) in &old.options {
            if !new.options.contains_key(name) {
                kept.push(format!("the option {}", quoted(name)));
                new.options.insert(name.clone(), value.clone());
            }
        }
    }
    new.options.retain(|_, value| !value.is_empty());
    kept
}

fn keep(old: &Option<Secret>, new: &mut Option<Secret>) -> bool {
    match new {
        None => {
            new.clone_from(old);
            new.is_some()
        }
        Some(text) if text.expose().is_empty() => {
            *new = None;
            false
        }
        Some(_) => false,
    }
}

/// The names of the values that differ, without the passwords.
pub fn changed(old: &Profile, new: &Profile) -> Vec<&'static str> {
    // Without `..`, a new field can't be forgotten here.
    let Profile {
        kind,
        host,
        port,
        database,
        user,
        password: _,
        tls,
        ca_file,
        access,
        agents,
        agent_changes,
        production,
        agent_login,
        ssh,
        tunnel_socket: _,
        options,
    } = old;
    let user_of = |login: &Option<Login>| login.as_ref().map(|login| login.user.clone());
    [
        ("kind", *kind != new.kind),
        ("host", *host != new.host),
        ("port", *port != new.port),
        ("database", *database != new.database),
        ("user", *user != new.user),
        ("tls", *tls != new.tls),
        ("ca-file", *ca_file != new.ca_file),
        ("access", *access != new.access),
        ("agents", *agents != new.agents),
        ("agent-changes", *agent_changes != new.agent_changes),
        ("production", *production != new.production),
        (
            "agent-login",
            user_of(agent_login) != user_of(&new.agent_login),
        ),
        ("ssh", *ssh != new.ssh),
        ("options", *options != new.options),
    ]
    .into_iter()
    .filter_map(|(name, is_different)| is_different.then_some(name))
    .collect()
}

/// What happened to each password, because nobody could see it. Empty when there is none.
pub fn passwords(old: &Profile, new: &Profile) -> String {
    let of_agents = |profile: &Profile| {
        let login = profile.agent_login.as_ref();
        login.and_then(|login| login.password.clone())
    };
    let sentences = [
        ("The password", old.password.clone(), new.password.clone()),
        ("The password for AI agents", of_agents(old), of_agents(new)),
    ]
    .map(|(what, old, new)| {
        let fate = match (old, new) {
            (None, None) => return None,
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (old, new) if old == new => "kept",
            _ => "changed",
        };
        Some(format!("{what} was {fate}."))
    });
    let sentences: Vec<String> = sentences.into_iter().flatten().collect();
    sentences.join(" ")
}

#[cfg(test)]
mod tests {
    use querent_core::DatabaseKind;

    use super::*;

    fn profile(password: Option<&str>, options: &[(&str, &str)]) -> Profile {
        let password = password.map(|text| Secret::new(text.to_owned()));
        Profile {
            agent_login: Some(Login {
                user: "reader".to_owned(),
                password: password.clone(),
            }),
            password,
            options: options
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            ..Profile::new(DatabaseKind::Postgres)
        }
    }

    #[test]
    fn a_text_keeps_the_secrets_that_it_does_not_mention() {
        let old = profile(Some("hunter2"), &[("a", "1"), ("b", "2"), ("c", "3")]);
        let mut new = profile(None, &[("b", "x"), ("c", "")]);
        let kept = keep_secrets(&old, &mut new);
        assert_eq!(
            kept,
            [
                "the password",
                "the password for AI agents",
                "the option \"a\""
            ]
        );
        assert_eq!(new, profile(Some("hunter2"), &[("a", "1"), ("b", "x")]));
        assert_eq!(changed(&old, &new), ["options"]);
        assert_eq!(
            passwords(&old, &new),
            "The password was kept. The password for AI agents was kept."
        );

        let mut new = profile(Some(""), &[("a", ""), ("b", ""), ("c", "")]);
        assert!(keep_secrets(&old, &mut new).is_empty());
        assert_eq!(new, profile(None, &[]));

        let mut new = profile(Some("hunter3"), &[]);
        new.agent_login.as_mut().unwrap().user = "robot".to_owned();
        new.agent_login.as_mut().unwrap().password = None;
        keep_secrets(&old, &mut new);
        assert_eq!(new.agent_login.as_ref().unwrap().password, None);
        assert_eq!(
            passwords(&old, &new),
            "The password was changed. The password for AI agents was removed."
        );
        assert_eq!(changed(&old, &new), ["agent-login"]);
    }

    #[test]
    fn another_kind_of_database_gets_no_old_options() {
        let old = profile(Some("hunter2"), &[("a", "1")]);
        let mut new = Profile::new(DatabaseKind::Sqlite);
        assert!(keep_secrets(&old, &mut new).is_empty());
        assert_eq!(new, Profile::new(DatabaseKind::Sqlite));
    }
}
