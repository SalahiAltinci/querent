//! From a profile to a signed-in connection: finding the server, TLS, the listener, which hands
//! connections to databases, and the password.
//!
//! TLS works in another way than with most databases. A port of a listener has either TLS from
//! the first byte or none at all, so nobody can ask for it.

use std::{
    collections::BTreeSet,
    net::SocketAddr,
    os::fd::AsFd,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use bytes::{Buf, BytesMut};
use querent_core::{DatabaseKind, Error, ErrorKind, Notice, Profile, Purpose, TlsMode};
use querent_tls as tls;
use rustls::pki_types::ServerName;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    net::{TcpSocket, TcpStream, lookup_host},
    time::{Instant, timeout, timeout_at},
};
use tokio_rustls::{TlsConnector, client::TlsStream};

use crate::{
    buffer::{Reader, Writer},
    call::{Answer, Message},
    capabilities,
    error::{notice, of_login},
    login::{self, Login},
    wire::{
        ACCEPT, CONNECT, DATA, Framing, Packet, REDIRECT, REFUSE, RESEND, Stream, Urgent, Wire,
        read_packet, write_packets,
    },
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// How long an urgent byte may take before it counts as swallowed.
const URGENT_TIMEOUT: Duration = Duration::from_secs(2);
/// Where urgent bytes don't arrive. Port forwarding, for example by Docker, can stop at one
/// forever.
static NO_URGENT: Mutex<BTreeSet<SocketAddr>> = Mutex::new(BTreeSet::new());

/// Nobody needs to hear more than this before the login.
const MOST_NOTICES: usize = 100;

/// How the program shows up in `v$session`.
const NAME: &str = "querent";
const AGENT_NAME: &str = "querent agent";

/// Listeners send clients to another address when the database is somewhere else.
const MOST_REDIRECTS: usize = 5;
const MOST_RESENDS: usize = 5;

/// The packets that we'd like. The server has the last word, and most stay at 8 KB.
const PACKET_SIZE: u32 = 65_535;
/// The first byte of a refusal from a server that speaks TLS.
const TLS_ALERT: u8 = 21;
/// Longer connect data go into a packet of their own.
const MOST_CONNECT_DATA: usize = 230;

const PROTOCOL_NEWEST: u16 = 319;
const PROTOCOL_OLDEST: u16 = 300;
/// Oracle 12.1.
const PROTOCOL_12: u16 = 315;
const PROTOCOL_18: u16 = 318;

const FLAG_REDIRECTED: u8 = 0x04;
const FLAG_NEW_TLS: u8 = 0x08;
/// The server insists on Oracle's own encryption, which is older than TLS and works in another
/// way.
const FLAG_OWN_ENCRYPTION: u8 = 0x10;
const FLAG_MARKS_END: u32 = 0x0200_0000;
/// What both sides say when they can deal with urgent bytes, see `wire::Urgent`.
const URGENT: u16 = 0x0400;
const FLAG_CHECK_URGENT: u32 = 0x01;

/// Who checks the certificate, and against which name. The address to connect to is something
/// else, and the two may differ.
#[derive(Clone)]
struct Tls {
    connector: TlsConnector,
    host: String,
}

/// Which database the listener should connect us to.
enum Target<'a> {
    Service(&'a str),
    Sid(&'a str),
}

pub struct Connected {
    pub wire: Wire,
    pub notices: Vec<Notice>,
    /// Such as `[23, 26, 4, 0, 0]`.
    pub version: [u32; 5],
    /// In seconds east of UTC.
    pub database_zone: i32,
}

pub async fn connect(profile: &Profile, purpose: Purpose) -> Result<Connected, Error> {
    timeout(CONNECT_TIMEOUT, connect_slowly(profile, purpose))
        .await
        .unwrap_or_else(|_| Err(too_slow(CONNECT_TIMEOUT)))
}

async fn connect_slowly(profile: &Profile, purpose: Purpose) -> Result<Connected, Error> {
    let started = Instant::now();
    let login = login(profile, purpose)?;
    let target = target(profile)?;
    let host = profile
        .host
        .as_deref()
        .ok_or_else(|| wrong_profile("the connection has no `host`"))?;
    let port = profile
        .port
        .or(DatabaseKind::Oracle.default_port())
        .unwrap_or_default();
    let tls = match profile.tls {
        TlsMode::Disable => None,
        mode => Some(prepare_tls(host, mode, profile).await?),
    };
    let addresses = addresses(host, port).await?;
    let mut failure = None;
    for (index, address) in addresses.iter().enumerate() {
        // An address that doesn't answer must not use up the time of the others.
        let left = CONNECT_TIMEOUT.saturating_sub(started.elapsed());
        let share = left / u32::try_from(addresses.len() - index).unwrap_or(u32::MAX);
        let attempt = sign_in(
            *address,
            tls.as_ref(),
            profile.tls,
            (host, port),
            &target,
            &login,
        );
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

fn no_answer(address: SocketAddr, reason: &str) -> Error {
    Error::new(
        ErrorKind::Unreachable,
        format!("no connection to {address}: {reason}"),
    )
}

fn login(profile: &Profile, purpose: Purpose) -> Result<Login<'_>, Error> {
    if profile.ssh.is_some() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "SSH tunnels don't work yet",
        ));
    }
    let (user, password) = match (&profile.agent_login, purpose) {
        (Some(login), Purpose::Agent) => (Some(&login.user), login.password.as_ref()),
        _ => (profile.user.as_ref(), profile.password.as_ref()),
    };
    Ok(Login {
        user: user.ok_or_else(|| wrong_profile("the connection has no `user`"))?,
        password,
        program: match purpose {
            Purpose::User => NAME,
            Purpose::Agent => AGENT_NAME,
        },
    })
}

