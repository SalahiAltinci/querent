//! Connection profiles: how to reach a database and who may do what there.

use std::{collections::BTreeMap, fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Secret, secret::serialize_exposed};

/// Everything needed to reach one database, except its name, which belongs to the store.
///
/// It can be read from a connection file but not written with `Serialize`, because it holds
/// passwords. [`Profile::expose`] is the explicit way.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Profile {
    pub kind: DatabaseKind,
    /// A host name or address, or a path beginning with `/` for a Unix socket.
    pub host: Option<String>,
    /// `None` means the usual port, see [`DatabaseKind::default_port`].
    pub port: Option<u16>,
    /// The database on the server, or the path of a SQLite file.
    pub database: Option<String>,
    pub user: Option<String>,
    pub password: Option<Secret>,
    #[serde(default)]
    pub tls: TlsMode,
    /// Certificates to trust instead of those of the system.
    pub ca_file: Option<PathBuf>,
    #[serde(default)]
    pub access: Access,
    #[serde(default)]
    pub agents: AgentAccess,
    /// Whether agents may ask the user for changes.
    #[serde(default)]
    pub agent_changes: AgentChanges,
    /// A statement that may write needs a confirmation from the user.
    #[serde(default)]
    pub production: bool,
    /// Another user for agents, so that the database can limit them too.
    pub agent_login: Option<Login>,
    pub ssh: Option<SshTunnel>,
    /// The Unix socket at which the server answers, behind the tunnel that the engine has made for
    /// `ssh`. It is never in a file. A driver connects to it instead of to `host` and `port`, and
    /// does everything else as if it had connected to them: it uses TLS as `tls` says and checks
    /// certificates against `host`. A driver refuses a profile with `ssh` and without this.
    #[serde(skip)]
    pub tunnel_socket: Option<PathBuf>,
    /// Settings that only one driver knows. Some of them can be secrets, such as `sslpassword`,
    /// so only their names may be shown.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

/// A user and password that only work together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Login {
    pub user: String,
    #[serde(serialize_with = "serialize_exposed_option", default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
}

/// A machine to go through on the way to the database.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SshTunnel {
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DatabaseKind {
    Postgres,
    Oracle,
    Mysql,
    Sqlite,
    Redis,
    Demo,
}

/// As in `psql`: what `sslmode` means there. Ordered from the laxest to the strictest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TlsMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

/// What the user's own sessions may do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Access {
    #[default]
    ReadWrite,
    ReadOnly,
}

/// What agents may see.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentAccess {
    None,
    #[default]
    Schema,
    Rows,
}

/// Whether agents may ask for a change. A person sees what would run, and proves with Touch ID or
/// the password of the computer that they are there, for each request. Then it runs with the
/// user's own login.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentChanges {
    #[default]
    Never,
    Ask,
}

impl AgentChanges {
    fn is_never(&self) -> bool {
        *self == Self::Never
    }
}

impl Profile {
    /// Whether an agent that may see this connection may ask for a change. It never may where the
    /// user's own sessions can only read, because a change would run in one of them.
    pub fn takes_requests(&self) -> bool {
        self.agent_changes == AgentChanges::Ask
            && self.agents != AgentAccess::None
            && self.access == Access::ReadWrite
    }

    /// Whether the way to the database leads through another machine than in `old`. A host such as
    /// `localhost` is then another one too.
    pub fn goes_another_way_than(&self, old: &Self) -> bool {
        let server = |profile: &Self| {
            let ssh = profile.ssh.as_ref()?;
            Some((ssh.host.clone(), ssh.port.unwrap_or(22)))
        };
        server(self) != server(old)
    }
}

