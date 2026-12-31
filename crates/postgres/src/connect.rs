//! From a profile to a signed-in connection: finding the server, agreeing on TLS, the password,
//! and the second connection that a request to cancel needs.

use std::{
    fmt,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    time::Duration,
};

use async_trait::async_trait;
use bytes::BytesMut;
use fallible_iterator::FallibleIterator;
use postgres_protocol::{
    authentication::{
        md5_hash,
        sasl::{ChannelBinding, SCRAM_SHA_256, SCRAM_SHA_256_PLUS, ScramSha256},
    },
    message::{backend::Message, frontend},
};
use querent_core::{
    Cancel, DatabaseKind, Error, ErrorKind, Notice, Profile, Purpose, Secret, TlsMode,
};
use querent_tls as tls;
use rustls::pki_types::ServerName;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpSocket, TcpStream, UnixStream, lookup_host},
    time::{Instant, timeout, timeout_at},
};
use tokio_rustls::TlsConnector;

use crate::{
    error::Report,
    wire::{Stream, Wire, unsendable},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// What `postgres-protocol` accepts from a server, so that nobody can keep the engine busy.
const MOST_ITERATIONS: u32 = 100_000;

/// How `application_name` shows up in the list of sessions of the server.
const NAME: &str = "querent";
const AGENT_NAME: &str = "querent agent";

#[derive(Debug, Clone)]
enum Address {
    Tcp(SocketAddr),
    Unix(PathBuf),
    Tunnel(Tunnel),
}

/// The server, as it is reached through a tunnel that somebody else has made.
#[derive(Debug, Clone)]
struct Tunnel {
    socket: PathBuf,
    /// Of the profile. The machine at the end of the tunnel looks them up.
    host: String,
    port: u16,
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(address) => address.fmt(f),
            Self::Unix(path) => path.display().fmt(f),
            Self::Tunnel(tunnel) => write!(f, "{}:{} through SSH", tunnel.host, tunnel.port),
        }
    }
}

#[derive(Clone)]
struct Tls {
    connector: TlsConnector,
    host: String,
    name: ServerName<'static>,
}

/// Whom to sign in as. User and password always come from the same place.
struct Login<'a> {
    user: &'a str,
    password: Option<&'a Secret>,
    database: &'a str,
    application: &'static str,
}

/// Reaches the server a second time to stop what the first connection is running.
pub struct Canceler {
    address: Address,
    tls: Option<Tls>,
    /// Process and key, which the server gave to the session. Some poolers give none.
    key: Option<(i32, i32)>,
}

#[async_trait]
impl Cancel for Canceler {
    /// Returns when the server has ended the connection, which it does after it has signalled
    /// the session. So the request can't hit a statement that starts later.
    async fn cancel(&self) -> Result<(), Error> {
        let Some((process, key)) = self.key else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "this server doesn't let its sessions be cancelled",
            ));
        };
        let request = async {
            let mut stream = open(&self.address, self.tls.as_ref()).await?.stream;
            let mut message = BytesMut::new();
            frontend::cancel_request(process, key, &mut message);
            let sent = async {
                stream.write_all(&message).await?;
                stream.flush().await?;
                // Some servers just cut the connection, which is as good as a proper end.
                let _ = stream.read_to_end(&mut Vec::new()).await;
                Ok::<_, std::io::Error>(())
            };
            sent.await.map_err(|error| no_answer(&self.address, &error))
        };
        timeout(CANCEL_TIMEOUT, request)
            .await
            .unwrap_or_else(|_| Err(too_slow(CANCEL_TIMEOUT)))
    }
}

pub async fn connect(profile: &Profile, purpose: Purpose) -> Result<(Wire, Canceler), Error> {
    timeout(CONNECT_TIMEOUT, connect_slowly(profile, purpose))
        .await
        .unwrap_or_else(|_| Err(too_slow(CONNECT_TIMEOUT)))
}