fn target(profile: &Profile) -> Result<Target<'_>, Error> {
    if let Some(option) = profile.options.keys().find(|option| *option != "sid") {
        return Err(wrong_profile(format!(
            "connections to Oracle have no option `{option}`, only `sid`"
        )));
    }
    let target = match (&profile.database, profile.options.get("sid")) {
        (Some(_), Some(_)) => Err(wrong_profile(
            "the connection has both a service name in `database` and the option `sid`. One of \
             them has to go",
        )),
        (Some(service), None) => Ok(Target::Service(service)),
        (None, Some(sid)) => Ok(Target::Sid(sid)),
        (None, None) => Err(wrong_profile("the connection has no `database`").hint(
            "For Oracle, `database` is the name of a service, such as `FREEPDB1`. With an old \
             SID instead, set `sid` in `options`.",
        )),
    }?;
    let (Target::Service(name) | Target::Sid(name)) = target;
    writable(name)?;
    Ok(target)
}

/// Names go into a text with parentheses, where they could otherwise add something of their own.
fn writable(name: &str) -> Result<(), Error> {
    let wrong = |c: char| c.is_control() || c.is_whitespace() || "()='\"\\#".contains(c);
    if name.is_empty() || name.contains(wrong) {
        return Err(wrong_profile(format!(
            "`{}` can't be the name of a service, SID or host",
            name.escape_debug()
        )));
    }
    Ok(())
}

async fn addresses(host: &str, port: u16) -> Result<Vec<SocketAddr>, Error> {
    let found = lookup_host((host, port)).await.map_err(|error| {
        Error::new(
            ErrorKind::Unreachable,
            format!("the host {host} was not found: {error}"),
        )
    })?;
    Ok(found.collect())
}

async fn prepare_tls(host: &str, mode: TlsMode, profile: &Profile) -> Result<Tls, Error> {
    server_name(host)?;
    let ca_file = profile.ca_file.clone();
    let connector = tokio::task::spawn_blocking(move || tls::connector(mode, ca_file.as_deref()))
        .await
        .map_err(|_| Error::new(ErrorKind::Internal, "loading the certificates failed"))??;
    Ok(Tls {
        connector,
        host: host.to_owned(),
    })
}