impl SshTunnel {
    /// Understands what people type after `ssh`: `me@server`, `server:2222` or `[::1]:2222` as the
    /// host. A user or port that is named twice has to be the same.
    pub fn take_apart(mut self) -> Result<Self, String> {
        let text = self.host.strip_prefix("ssh://").unwrap_or(&self.host);
        let (user, rest) = match text.rsplit_once('@') {
            Some((user, rest)) => (Some(user.to_owned()), rest),
            None => (None, text),
        };
        let (host, port) = match rest.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
            Some((host, "")) => (host, None),
            Some((host, port)) => (host, Some(port.strip_prefix(':').unwrap_or(""))),
            // More than one colon is an address of IPv6.
            None => match rest.split_once(':') {
                Some((host, port)) if !port.contains(':') => (host, Some(port)),
                _ => (rest, None),
            },
        };
        let port = port
            .map(|port| match port.parse::<u16>() {
                Ok(port @ 1..) => Ok(port),
                _ => Err("the port of an SSH server is a number from 1 to 65535".to_owned()),
            })
            .transpose()?;
        let host = host.to_owned();
        if port.is_some() && self.port.is_some() && port != self.port {
            return Err("`ssh.host` and `ssh.port` name different ports".to_owned());
        }
        if user.is_some() && self.user.is_some() && user != self.user {
            return Err("`ssh.host` and `ssh.user` name different users".to_owned());
        }
        self.port = port.or(self.port);
        self.user = user.or(self.user);
        self.host = host;
        self.check()?;
        Ok(self)
    }

    /// These values become arguments of `ssh`, and through the user's configuration also parts of
    /// a shell command, so they hold nothing that means something there.
    pub fn check(&self) -> Result<(), String> {
        let is_plain = |text: &str, more: &[char]| {
            text.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || more.contains(&c))
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c) || more.contains(&c))
        };
        if !is_plain(&self.host, &[':']) {
            return Err(
                "`ssh.host` must be a host name, an address, or a name from `~/.ssh/config`"
                    .to_owned(),
            );
        }
        if self.port == Some(0) {
            return Err("`ssh.port` is a number from 1 to 65535".to_owned());
        }
        if self
            .user
            .as_ref()
            .is_some_and(|user| !is_plain(user, &['@', '+']))
        {
            return Err(
                "`ssh.user` has a character that Querent doesn't pass on to ssh. `User` in \
                 `~/.ssh/config` takes any"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

impl DatabaseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Oracle => "oracle",
            Self::Mysql => "mysql",
            Self::Sqlite => "sqlite",
            Self::Redis => "redis",
            Self::Demo => "demo",
        }
    }

    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::Postgres => Some(5432),
            Self::Oracle => Some(1521),
            Self::Mysql => Some(3306),
            Self::Redis => Some(6379),
            Self::Sqlite | Self::Demo => None,
        }
    }
}

impl fmt::Display for DatabaseKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Profile {
    /// A profile with every other value at its default.
    pub fn new(kind: DatabaseKind) -> Self {
        Self {
            kind,
            host: None,
            port: None,
            database: None,
            user: None,
            password: None,
            tls: TlsMode::default(),
            ca_file: None,
            access: Access::default(),
            agents: AgentAccess::default(),
            agent_changes: AgentChanges::default(),
            production: false,
            agent_login: None,
            ssh: None,
            tunnel_socket: None,
            options: BTreeMap::new(),
        }
    }

    /// For writing a connection file: a view that serializes the passwords too.
    pub fn expose(&self) -> ExposedProfile<'_> {
        // Without `..`, a new field can't be forgotten here.
        let Self {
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
            options,
        } = self;
        ExposedProfile {
            kind: *kind,
            host: host.as_deref(),
            port: *port,
            database: database.as_deref(),
            user: user.as_deref(),
            password: password.as_ref(),
            tls: *tls,
            ca_file: ca_file.as_ref(),
            access: *access,
            agents: *agents,
            agent_changes: *agent_changes,
            production: *production,
            agent_login: agent_login.as_ref(),
            ssh: ssh.as_ref(),
            options,
        }
    }
}

/// Leaves out the values of the options. The passwords hide themselves.
impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Without `..`, a new field can't be forgotten here.
        let Self {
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
            tunnel_socket,
            options,
        } = self;
        f.debug_struct("Profile")
            .field("kind", kind)
            .field("host", host)
            .field("port", port)
            .field("database", database)
            .field("user", user)
            .field("password", password)
            .field("tls", tls)
            .field("ca_file", ca_file)
            .field("access", access)
            .field("agents", agents)
            .field("agent_changes", agent_changes)
            .field("production", production)
            .field("agent_login", agent_login)
            .field("ssh", ssh)
            .field("tunnel_socket", tunnel_socket)
            .field("options", &options.keys())
            .finish()
    }
}