async fn connect_slowly(profile: &Profile, purpose: Purpose) -> Result<(Wire, Canceler), Error> {
    let started = Instant::now();
    let login = login(profile, purpose)?;
    let host = profile
        .host
        .as_deref()
        .ok_or_else(|| wrong_profile("the connection has no `host`"))?;
    let port = profile
        .port
        .or(DatabaseKind::Postgres.default_port())
        .unwrap_or_default();
    let addresses = match &profile.tunnel_socket {
        Some(socket) => vec![Address::Tunnel(Tunnel {
            socket: socket.clone(),
            host: host.to_owned(),
            port,
        })],
        None => addresses(host, port).await?,
    };
    // As in `psql`, a Unix socket needs no encryption. A tunnel ends before the server does.
    let tls = match addresses.first() {
        Some(Address::Tcp(_) | Address::Tunnel(_)) if profile.tls != TlsMode::Disable => {
            Some(prepare_tls(host, profile).await?)
        }
        _ => None,
    };
    let mut failure = None;
    for (index, address) in addresses.iter().enumerate() {
        // An address that doesn't answer must not use up the time of the others.
        let left = CONNECT_TIMEOUT.saturating_sub(started.elapsed());
        let share = left / u32::try_from(addresses.len() - index).unwrap_or(u32::MAX);
        let attempt = sign_in(address, tls.as_ref(), profile.tls, &login);
        let result = timeout_at(Instant::now() + share, attempt)
            .await
            .unwrap_or_else(|_| Err(too_slow(share)));
        match result {
            // Another address may be another way to the same server.
            Err(error) if error.kind == ErrorKind::Unreachable && error.code.is_none() => {
                failure.get_or_insert(error);
            }
            result => return result,
        }
    }
    Err(failure
        .unwrap_or_else(|| Error::new(ErrorKind::Unreachable, format!("{host} has no address"))))
}

fn wrong_profile(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Profile, message)
}

fn too_slow(time: Duration) -> Error {
    Error::new(
        ErrorKind::Unreachable,
        format!("no answer within {} seconds", time.as_secs().max(1)),
    )
}

fn no_answer(address: &Address, error: &std::io::Error) -> Error {
    Error::new(
        ErrorKind::Unreachable,
        format!("no connection to {address}: {error}"),
    )
}

fn login(profile: &Profile, purpose: Purpose) -> Result<Login<'_>, Error> {
    // To connect directly would send the password somewhere else.
    if profile.ssh.is_some() && profile.tunnel_socket.is_none() {
        return Err(Error::new(
            ErrorKind::Internal,
            "the connection needs an SSH tunnel, and nobody has made one",
        ));
    }
    if let Some(option) = profile.options.keys().next() {
        return Err(wrong_profile(format!(
            "connections to PostgreSQL have no option `{option}`"
        )));
    }
    let (user, password) = match (&profile.agent_login, purpose) {
        (Some(login), Purpose::Agent) => (Some(&login.user), login.password.as_ref()),
        _ => (profile.user.as_ref(), profile.password.as_ref()),
    };
    let user = user.ok_or_else(|| wrong_profile("the connection has no `user`"))?;
    Ok(Login {
        user,
        password,
        // The same default as in `psql`, but never the name of the separate user for agents,
        // because both have to see the same database.
        database: profile
            .database
            .as_ref()
            .or(profile.user.as_ref())
            .unwrap_or(user),
        application: match purpose {
            Purpose::User => NAME,
            Purpose::Agent => AGENT_NAME,
        },
    })
}

async fn addresses(host: &str, port: u16) -> Result<Vec<Address>, Error> {
    if host.starts_with('/') {
        let path = PathBuf::from(host).join(format!(".s.PGSQL.{port}"));
        return Ok(vec![Address::Unix(path)]);
    }
    let found = lookup_host((host, port)).await.map_err(|error| {
        Error::new(
            ErrorKind::Unreachable,
            format!("the host {host} was not found: {error}"),
        )
    })?;
    Ok(found.map(Address::Tcp).collect())
}

async fn prepare_tls(host: &str, profile: &Profile) -> Result<Tls, Error> {
    let name = ServerName::try_from(host.to_owned())
        .map_err(|_| wrong_profile(format!("`{host}` is not a host name")))?;
    let (mode, ca_file) = (profile.tls, profile.ca_file.clone());
    let connector = tokio::task::spawn_blocking(move || tls::connector(mode, ca_file.as_deref()))
        .await
        .map_err(|_| Error::new(ErrorKind::Internal, "loading the certificates failed"))??;
    Ok(Tls {
        connector,
        host: host.to_owned(),
        name,
    })
}