fn server_name(host: &str) -> Result<ServerName<'static>, Error> {
    ServerName::try_from(host.to_owned())
        .map_err(|_| wrong_profile(format!("`{host}` is not a host name")))
}

async fn sign_in(
    address: SocketAddr,
    tls: Option<&Tls>,
    mode: TlsMode,
    named: (&str, u16),
    target: &Target<'_>,
    login: &Login<'_>,
) -> Result<Connected, Error> {
    let encrypt = if mode == TlsMode::Prefer { None } else { tls };
    let urgent = !NO_URGENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&address);
    let door = match knock(address, encrypt, named, target, urgent).await {
        Err(Closed::ByTls(sure)) if mode == TlsMode::Prefer => {
            match knock(address, tls, named, target, urgent).await {
                // TLS was only a guess, and a wrong one.
                Err(_) if !sure => Err(Closed::ByTls(false)),
                result => result,
            }
        }
        result => result,
    };
    let accepted = door.map_err(|closed| match closed {
        Closed::Error(error) => error,
        Closed::ByTls(true) => Error::new(
            ErrorKind::Tls,
            format!("{address} speaks TLS, which this connection has turned off"),
        )
        .hint("Set `tls` to `prefer`, or to `verify-full` to also check the certificate."),
        Closed::ByTls(false) if mode == TlsMode::Disable => {
            no_answer(address, "it was closed without an answer")
                .hint("This is also how a port for TLS looks. Then `tls` has to be on.")
        }
        Closed::ByTls(false) => no_answer(address, "it was closed without an answer"),
    })?;
    let mut notices = Vec::new();
    if !accepted.encrypted && mode == TlsMode::Prefer && !address.ip().to_canonical().is_loopback()
    {
        let mut unencrypted = notice(
            "WARNING",
            format!(
                "this connection is not encrypted: port {} has no TLS",
                named.1
            ),
        );
        unencrypted.hint = Some(
            "Listeners have another port for TLS, often 2484. With `tls = \"require\"`, the \
             connection fails instead."
                .to_owned(),
        );
        notices.push(unencrypted);
    }
    let zone = local_zone();
    let framing = Framing {
        wide: true,
        largest: accepted.packet_size,
    };
    let mut wire = Wire::new(accepted.stream, accepted.input, framing);
    let checks = accepted.urgent.is_some();
    let greeted = async {
        if let Some(urgent) = accepted.urgent {
            wire.use_urgent(urgent).await?;
        }
        greet(&mut wire, accepted.marks_end).await
    };
    let database_zone = if checks {
        match timeout(URGENT_TIMEOUT, greeted).await {
            Ok(Ok(zone)) => zone,
            // Nothing secret was sent yet, so it can just begin again.
            _ => {
                NO_URGENT
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(address);
                return Box::pin(sign_in(address, tls, mode, named, target, login)).await;
            }
        }
    } else {
        greeted.await.map_err(refused)?
    };
    let version = enter(&mut wire, login, &zone, &mut notices)
        .await
        .map_err(refused)?;
    Ok(Connected {
        wire,
        notices,
        version,
        database_zone,
    })
}

/// A connection that breaks before anybody is in was never lost.
fn refused(error: Error) -> Error {
    match error.kind {
        ErrorKind::Lost => Error {
            kind: ErrorKind::Unreachable,
            ..error
        },
        _ => error,
    }
}

enum Closed {
    Error(Error),
    /// We spoke without TLS, and whoever is there speaks nothing else. This is only a guess
    /// when there was no answer at all.
    ByTls(bool),
}

impl From<Error> for Closed {
    fn from(error: Error) -> Self {
        Self::Error(error)
    }
}

enum Socket {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl Socket {
    fn both(&mut self) -> &mut (dyn SomeStream + '_) {
        match self {
            Self::Plain(stream) => stream,
            Self::Tls(stream) => stream,
        }
    }

    fn boxed(self) -> Box<dyn Stream> {
        match self {
            Self::Plain(stream) => Box::new(stream),
            Self::Tls(stream) => stream,
        }
    }