/// See [`Profile::expose`].
#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct ExposedProfile<'a> {
    kind: DatabaseKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    database: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<&'a str>,
    #[serde(serialize_with = "serialize_exposed_option")]
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<&'a Secret>,
    tls: TlsMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    ca_file: Option<&'a PathBuf>,
    access: Access,
    agents: AgentAccess,
    /// Left out as long as it is the usual one, so that an older Querent can read the file.
    #[serde(skip_serializing_if = "AgentChanges::is_never")]
    agent_changes: AgentChanges,
    production: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_login: Option<&'a Login>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ssh: Option<&'a SshTunnel>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    options: &'a BTreeMap<String, String>,
}

fn serialize_exposed_option<S: serde::Serializer>(
    secret: &Option<impl std::borrow::Borrow<Secret>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match secret {
        Some(secret) => serialize_exposed(secret.borrow(), serializer),
        None => serializer.serialize_none(),
    }
}

/// Where profiles come from. The calls may read files and do slow cryptography, so the engine
/// makes them on a thread of their own.
pub trait ProfileStore: Send + Sync {
    /// All names in order. Works while the key is locked.
    fn names(&self) -> Result<Vec<String>, StoreError>;

    fn load(&self, name: &str) -> Result<Profile, StoreError>;

    /// True while the key needs a passphrase that nobody has given yet.
    fn is_locked(&self) -> bool;

    /// Does nothing when the key isn't locked.
    fn unlock(&self, passphrase: &Secret) -> Result<(), StoreError>;
}

/// Why a store can't give out a profile. Contains no password and no content of a file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("the SSH key is locked")]
    Locked,
    #[error("there is no connection named `{0}`")]
    NotFound(String),
    #[error("this is not the passphrase of the SSH key")]
    WrongPassphrase,
    /// Anything else, as a text for the user.
    #[error("{0}")]
    Other(String),
}

