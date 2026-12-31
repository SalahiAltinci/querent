//! Opens a connection and signs in.

use std::{net::IpAddr, time::Duration};

use querent_core::{Error, ErrorKind, Profile, Purpose, Secret, TlsMode};
use querent_tls::{connector, handshake_error};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::rustls::pki_types::ServerName;

use crate::{
    error::{lost, protocol, server},
    resp::{self, Budget, Head, Value},
};

const CONNECT: Duration = Duration::from_secs(15);
const HANDSHAKE: Duration = Duration::from_secs(8);
/// How long a server may take to answer the question whether it speaks TLS.
const PROBE: Duration = Duration::from_secs(5);

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Where to connect, and whom to expect there. A tunnel changes only the first.
#[derive(Clone)]
struct Endpoint {
    address: (String, u16),
    name: String,
}

/// Everything to open one more connection like the first.
#[derive(Clone)]
pub struct Target {
    endpoint: Endpoint,
    tls: TlsMode,
    ca_file: Option<std::path::PathBuf>,
    user: Option<String>,
    password: Option<Secret>,
    pub database: u32,
}

pub fn target(profile: &Profile, purpose: Purpose) -> Result<Target, Error> {
    let bad = |message: String| Error::new(ErrorKind::Profile, message);
    let host = profile
        .host
        .clone()
        .ok_or_else(|| bad("this connection has no `host`".to_owned()))?;
    // Connecting to `host` directly would go around the tunnel that the profile asks for, to
    // whatever answers there from this computer.
    if profile.ssh.is_some() {
        return Err(bad(
            "this connection goes through `ssh`, which the Redis driver can't do yet".to_owned(),
        ));
    }
    let port = profile.port.unwrap_or(6379);
    let database = match profile.database.as_deref() {
        None | Some("") => 0,
        Some(text) => text.parse().map_err(|_| {
            bad(format!(
                "`database` is the number of a Redis database, such as 0, not `{text}`"
            ))
        })?,
    };
    if let Some(name) = profile.options.keys().next() {
        return Err(bad(format!("Redis has no option `{name}`")));
    }
    let (user, password) = match (purpose, &profile.agent_login) {
        (Purpose::Agent, Some(login)) => (Some(login.user.clone()), login.password.clone()),
        _ => (profile.user.clone(), profile.password.clone()),
    };
    Ok(Target {
        endpoint: Endpoint {
            address: (host.clone(), port),
            name: host,
        },
        tls: profile.tls,
        ca_file: profile.ca_file.clone(),
        user,
        password,
        database,
    })
}

pub struct Connection {
    pub stream: BufReader<Box<dyn Stream>>,
    pub version: String,
    /// The number of this connection at the server, to unblock it.
    pub id: Option<i64>,
    /// Said with the first statement.
    pub warning: Option<&'static str>,
}

impl Connection {
    pub async fn send(&mut self, arguments: &[impl AsRef<[u8]>]) -> Result<(), Error> {
        let bytes = resp::encode(arguments);
        self.stream.write_all(&bytes).await.map_err(lost)?;
        self.stream.flush().await.map_err(lost)
    }

    /// For the commands of the driver, whose answers are small.
    pub async fn ask(&mut self, arguments: &[impl AsRef<[u8]>]) -> Result<Value, Error> {
        self.answer(arguments, 100_000).await
    }

    /// For the list of all commands, which has many parts.
    pub async fn table(&mut self, arguments: &[impl AsRef<[u8]>]) -> Result<Value, Error> {
        self.answer(arguments, 2_000_000).await
    }

    async fn answer(
        &mut self,
        arguments: &[impl AsRef<[u8]>],
        values: usize,
    ) -> Result<Value, Error> {
        self.send(arguments).await?;
        let head = resp::head(&mut self.stream).await?;
        let mut budget = Budget {
            bytes: 4 << 20,
            values,
        };
        let value = resp::value(&mut self.stream, head, &mut budget, 0).await?;
        match value {
            Value::Error(message) => Err(server(&message)),
            value => Ok(value),
        }
    }
}