async fn sign_in(
    address: &Address,
    tls: Option<&Tls>,
    mode: TlsMode,
    login: &Login<'_>,
) -> Result<(Wire, Canceler), Error> {
    let prefer = tls.is_some() && mode == TlsMode::Prefer;
    let (mut signed_in, reason) = match attempt(address, tls, !prefer, login).await {
        Ok(signed_in) => (signed_in, "the server offers no TLS".to_owned()),
        // With `prefer`, `psql` goes on without encryption when TLS doesn't work, or when the
        // server lets nobody in who uses it. It would also send a wrong password twice, which
        // locks accounts, so that is left out.
        Err(refusal) if prefer && refusal.may_be_about_tls() => {
            match attempt(address, None, false, login).await {
                Ok(signed_in) => (signed_in, refusal.error.message),
                // Neither way is allowed, or it was never about TLS.
                Err(second) if second.error.kind == ErrorKind::Authentication => {
                    return Err(*refusal.error);
                }
                Err(second) => return Err(*second.error),
            }
        }
        Err(refusal) => return Err(*refusal.error),
    };
    if prefer && signed_in.1.tls.is_none() {
        signed_in.0.notices.extend(unencrypted(address, &reason));
    }
    Ok(signed_in)
}

/// What the user has to know about a connection that anybody on the way can read.
fn unencrypted(address: &Address, reason: &str) -> Option<Notice> {
    let (is_near, what) = match address {
        Address::Tcp(address) => (
            is_loopback(address.ip()),
            "this connection is not encrypted",
        ),
        Address::Unix(_) => return None,
        // Seen from the end of the tunnel.
        Address::Tunnel(Tunnel { host, .. }) => (
            host == "localhost" || host.parse().is_ok_and(is_loopback),
            "the way from the SSH server to the database is not encrypted",
        ),
    };
    (!is_near).then(|| Notice {
        severity: "WARNING".to_owned(),
        code: None,
        message: format!("{what}: {reason}"),
        detail: None,
        hint: Some("With `tls = \"require\"`, it fails instead.".to_owned()),
    })
}

fn is_loopback(address: IpAddr) -> bool {
    address.to_canonical().is_loopback()
}

/// Why an attempt to sign in failed.
struct Refusal {
    error: Box<Error>,
    /// The server had begun to ask for the password.
    asked: bool,
}

impl Refusal {
    /// The configuration of the server can demand a connection without TLS. It says so before
    /// it asks for a password. Afterwards the same code can mean that somebody has put
    /// themselves in between, and to go on without TLS would only help them.
    fn may_be_about_tls(&self) -> bool {
        let demanded = self.error.code.as_deref() == Some("28000");
        !self.asked && (demanded || self.error.kind == ErrorKind::Tls)
    }
}

impl From<Error> for Refusal {
    fn from(error: Error) -> Self {
        Self {
            error: Box::new(error),
            asked: false,
        }
    }
}

async fn attempt(
    address: &Address,
    tls: Option<&Tls>,
    required: bool,
    login: &Login<'_>,
) -> Result<(Wire, Canceler), Refusal> {
    let opened = open(address, tls).await?;
    if tls.is_some() && required && !opened.encrypted {
        let error = Error::new(
            ErrorKind::Tls,
            "the server offers no TLS, but the connection requires it",
        );
        let hint = "If the network is safe, `tls = \"prefer\"` or `\"disable\"` connects without.";
        return Err(error.hint(hint).into());
    }
    let mut wire = Wire::new(opened.stream);
    let mut asked = false;
    let started = start(&mut wire, login, opened.end_point, &mut asked).await;
    let key = started.map_err(|error| Refusal {
        error: Box::new(error),
        asked,
    })?;
    let canceler = Canceler {
        address: address.clone(),
        tls: tls.filter(|_| opened.encrypted).cloned(),
        key,
    };
    Ok((wire, canceler))
}

struct Opened {
    stream: Box<dyn Stream>,
    encrypted: bool,
    /// What the password exchange can be tied to, so that nobody can pass it on to the server
    /// from the middle.
    end_point: Option<Vec<u8>>,
}

impl Opened {
    fn plain(stream: Box<dyn Stream>) -> Self {
        Self {
            stream,
            encrypted: false,
            end_point: None,
        }
    }
}