    fn into_tcp(self) -> TcpStream {
        match self {
            Self::Plain(stream) => stream,
            Self::Tls(stream) => stream.into_inner().0,
        }
    }
}

trait SomeStream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> SomeStream for T {}

/// What the listener has let through.
struct Accepted {
    stream: Box<dyn Stream>,
    input: BytesMut,
    encrypted: bool,
    packet_size: usize,
    marks_end: bool,
    urgent: Option<Urgent>,
}

/// Asks the listener for the database, and goes where it sends us.
async fn knock(
    address: SocketAddr,
    tls: Option<&Tls>,
    named: (&str, u16),
    target: &Target<'_>,
    urgent: bool,
) -> Result<Accepted, Closed> {
    let mut address = address;
    let mut data = connect_data(tls.is_some(), named, target)?;
    let mut tls = tls.cloned();
    let mut flags = 0;
    for _ in 0..=MOST_REDIRECTS {
        match ask(address, tls.as_ref(), &data, flags, target, urgent).await? {
            Reply::Accepted(accepted) => return Ok(accepted),
            Reply::Redirect(text) => {
                let (to, new_data) = text.split_once('\0').unwrap_or((&text, &data));
                let (host, port) = redirected(to).ok_or_else(|| {
                    no_answer(address, "it sends us somewhere else, but doesn't say where")
                })?;
                let found = addresses(&host, port).await?;
                address = *found.first().ok_or_else(|| {
                    Error::new(ErrorKind::Unreachable, format!("{host} has no address"))
                })?;
                if let Some(tls) = &mut tls {
                    // The name comes from a listener whose certificate was fine.
                    tls.host = host;
                }
                data = new_data.to_owned();
                flags = FLAG_REDIRECTED;
            }
        }
    }
    Err(no_answer(
        address,
        "it was sent from one address to the next too often",
    )
    .into())
}

fn connect_data(tls: bool, named: (&str, u16), target: &Target<'_>) -> Result<String, Error> {
    let (host, port) = named;
    writable(host)?;
    let protocol = if tls { "tcps" } else { "tcp" };
    let database = match target {
        Target::Service(name) => format!("(SERVICE_NAME={name})"),
        Target::Sid(name) => format!("(SID={name})"),
    };
    Ok(format!(
        "(DESCRIPTION=(ADDRESS=(PROTOCOL={protocol})(HOST={host})(PORT={port}))\
         (CONNECT_DATA={database}(CID=(PROGRAM={NAME})(HOST=unknown)(USER=unknown))))"
    ))
}

/// Host and port in a text such as `(ADDRESS=(PROTOCOL=tcp)(HOST=db2)(PORT=1521))`.
fn redirected(text: &str) -> Option<(String, u16)> {
    let upper = text.to_ascii_uppercase();
    let value = |name: &str| {
        let start = upper.find(name)? + name.len();
        let value = text.get(start..)?;
        let value = value.trim_start().strip_prefix('=')?;
        Some(value.split(')').next()?.trim().to_owned())
    };
    Some((value("(HOST")?, value("(PORT")?.parse().ok()?))
}

enum Reply {
    Accepted(Accepted),
    Redirect(String),
}

async fn ask(
    address: SocketAddr,
    tls: Option<&Tls>,
    data: &str,
    flags: u8,
    target: &Target<'_>,
    urgent: bool,
) -> Result<Reply, Closed> {
    let stream = tcp(address)
        .await
        .map_err(|error| no_answer(address, &error.to_string()))?;
    let mut socket = match tls {
        Some(tls) => Socket::Tls(encrypt(stream, tls).await?),
        None => Socket::Plain(stream),
    };
    let framing = Framing {
        wide: false,
        largest: usize::from(u16::MAX),
    };
    let request = connect_request(data, flags, framing, urgent && tls.is_none());
    let mut input = BytesMut::new();
    for _ in 0..MOST_RESENDS {
        let sent = socket.both().write_all(&request).await;
        let sent = match sent {
            Ok(()) => socket.both().flush().await,
            error => error,
        };
        let packet = match sent {
            Ok(()) => next(&mut socket, &mut input, framing).await,
            Err(error) => Err(error.to_string()),
        };
        let packet = match packet {
            Ok(packet) => packet,
            // A listener with TLS says so in the language of TLS, or just hangs up.
            Err(_) if tls.is_none() && matches!(input[..], [] | [TLS_ALERT, 3, ..]) => {
                return Err(Closed::ByTls(!input.is_empty()));
            }
            Err(reason) => return Err(no_answer(address, &reason).into()),
        };
        match packet.kind {
            ACCEPT => {
                return accept(socket, input, &packet.body, tls.is_some())
                    .map(Reply::Accepted)
                    .map_err(Closed::Error);
            }
            REFUSE => return Err(refusal(&packet.body, address, target).into()),
            RESEND => {
                if let Some(tls) = tls
                    && packet.flags & FLAG_NEW_TLS != 0
                {
                    // Another process of the server takes over, and it begins with TLS anew.
                    let stream = encrypt(socket.into_tcp(), tls).await?;
                    socket = Socket::Tls(stream);
                    input.clear();
                }
            }
            REDIRECT => {
                let mut reader = Reader::new(&packet.body);
                let length = usize::from(reader.u16().unwrap_or(0));
                let mut text = packet.body.clone();
                text.advance(text.len().min(2));
                if text.len() < length {
                    let rest = next(&mut socket, &mut input, framing)
                        .await
                        .map_err(|reason| no_answer(address, &reason))?;
                    text.extend_from_slice(&rest.body);
                }
                text.truncate(length);
                return Ok(Reply::Redirect(String::from_utf8_lossy(&text).into_owned()));
            }
            _ => return Err(not_oracle(address).into()),
        }
    }
    Err(no_answer(address, "it asks for the same again and again").into())
}

fn not_oracle(address: SocketAddr) -> Error {
    Error::new(
        ErrorKind::Unreachable,
        format!("what answers at {address} is not an Oracle listener"),
    )
}

async fn next(
    socket: &mut Socket,
    input: &mut BytesMut,
    framing: Framing,
) -> Result<Packet, String> {
    read_packet(&mut socket.both(), input, framing).await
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

async fn encrypt(stream: TcpStream, tls: &Tls) -> Result<Box<TlsStream<TcpStream>>, Error> {
    let name = server_name(&tls.host)?;
    let result = tls.connector.connect(name, stream).await;
    result.map(Box::new).map_err(|error| {
        let failure = tls::handshake_error(&error, &tls.host);
        if failure.hint.is_some() {
            return failure;
        }
        failure.hint(
            "A port of an Oracle listener has either TLS or none. The one with TLS is often 2484.",
        )
    })
}

fn connect_request(data: &str, flags: u8, framing: Framing, urgent: bool) -> Vec<u8> {
    const DONT_CARE: u16 = 1;
    const CHARACTERISTICS: u16 = 0x4f98;
    /// No encryption of Oracle's own, and a new beginning of TLS is fine.
    const SECURITY: u8 = 0x80 | 0x04;
    /// Where the connect data begins in the packet.
    const DATA_OFFSET: u16 = 74;
    let short = PACKET_SIZE as u16;
    let mut body = Writer::default();
    body.u16(PROTOCOL_NEWEST)
        .u16(PROTOCOL_OLDEST)
        .u16(if urgent {
            DONT_CARE | URGENT
        } else {
            DONT_CARE
        })
        .u16(short)
        .u16(short)
        .u16(CHARACTERISTICS)
        .u16(0)
        .u16(1)
        .u16(data.len() as u16)
        .u16(DATA_OFFSET)
        .u32(0)
        .raw(&[SECURITY, SECURITY])
        .zeros(24)
        .u32(PACKET_SIZE)
        .u32(PACKET_SIZE)
        .u32(0)
        .u32(if urgent { FLAG_CHECK_URGENT } else { 0 });
    let separate = data.len() > MOST_CONNECT_DATA;
    if !separate {
        body.raw(data.as_bytes());
    }
    let mut request = Vec::new();
    write_packets(&mut request, framing, CONNECT, flags, &body.bytes);
    if separate {
        write_packets(&mut request, framing, DATA, 0, data.as_bytes());
    }
    request
}

fn accept(
    socket: Socket,
    input: BytesMut,
    body: &[u8],
    encrypted: bool,
) -> Result<Accepted, Error> {
    let unreadable = |_| {
        Error::new(
            ErrorKind::Unreachable,
            "the listener let us in with a message that can't be read",
        )
    };
    let mut reader = Reader::new(body);
    let protocol = reader.u16().map_err(unreadable)?;
    if protocol < PROTOCOL_12 {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "this server is older than Oracle 12.1, and Querent doesn't speak its protocol",
        ));
    }
    let options = reader.u16().map_err(unreadable)?;
    reader.skip(10).map_err(unreadable)?;
    if reader.u8().map_err(unreadable)? & FLAG_OWN_ENCRYPTION != 0 {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "the server demands Oracle's own encryption (`sqlnet.encryption_server = required`), \
             which Querent doesn't have",
        )
        .hint("Connect to a port with TLS, or ask for `sqlnet.encryption_server = requested`."));
    }
    reader.skip(9).map_err(unreadable)?;
    let packet_size = reader.u32().map_err(unreadable)?;
    let mut answers = 0;
    if protocol >= PROTOCOL_18 {
        reader.skip(5).map_err(unreadable)?;
        answers = reader.u32().map_err(unreadable)?;
    }
    let urgent = match &socket {
        // An older server doesn't check whether such a byte arrives, and one that doesn't would
        // block the connection just when somebody wants to cancel.
        Socket::Plain(stream) if options & URGENT != 0 && answers & FLAG_CHECK_URGENT != 0 => {
            // Without a second descriptor, markers have to do.
            stream.as_fd().try_clone_to_owned().ok().map(Urgent)
        }
        _ => None,
    };
    Ok(Accepted {
        urgent,
        stream: socket.boxed(),
        input,
        encrypted,
        packet_size: packet_size.clamp(512, 2 * 1024 * 1024) as usize,
        marks_end: protocol >= PROTOCOL_NEWEST && answers & FLAG_MARKS_END != 0,
    })
}