fn unreachable(endpoint: &Endpoint, what: impl std::fmt::Display) -> Error {
    let (host, port) = &endpoint.address;
    let place = if host.starts_with('/') {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    Error::new(
        ErrorKind::Unreachable,
        format!("can't reach Redis at {place}: {what}"),
    )
}

async fn transport(endpoint: &Endpoint) -> Result<Box<dyn Stream>, Error> {
    let (host, port) = &endpoint.address;
    #[cfg(unix)]
    if host.starts_with('/') {
        let stream = tokio::net::UnixStream::connect(host)
            .await
            .map_err(|e| unreachable(endpoint, e))?;
        return Ok(Box::new(stream));
    }
    let stream = TcpStream::connect((host.as_str(), *port))
        .await
        .map_err(|e| unreachable(endpoint, e))?;
    let _ = stream.set_nodelay(true);
    Ok(Box::new(stream))
}

async fn encrypted(target: &Target) -> Result<Box<dyn Stream>, Error> {
    let (mode, ca_file) = (target.tls, target.ca_file.clone());
    // It reads the certificates from files.
    let connector = tokio::task::spawn_blocking(move || connector(mode, ca_file.as_deref()))
        .await
        .map_err(|_| Error::new(ErrorKind::Internal, "setting up TLS crashed"))??;
    let name = ServerName::try_from(target.endpoint.name.clone())
        .map_err(|_| Error::new(ErrorKind::Profile, "`host` is no name that TLS can check"))?;
    let stream = transport(&target.endpoint).await?;
    let silent = "there is no safe connection to the server: it doesn't answer, maybe this \
                  port doesn't use TLS";
    // A server that doesn't speak TLS can wait forever for the rest of what it takes for a
    // line.
    let stream = timeout(HANDSHAKE, connector.connect(name, stream))
        .await
        .map_err(|_| Error::new(ErrorKind::Tls, silent))?
        .map_err(|e| handshake_error(&e, &target.endpoint.name))?;
    Ok(Box::new(stream))
}

fn is_local(host: &str) -> bool {
    host.starts_with('/')
        || host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Redis has no way to ask for TLS on a port, so `prefer` sends a `ping` in the clear, which
/// tells nothing, and looks whether the answer is one of Redis.
async fn stream(target: &Target) -> Result<(Box<dyn Stream>, Option<&'static str>), Error> {
    let socket = target.endpoint.address.0.starts_with('/');
    match target.tls {
        TlsMode::Disable => Ok((transport(&target.endpoint).await?, None)),
        _ if socket && target.tls == TlsMode::Prefer => {
            Ok((transport(&target.endpoint).await?, None))
        }
        TlsMode::Prefer => {
            let mut plain = BufReader::new(transport(&target.endpoint).await?);
            let asked = async {
                plain.write_all(b"PING\r\n").await.map_err(lost)?;
                resp::head(&mut plain).await
            };
            match timeout(PROBE, asked).await {
                // A server that refuses everybody says so here, and may close right after.
                Ok(Ok(Head::Error(message))) if !message.starts_with("NOAUTH") => {
                    Err(protocol_refused(&message))
                }
                Ok(Ok(Head::Status(_) | Head::Error(_))) => {
                    let warning = (!is_local(&target.endpoint.address.0)).then_some(
                        "the server doesn't use TLS on this port, so this connection is not \
                         encrypted",
                    );
                    Ok((plain.into_inner(), warning))
                }
                _ => Ok((encrypted(target).await?, None)),
            }
        }
        _ => Ok((encrypted(target).await?, None)),
    }
}

pub async fn connect(target: &Target) -> Result<Connection, Error> {
    match timeout(CONNECT, open(target)).await {
        Ok(result) => result,
        Err(_) => Err(unreachable(&target.endpoint, "no answer in time")),
    }
}

async fn open(target: &Target) -> Result<Connection, Error> {
    let (stream, warning) = stream(target).await?;
    let mut connection = Connection {
        stream: BufReader::new(stream),
        version: String::new(),
        id: None,
        warning,
    };
    let hello = sign_in(&mut connection, target)
        .await
        .map_err(|mut error| {
            // Before the login is done, everything that isn't about it means no usable server.
            if error.kind == ErrorKind::Lost {
                error.kind = ErrorKind::Unreachable;
            }
            error
        })?;
    if let Value::Map(entries) = &hello {
        for (key, value) in entries {
            match (key.as_str(), value) {
                (Some("version"), value) => {
                    connection.version = value.as_str().unwrap_or_default().to_owned();
                }
                (Some("id"), Value::Integer(id)) => connection.id = Some(*id),
                _ => {}
            }
        }
    }
    if target.database != 0 {
        connection
            .ask(&["SELECT", &target.database.to_string()])
            .await
            .map_err(|mut error| {
                if error.message.contains("out of range") || error.message.contains("invalid DB") {
                    error.kind = ErrorKind::NoDatabase;
                }
                error
            })?;
    }
    Ok(connection)
}

/// Signs in and switches to version 3 of the protocol, or stays with 2 where the server is too
/// old.
async fn sign_in(connection: &mut Connection, target: &Target) -> Result<Value, Error> {
    let password = target.password.as_ref().map(Secret::expose);
    // A user without a password still signs in as that user, never as `default`. The server
    // takes any password for a user that needs none.
    let hello = match (&target.user, password) {
        (None, None) => connection.ask(&["HELLO", "3"]).await,
        (user, password) => {
            let user = user.as_deref().unwrap_or("default");
            let auth = ["HELLO", "3", "AUTH", user, password.unwrap_or_default()];
            connection.ask(&auth).await
        }
    };
    let refused = |mut error: Error| {
        if matches!(error.kind, ErrorKind::Statement) {
            error.kind = ErrorKind::Authentication;
        }
        error
    };
    match hello {
        Ok(value) => Ok(value),
        Err(error) if error.message.contains("unknown command") => {
            match (&target.user, password) {
                (Some(user), password) => {
                    let auth = ["AUTH", user, password.unwrap_or_default()];
                    connection.ask(&auth).await.map_err(refused)?;
                }
                (None, Some(password)) => {
                    connection.ask(&["AUTH", password]).await.map_err(refused)?;
                }
                (None, None) => {}
            }
            connection.ask(&["PING"]).await.map(|_| Value::Null)
        }
        // Protected mode, too many clients and such are about the server.
        Err(error) if error.code.as_deref() == Some("DENIED") => {
            Err(protocol_refused(&error.message))
        }
        Err(error) if error.message.contains("max number of clients") => {
            Err(protocol_refused(&error.message))
        }
        Err(error) if error.kind == ErrorKind::Lost => Err(error),
        Err(error) => Err(refused(error)),
    }
}

fn protocol_refused(message: &str) -> Error {
    let mut error = protocol(message);
    error.kind = ErrorKind::Unreachable;
    error.message = message.to_owned();
    error
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

    use querent_core::{DatabaseKind, SshTunnel};

    use super::*;

    #[test]
    fn a_profile_with_a_tunnel_never_leads_to_a_direct_connection() {
        let mut profile = Profile::new(DatabaseKind::Redis);
        profile.host = Some("localhost".to_owned());
        profile.ssh = Some(SshTunnel {
            host: "jump".to_owned(),
            port: None,
            user: None,
        });
        for purpose in [Purpose::User, Purpose::Agent] {
            let error = target(&profile, purpose).err().unwrap();
            assert_eq!(error.kind, ErrorKind::Profile);
        }
    }
}