/// Connects and asks for TLS.
async fn open(address: &Address, tls: Option<&Tls>) -> Result<Opened, Error> {
    let connected = match address {
        Address::Tcp(address) => tcp(*address).await.map(boxed),
        Address::Unix(path) => UnixStream::connect(path).await.map(boxed),
        Address::Tunnel(tunnel) => UnixStream::connect(&tunnel.socket).await.map(boxed),
    };
    let mut stream = connected.map_err(|error| no_answer(address, &error))?;
    let Some(tls) = tls else {
        return Ok(Opened::plain(stream));
    };
    let mut request = BytesMut::new();
    frontend::ssl_request(&mut request);
    // Exactly one byte. Anything behind it would come from somebody in between, and must not
    // be taken for a part of the encrypted conversation.
    let answer = match stream.write_all(&request).await {
        Ok(()) => stream.read_u8().await,
        Err(error) => Err(error),
    };
    match answer.map_err(|error| no_answer(address, &error))? {
        b'S' => {
            let stream = tls
                .connector
                .connect(tls.name.clone(), stream)
                .await
                .map_err(|error| tls::handshake_error(&error, &tls.host))?;
            let certificates = stream.get_ref().1.peer_certificates();
            let end_point = certificates
                .and_then(|certificates| certificates.first())
                .and_then(|certificate| tls::end_point(certificate));
            Ok(Opened {
                stream: Box::new(stream),
                encrypted: true,
                end_point,
            })
        }
        b'N' => Ok(Opened::plain(stream)),
        b'E' => Err(Error::new(
            ErrorKind::Unreachable,
            format!("{address} refused the connection before it began. It may have too many"),
        )),
        _ => Err(Error::new(
            ErrorKind::Unreachable,
            format!("what answers at {address} is not PostgreSQL"),
        )),
    }
}

fn boxed(stream: impl Stream + 'static) -> Box<dyn Stream> {
    Box::new(stream)
}

async fn tcp(address: SocketAddr) -> std::io::Result<TcpStream> {
    let socket = match address {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    // Firewalls forget connections that are silent for long.
    socket.set_keepalive(true)?;
    let stream = socket.connect(address).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// Signs in, and returns what a request to cancel needs.
async fn start(
    wire: &mut Wire,
    login: &Login<'_>,
    end_point: Option<Vec<u8>>,
    asked: &mut bool,
) -> Result<Option<(i32, i32)>, Error> {
    let parameters = [
        ("user", login.user),
        ("database", login.database),
        ("application_name", login.application),
        // Rust strings are UTF-8. Everything else stays as the server and the user's settings
        // there want it, as in `psql`.
        ("client_encoding", "UTF8"),
    ];
    frontend::startup_message(parameters, &mut wire.output)
        .map_err(|_| wrong_profile("the user or database has a character that can't be sent"))?;
    wire.send().await.map_err(refused)?;
    authenticate(wire, login, end_point, asked).await?;
    let mut key = None;
    loop {
        match wire.receive().await.map_err(refused)? {
            Message::BackendKeyData(body) => key = Some((body.process_id(), body.secret_key())),
            Message::ReadyForQuery(_) => {
                wire.signed_in = true;
                return Ok(key);
            }
            Message::ErrorResponse(body) => {
                return Err(Report::read(body.fields()).into_connect_error());
            }
            _ => {}
        }
    }
}

async fn authenticate(
    wire: &mut Wire,
    login: &Login<'_>,
    mut end_point: Option<Vec<u8>>,
    asked: &mut bool,
) -> Result<(), Error> {
    let password = || {
        login.password.map(Secret::expose).ok_or_else(|| {
            wrong_profile(format!(
                "the server asks for a password of {}, but the connection has none",
                login.user
            ))
        })
    };
    let mut scram = None;
    loop {
        match wire.receive().await.map_err(refused)? {
            Message::AuthenticationOk => {
                return match scram {
                    // The server has skipped the proof that it knows the password too.
                    Some(_) => Err(impostor()),
                    None => Ok(()),
                };
            }
            Message::AuthenticationCleartextPassword => {
                frontend::password_message(password()?.as_bytes(), &mut wire.output)
                    .map_err(|error| unsendable_password(&error))?;
            }
            Message::AuthenticationMd5Password(body) => {
                let hash = md5_hash(login.user.as_bytes(), password()?.as_bytes(), body.salt());
                frontend::password_message(hash.as_bytes(), &mut wire.output)
                    .map_err(|error| unsendable_password(&error))?;
            }
            Message::AuthenticationSasl(body) => {
                let offers = |wanted: &str| {
                    let mut names = body.mechanisms();
                    names.any(|name| Ok(name == wanted)).unwrap_or(false)
                };
                let (mechanism, binding) = match end_point.take() {
                    Some(end_point) if offers(SCRAM_SHA_256_PLUS) => (
                        SCRAM_SHA_256_PLUS,
                        ChannelBinding::tls_server_end_point(end_point),
                    ),
                    // Says that it would have been possible. The server ends the exchange if
                    // it had offered it, because then somebody has removed the offer.
                    Some(_) => (SCRAM_SHA_256, ChannelBinding::unrequested()),
                    None => (SCRAM_SHA_256, ChannelBinding::unsupported()),
                };
                if !offers(mechanism) {
                    return Err(unknown_method());
                }
                let exchange = ScramSha256::new(password()?.as_bytes(), binding);
                frontend::sasl_initial_response(mechanism, exchange.message(), &mut wire.output)
                    .map_err(|error| unsendable_password(&error))?;
                scram = Some(exchange);
            }
            Message::AuthenticationSaslContinue(body) => {
                let exchange = scram.as_mut().ok_or_else(unknown_method)?;
                if iterations(body.data()).is_some_and(|count| count > MOST_ITERATIONS) {
                    return Err(too_many_iterations(login.user));
                }
                exchange.update(body.data()).map_err(|_| impostor())?;
                frontend::sasl_response(exchange.message(), &mut wire.output)
                    .map_err(|error| unsendable_password(&error))?;
            }
            Message::AuthenticationSaslFinal(body) => {
                let mut exchange = scram.take().ok_or_else(unknown_method)?;
                exchange.finish(body.data()).map_err(|_| impostor())?;
            }
            Message::ErrorResponse(body) => {
                return Err(Report::read(body.fields()).into_connect_error());
            }
            Message::NoticeResponse(_) => {}
            _ => return Err(unknown_method()),
        }
        if !wire.output.is_empty() {
            *asked = true;
            wire.send().await.map_err(refused)?;
        }
    }
}

/// How often the password was hashed, from a message such as `r=...,s=...,i=4096`.
fn iterations(message: &[u8]) -> Option<u32> {
    let message = std::str::from_utf8(message).ok()?;
    let count = message.split(',').find_map(|part| part.strip_prefix("i="));
    // Digits that don't fit are too many in any case.
    Some(count?.parse().unwrap_or(u32::MAX))
}

fn too_many_iterations(user: &str) -> Error {
    Error::new(
        ErrorKind::Unsupported,
        format!(
            "the password of {user} is stored with more than {MOST_ITERATIONS} rounds of hashing \
             (`scram_iterations`), which Querent doesn't accept"
        ),
    )
    .hint("Lower the setting `scram_iterations` and set the password again.")
}

fn impostor() -> Error {
    Error::new(
        ErrorKind::Tls,
        "the server could not prove that it knows the password, so it may not be the right one",
    )
}

fn unknown_method() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "the server wants another way to sign in than a password, such as Kerberos",
    )
}

