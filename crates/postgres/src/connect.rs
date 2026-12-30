//! From a profile to a signed-in connection: finding the server, agreeing on TLS, the password,
//! and the second connection that a request to cancel needs.

use std::{fmt, net::SocketAddr, path::PathBuf, time::Duration};

use async_trait::async_trait;
use bytes::BytesMut;
use fallible_iterator::FallibleIterator;
use postgres_protocol::{
    authentication::{
        md5_hash,
        sasl::{ChannelBinding, SCRAM_SHA_256, ScramSha256},
    },
    message::{backend::Message, frontend},
};
use querent_core::{Cancel, DatabaseKind, Error, ErrorKind, Profile, Purpose, Secret, TlsMode};
use rustls::pki_types::ServerName;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpSocket, TcpStream, UnixStream, lookup_host},
    time::{Instant, timeout, timeout_at},
};
use tokio_rustls::TlsConnector;

use crate::{
    error::Report,
    tls,
    wire::{Stream, Wire, unsendable},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// How `application_name` shows up in the list of sessions of the server.
const NAME: &str = "querent";
const AGENT_NAME: &str = "querent agent";

#[derive(Debug, Clone)]
enum Address {
    Tcp(SocketAddr),
    Unix(PathBuf),
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(address) => address.fmt(f),
            Self::Unix(path) => path.display().fmt(f),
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
            let (mut stream, _) = open(&self.address, self.tls.as_ref()).await?;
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
    let addresses = addresses(host, port).await?;
    // As in `psql`, a Unix socket needs no encryption.
    let tls = match addresses.first() {
        Some(Address::Tcp(_)) if profile.tls != TlsMode::Disable => {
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
    if profile.ssh.is_some() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "SSH tunnels don't work yet",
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
    let first = attempt(address, tls, mode != TlsMode::Prefer, login).await;
    match first {
        // With `prefer`, `psql` goes on without encryption when TLS doesn't work, or when the
        // server lets nobody in who uses it. It would also send a wrong password twice, which
        // locks accounts, so that is left out.
        Err(error)
            if tls.is_some()
                && mode == TlsMode::Prefer
                && (error.kind == ErrorKind::Tls || error.code.as_deref() == Some("28000")) =>
        {
            match attempt(address, None, false, login).await {
                // Neither way is allowed, or it was never about TLS.
                Err(second) if second.kind == ErrorKind::Authentication => Err(error),
                second => second,
            }
        }
        first => first,
    }
}

async fn attempt(
    address: &Address,
    tls: Option<&Tls>,
    required: bool,
    login: &Login<'_>,
) -> Result<(Wire, Canceler), Error> {
    let (stream, encrypted) = open(address, tls).await?;
    if tls.is_some() && required && !encrypted {
        return Err(Error::new(
            ErrorKind::Tls,
            "the server offers no TLS, but the connection requires it",
        )
        .hint("If the network is safe, `tls = \"prefer\"` or `\"disable\"` connects without."));
    }
    let mut wire = Wire::new(stream);
    let key = start(&mut wire, login).await?;
    let canceler = Canceler {
        address: address.clone(),
        tls: tls.filter(|_| encrypted).cloned(),
        key,
    };
    Ok((wire, canceler))
}

/// Connects and asks for TLS. The second value tells whether the server agreed.
async fn open(address: &Address, tls: Option<&Tls>) -> Result<(Box<dyn Stream>, bool), Error> {
    let mut stream = match address {
        Address::Tcp(address) => tcp(*address).await,
        Address::Unix(path) => match UnixStream::connect(path).await {
            Ok(stream) => return Ok((Box::new(stream), false)),
            Err(error) => Err(error),
        },
    }
    .map_err(|error| no_answer(address, &error))?;
    let Some(tls) = tls else {
        return Ok((Box::new(stream), false));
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
            Ok((Box::new(stream), true))
        }
        b'N' => Ok((Box::new(stream), false)),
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
async fn start(wire: &mut Wire, login: &Login<'_>) -> Result<Option<(i32, i32)>, Error> {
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
    authenticate(wire, login).await?;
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

async fn authenticate(wire: &mut Wire, login: &Login<'_>) -> Result<(), Error> {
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
                let known = body.mechanisms().any(|name| Ok(name == SCRAM_SHA_256));
                if !known.unwrap_or(false) {
                    return Err(unknown_method());
                }
                let exchange =
                    ScramSha256::new(password()?.as_bytes(), ChannelBinding::unsupported());
                let message = exchange.message();
                frontend::sasl_initial_response(SCRAM_SHA_256, message, &mut wire.output)
                    .map_err(|error| unsendable_password(&error))?;
                scram = Some(exchange);
            }
            Message::AuthenticationSaslContinue(body) => {
                let exchange = scram.as_mut().ok_or_else(unknown_method)?;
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
            wire.send().await.map_err(refused)?;
        }
    }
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