/// Explains why the listener doesn't let us through.
fn refusal(body: &[u8], address: SocketAddr, target: &Target<'_>) -> Error {
    let text = String::from_utf8_lossy(body.get(4..).unwrap_or_default());
    let number: u32 = text
        .split_once("(ERR=")
        .and_then(|(_, rest)| rest.split(')').next())
        .and_then(|number| number.trim().parse().ok())
        .unwrap_or(0);
    let (kind, message, hint) = match (number, target) {
        (12514 | 12505, Target::Service(name)) => (
            ErrorKind::NoDatabase,
            format!("the listener at {address} knows no service `{name}`"),
            Some(
                "`lsnrctl services` on the server lists them, or `select name from v$services` \
                 in the database. If it is the SID of the database, leave `database` empty and \
                 set `sid` in `options`. A database that has just started takes up to a minute \
                 to announce its services.",
            ),
        ),
        (12514 | 12505, Target::Sid(name)) => (
            ErrorKind::NoDatabase,
            format!("the listener at {address} knows no SID `{name}`"),
            Some(
                "`lsnrctl status` on the server lists them. If it is the name of a service, \
                 remove `sid` from `options` and set `database`.",
            ),
        ),
        (12521, _) => (
            ErrorKind::NoDatabase,
            format!("the listener at {address} doesn't know this instance"),
            None,
        ),
        (12516 | 12518 | 12519 | 12520, _) => (
            ErrorKind::Unreachable,
            "the database has no room for another connection right now".to_owned(),
            None,
        ),
        (12526..=12528, _) => (
            ErrorKind::Unreachable,
            "the database takes no connections at the moment. It is starting or stopping, or \
             only open for administrators"
                .to_owned(),
            None,
        ),
        (12529, _) => (
            ErrorKind::Unreachable,
            "the listener doesn't let this address in".to_owned(),
            None,
        ),
        (0, _) => (
            ErrorKind::Unreachable,
            format!("the listener at {address} refused the connection without a reason"),
            None,
        ),
        _ => (
            ErrorKind::Unreachable,
            format!("the listener at {address} refused the connection"),
            None,
        ),
    };
    let mut error = Error::new(kind, message);
    error.hint = hint.map(str::to_owned);
    if number > 0 {
        error.code = Some(format!("ORA-{number:05}"));
    }
    error
}