/// A name becomes a file name, so it can't contain a path: `[A-Za-z0-9][A-Za-z0-9._-]*`, and
/// at most 100 characters.
pub fn is_valid_name(name: &str) -> bool {
    name.len() <= 100
        && name.starts_with(|first: char| first.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
kind = "postgres"
host = "db.example.com"
port = 5433
database = "shop"
user = "app"
password = "hunter2"
tls = "verify-full"
ca-file = "/etc/ca.pem"
access = "read-only"
agents = "rows"
agent-changes = "ask"
production = true

[agent-login]
user = "reader"
password = "hunter3"

[ssh]
host = "jump.example.com"
user = "me"

[options]
application_name = "querent"
sslpassword = "hunter4"
"#;

    #[test]
    fn a_written_profile_reads_back_the_same() {
        let profile: Profile = toml::from_str(FULL).unwrap();
        assert_eq!(profile.tls, TlsMode::VerifyFull);
        assert_eq!(profile.password.as_ref().unwrap().expose(), "hunter2");
        let written = toml::to_string(&profile.expose()).unwrap();
        assert_eq!(toml::from_str::<Profile>(&written).unwrap(), profile);

        let small = Profile::new(DatabaseKind::Demo);
        let written = toml::to_string(&small.expose()).unwrap();
        assert_eq!(toml::from_str::<Profile>(&written).unwrap(), small);
    }

    /// The vault keeps the readers of a file next to the profile.
    #[test]
    fn a_written_profile_can_be_part_of_a_larger_file() {
        #[derive(Serialize)]
        struct File<'a> {
            readers: Vec<&'a str>,
            #[serde(flatten)]
            profile: ExposedProfile<'a>,
        }
        let profile: Profile = toml::from_str(FULL).unwrap();
        let file = File {
            readers: vec!["ssh-ed25519 AAAA"],
            profile: profile.expose(),
        };
        let mut table: toml::Table = toml::from_str(&toml::to_string(&file).unwrap()).unwrap();
        assert!(table.remove("readers").is_some());
        assert_eq!(table.try_into::<Profile>().unwrap(), profile);
    }

    #[test]
    fn printing_a_profile_hides_its_passwords() {
        let profile: Profile = toml::from_str(FULL).unwrap();
        let text = format!("{profile:?} {profile:#?}");
        assert!(text.contains("db.example.com") && text.contains("sslpassword"));
        assert!(!text.contains("hunter"), "{text}");
    }

    #[test]
    fn a_misspelled_key_is_an_error() {
        let error = toml::from_str::<Profile>("kind = \"demo\"\nproducton = true").unwrap_err();
        assert!(error.to_string().contains("producton"), "{error}");
    }

    #[test]
    fn an_ssh_server_can_be_no_option_and_no_command() {
        let check = |host: &str, user: Option<&str>| {
            let user = user.map(ToOwned::to_owned);
            let host = host.to_owned();
            SshTunnel {
                host,
                port: None,
                user,
            }
            .check()
        };
        for host in [
            "jump",
            "jump.example.com",
            "192.0.2.1",
            "2001:db8::1",
            "::1",
            "a_b-c",
        ] {
            assert_eq!(check(host, Some("me.x-y_z")), Ok(()), "{host}");
        }
        for bad in [
            "",
            "-oProxyCommand=x",
            "-l",
            "a b",
            "a@b",
            "a;b",
            "$(x)",
            "`x`",
            "a/b",
            "a\nb",
            "%h",
            "a'b",
            "a\\b",
            "[::1]",
            "ä",
        ] {
            assert!(check(bad, None).is_err(), "{bad}");
            if !bad.contains('@') {
                assert!(check("jump", Some(bad)).is_err(), "{bad}");
            }
        }
    }

    #[test]
    fn the_socket_of_a_tunnel_is_never_in_a_file() {
        let mut profile: Profile = toml::from_str(FULL).unwrap();
        profile.tunnel_socket = Some("/tmp/x".into());
        let written = toml::to_string(&profile.expose()).unwrap();
        assert!(!written.contains("/tmp/x"), "{written}");
        for name in ["tunnel-socket", "tunnel_socket"] {
            let text = format!("kind = \"demo\"\n{name} = \"/tmp/x\"");
            assert!(toml::from_str::<Profile>(&text).is_err(), "{name}");
        }
    }

    #[test]
    fn names_that_could_leave_the_folder_are_refused() {
        for good in ["shop", "9lives", "a.b_c-d"] {
            assert!(is_valid_name(good), "{good}");
        }
        for bad in ["", ".", "..", "../x", "a/b", "-x", "a b", "ä", "a\0"] {
            assert!(!is_valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn an_ssh_server_can_be_named_as_after_the_command() {
        let server = |host: &str, port, user: Option<&str>| SshTunnel {
            host: host.to_owned(),
            port,
            user: user.map(ToOwned::to_owned),
        };
        for (text, expected) in [
            ("jump", server("jump", None, None)),
            ("me@jump", server("jump", None, Some("me"))),
            (
                "me@corp@jump:2222",
                server("jump", Some(2222), Some("me@corp")),
            ),
            ("ssh://jump:2222", server("jump", Some(2222), None)),
            ("::1", server("::1", None, None)),
            ("me@[::1]:22", server("::1", Some(22), Some("me"))),
            ("[::1]", server("::1", None, None)),
        ] {
            assert_eq!(
                server(text, None, None).take_apart(),
                Ok(expected),
                "{text}"
            );
        }
        for text in [
            "", "@jump", "me@", "jump:", "jump:0", "jump:x", "-x@jump", "me@-x", "[::1]22",
        ] {
            assert!(server(text, None, None).take_apart().is_err(), "{text}");
        }
        let apart = |port, user| server("me@jump:22", port, user).take_apart();
        assert!(apart(Some(22), Some("me")).is_ok());
        assert!(apart(Some(23), None).is_err());
        assert!(apart(None, Some("you")).is_err());
    }
}