fn unsendable_password(error: &std::io::Error) -> Error {
    let reason = unsendable(error).message;
    wrong_profile(format!("the password can't be sent: {reason}"))
}

/// The connection broke before the session had begun.
fn refused(error: Error) -> Error {
    Error {
        kind: ErrorKind::Unreachable,
        ..error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_connection_over_a_network_warns_that_it_is_not_encrypted() {
        let notice = |address: &str| {
            let address = Address::Tcp(address.parse().unwrap());
            unencrypted(&address, "the server offers no TLS")
        };
        assert!(notice("192.0.2.1:5432").unwrap().message.contains("no TLS"));
        assert!(notice("[2001:db8::1]:5432").is_some());
        for near in [
            "127.0.0.1:1",
            "127.1.2.3:1",
            "[::1]:1",
            "[::ffff:127.0.0.1]:1",
        ] {
            assert_eq!(notice(near), None);
        }
        assert_eq!(unencrypted(&Address::Unix("/run".into()), ""), None);

        let behind_tunnel = |host: &str| {
            let tunnel = Tunnel {
                socket: "/run".into(),
                host: host.to_owned(),
                port: 5432,
            };
            unencrypted(&Address::Tunnel(tunnel), "the server offers no TLS")
        };
        let notice = behind_tunnel("db.example.com").unwrap();
        assert!(notice.message.contains("from the SSH server"), "{notice:?}");
        for near in ["localhost", "127.0.0.1", "::1"] {
            assert_eq!(behind_tunnel(near), None);
        }
    }

    #[test]
    fn the_rounds_of_hashing_are_read_from_the_message_of_the_server() {
        assert_eq!(iterations(b"r=abc,s=i=,i=4096"), Some(4096));
        assert_eq!(iterations(b"r=abc,s=x,i=99999999999"), Some(u32::MAX));
        assert_eq!(iterations(b"r=abc"), None);
    }
}