/// Agrees on the protocol. Tells the time zone of the database.
async fn greet(wire: &mut Wire, marks_end: bool) -> Result<i32, Error> {
    wire.send(&capabilities::hello()).await?;
    let server = wire.message(capabilities::read_hello).await?;
    wire.end_answer();
    let fields = capabilities::agree(&server);

    wire.send(&capabilities::types(fields, marks_end)).await?;
    let database_zone = wire.message(capabilities::read_types).await?;
    wire.end_answer();
    wire.fields = fields;
    wire.charset = server.charset;
    wire.marks_end = marks_end;
    Ok(database_zone)
}

/// Signs in. Tells the version of the server.
async fn enter(
    wire: &mut Wire,
    login: &Login<'_>,
    zone: &str,
    notices: &mut Vec<Notice>,
) -> Result<[u32; 5], Error> {
    let fields = wire.fields;
    let first = exchange(wire, &login::phase_one(fields, login), notices).await?;
    let (request, key) = login::phase_two(fields, login, &first, zone)?;
    let second = exchange(wire, &request, notices).await?;
    if !key.is_server(&second) {
        return Err(Error::new(
            ErrorKind::Unreachable,
            "the server could not prove that it knows the password, so it may be somebody else's",
        ));
    }
    wire.trust();
    Ok(second.version())
}

async fn exchange(
    wire: &mut Wire,
    request: &[u8],
    notices: &mut Vec<Notice>,
) -> Result<login::Answer, Error> {
    wire.send(request).await?;
    let mut answer = Answer {
        signing_in: true,
        ..Answer::default()
    };
    let mut values = login::Answer::default();
    loop {
        match answer.next(wire).await? {
            Message::Login(new) => values = new,
            Message::Warning(text) if notices.len() < MOST_NOTICES => {
                notices.push(notice("WARNING", text))
            }
            Message::Done(done) => {
                wire.end_answer();
                return match done.error {
                    Some(error) => Err(of_login(&error)),
                    None => Ok(values),
                };
            }
            _ => {}
        }
    }
}

/// The difference between the clock of this computer and UTC, as `sqlplus` takes it.
fn local_zone() -> String {
    // SAFETY: both are plain numbers, for which zero is a value.
    let (mut now, mut parts): (libc::time_t, libc::tm) = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid, and `localtime_r` keeps none of them.
    let known = unsafe {
        libc::time(&raw mut now);
        !libc::localtime_r(&raw const now, &raw mut parts).is_null()
    };
    let minutes = if known { parts.tm_gmtoff / 60 } else { 0 };
    let sign = if minutes < 0 { '-' } else { '+' };
    format!("{sign}{:02}:{:02}", minutes.abs() / 60, minutes.abs() % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_of_a_redirect_is_read() {
        let text = "(ADDRESS=(PROTOCOL=tcp)(HOST=db2.example.com)(port = 1522))";
        assert_eq!(redirected(text), Some(("db2.example.com".to_owned(), 1522)));
        assert_eq!(redirected("(ADDRESS=(HOST=x))"), None);
        assert_eq!(redirected(""), None);
    }

    #[test]
    fn a_name_can_not_add_to_the_connect_data() {
        for name in ["", "a)(SID=b", "a b", "a\"", "a\0"] {
            assert_eq!(writable(name).unwrap_err().kind, ErrorKind::Profile);
        }
        assert!(writable("sales.example.com").is_ok());
        assert!(writable("C##X_$1").is_err());
        assert!(writable("fe80::1").is_ok());
    }
}
