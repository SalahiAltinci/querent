//! From a profile to a signed-in connection: finding the server, agreeing on TLS, the password,
//! and the second connection that a request to cancel needs.

use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use querent_core::{Cancel, DatabaseKind, Error, ErrorKind, Profile, Purpose, Secret, TlsMode};
use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY, SHA256, digest};
use rustls::pki_types::ServerName;
use tokio::{
    net::{TcpStream, UnixStream, lookup_host},
    sync::watch,
    time::{Instant, timeout, timeout_at},
};
use tokio_rustls::TlsConnector;

use crate::{
    error::server_error,
    wire::{Io, QUERY, Reader, Wire},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the answer to `kill` may take, once the server may have it.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

const LONG_PASSWORD: u32 = 1;
const LONG_FLAG: u32 = 4;
const CONNECT_WITH_DB: u32 = 8;
const PROTOCOL_41: u32 = 0x200;
const SSL: u32 = 0x800;
const TRANSACTIONS: u32 = 0x2000;
const SECURE_CONNECTION: u32 = 0x8000;
/// For `call`, which answers with more than one result. Not the flag next to it, which would
/// allow several statements in one text, and not the one for files of this computer.
const MULTI_RESULTS: u32 = 0x2_0000;
const PLUGIN_AUTH: u32 = 0x8_0000;
const CONNECT_ATTRS: u32 = 0x10_0000;
const LENENC_AUTH: u32 = 0x20_0000;
const DEPRECATE_EOF: u32 = 0x100_0000;
/// MariaDB says so in place of `LONG_PASSWORD`, and then has capabilities of its own.
/// With this one, the description of a column says what type it is meant to be.
const EXTENDED_METADATA: u32 = 8;
/// The server then says when an answer comes with a change of the session.
const SESSION_TRACK: u32 = 0x80_0000;

/// `utf8mb4_general_ci`, which MySQL and MariaDB both have.
const UTF8MB4: u8 = 45;
const MAX_PACKET: u32 = 1 << 30;

const NATIVE: &str = "mysql_native_password";
const CACHING: &str = "caching_sha2_password";

#[derive(Debug, Clone)]
enum Address {
    Tcp(SocketAddr),
    Unix(PathBuf),
    /// Through a tunnel that somebody else has made, which arrives at a Unix socket. Unlike a
    /// local one, it is an open network: whoever runs the SSH server can read along.
    Tunnel {
        socket: PathBuf,
        /// Of the profile. The machine at the end of the tunnel looks them up.
        host: String,
        port: u16,
    },
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp(address) => address.fmt(f),
            Self::Unix(path) => path.display().fmt(f),
            Self::Tunnel { host, port, .. } => write!(f, "{host}:{port} through SSH"),
        }
    }
}

/// `name` is what the certificate is checked against. It stays the host of the profile, also
/// when the address is another one.
#[derive(Clone)]
struct Tls {
    connector: TlsConnector,
    host: String,
    name: ServerName<'static>,
}

/// Whom to sign in as. User and password always come from the same place.
#[derive(Clone)]
struct Login {
    user: String,
    password: Option<Secret>,
    database: Option<String>,
}

/// Reaches the server a second time to stop what the first connection is running.
pub struct Canceler {
    address: Address,
    tls: Option<Tls>,
    mode: TlsMode,
    login: Login,
    connection_id: u32,
    unencrypted: bool,
    /// Set by every request. A statement that is interrupted can end as if nothing happened,
    /// such as `select sleep(10)`, so the driver has to know.
    pub asked: AtomicBool,
    /// How many requests are on their way. They go on when whoever made them stops waiting.
    pending: watch::Sender<usize>,
    /// The server has a request and hasn't answered it, so it may still act on it.
    unanswered: Arc<AtomicBool>,
}

#[cfg(test)]
impl Canceler {
    /// Of a connection that was never made.
    pub fn unencrypted_at(address: &str) -> Self {
        Self {
            address: Address::Tcp(address.parse().unwrap()),
            tls: None,
            mode: TlsMode::Prefer,
            login: Login {
                user: "test".to_owned(),
                password: None,
                database: None,
            },
            connection_id: 0,
            unencrypted: true,
            asked: AtomicBool::new(false),
            pending: watch::Sender::new(0),
            unanswered: Arc::default(),
        }
    }
}

/// Counts as on its way until it is dropped.
struct Flight(watch::Sender<usize>);

impl Drop for Flight {
    fn drop(&mut self) {
        self.0.send_modify(|pending| *pending -= 1);
    }
}

impl Canceler {
    pub fn user(&self) -> &str {
        &self.login.user
    }

    pub fn database(&self) -> Option<&str> {
        self.login.database.as_deref()
    }

    /// Which way goes over a network without TLS, if one does.
    pub fn open_without_tls(&self) -> Option<&'static str> {
        let (is_near, way) = match &self.address {
            Address::Tcp(address) => (address.ip().is_loopback(), "this connection"),
            Address::Unix(_) => return None,
            // Seen from the end of the tunnel.
            Address::Tunnel { host, .. } => (
                host == "localhost"
                    || host
                        .parse::<IpAddr>()
                        .is_ok_and(|address| address.to_canonical().is_loopback()),
                "the way from the SSH server to the database",
            ),
        };
        (self.unencrypted && !is_near).then_some(way)
    }

    /// Returns when the server has marked the statement, which it forgets when the next command
    /// comes. So a request can't stop a later statement, as long as no command goes out while a
    /// request is on its way, see `settle`.
    pub async fn kill_query(&self) -> Result<(), Error> {
        self.pending.send_modify(|pending| *pending += 1);
        let flight = Flight(self.pending.clone());
        let login = Login {
            database: None,
            ..self.login.clone()
        };
        let (address, tls, mode) = (self.address.clone(), self.tls.clone(), self.mode);
        // The number comes from the server, so it can't be anything but a number.
        let kill = format!("kill query {}", self.connection_id);
        let unanswered = Arc::clone(&self.unanswered);
        let request = tokio::spawn(async move {
            let _flight = flight;
            // Nothing has been asked of the server until this has ended.
            let signed_in = timeout(
                CANCEL_TIMEOUT,
                sign_in(&address, tls.as_ref(), mode, &login),
            )
            .await;
            let (mut wire, _) = signed_in.unwrap_or_else(|_| Err(too_slow(CANCEL_TIMEOUT)))?;
            let answer = timeout(ANSWER_TIMEOUT, wire.simple(QUERY, kill.as_bytes())).await;
            let done = match answer {
                Ok(done) if !wire.lost => done,
                _ => {
                    unanswered.store(true, Ordering::SeqCst);
                    Err(too_slow(ANSWER_TIMEOUT))
                }
            };
            // Saying goodbye must not keep the session waiting.
            tokio::spawn(async move { timeout(CANCEL_TIMEOUT, wire.close()).await });
            done.map(drop)
        });
        request
            .await
            .unwrap_or_else(|_| Err(Error::new(ErrorKind::Internal, "cancelling failed")))
    }

    /// Waits until no request is on its way. False if one of them may still reach a later
    /// command, so that the connection must not be used any more.
    pub async fn settle(&self) -> bool {
        // The sender is here, so it can't be gone.
        let _ = self
            .pending
            .subscribe()
            .wait_for(|&pending| pending == 0)
            .await;
        !self.unanswered.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Cancel for Canceler {
    async fn cancel(&self) -> Result<(), Error> {
        self.asked.store(true, Ordering::SeqCst);
        self.kill_query().await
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
        .or(DatabaseKind::Mysql.default_port())
        .unwrap_or_default();
    let addresses = match &profile.tunnel_socket {
        Some(socket) => vec![Address::Tunnel {
            socket: socket.clone(),
            host: host.to_owned(),
            port,
        }],
        None => addresses(host, port).await?,
    };
    // A Unix socket needs no encryption.
    let tls = match addresses.first() {
        Some(Address::Tcp(_) | Address::Tunnel { .. }) if profile.tls != TlsMode::Disable => {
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
            Ok((wire, encrypted)) => {
                let canceler = Canceler {
                    address: address.clone(),
                    tls: tls.clone(),
                    mode: profile.tls,
                    login,
                    connection_id: wire.connection_id,
                    unencrypted: !encrypted,
                    asked: AtomicBool::new(false),
                    pending: watch::Sender::new(0),
                    unanswered: Arc::default(),
                };
                return Ok((wire, canceler));
            }
            Err(error) => return Err(error),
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

fn login(profile: &Profile, purpose: Purpose) -> Result<Login, Error> {
    // To connect directly would send the password somewhere else.
    if profile.ssh.is_some() && profile.tunnel_socket.is_none() {
        return Err(Error::new(
            ErrorKind::Internal,
            "the connection needs an SSH tunnel, and nobody has made one",
        ));
    }
    if let Some(option) = profile.options.keys().next() {
        return Err(wrong_profile(format!(
            "connections to MySQL have no option `{option}`"
        )));
    }
    let (user, password) = match (&profile.agent_login, purpose) {
        (Some(login), Purpose::Agent) => (Some(&login.user), login.password.as_ref()),
        _ => (profile.user.as_ref(), profile.password.as_ref()),
    };
    let user = user.ok_or_else(|| wrong_profile("the connection has no `user`"))?;
    let database = profile.database.clone();
    let nul = |text: &str| text.contains('\0');
    if nul(user) || database.as_deref().is_some_and(nul) {
        return Err(wrong_profile("a name can't contain a zero byte"));
    }
    Ok(Login {
        user: user.clone(),
        password: password.cloned(),
        database,
    })
}

async fn addresses(host: &str, port: u16) -> Result<Vec<Address>, Error> {
    if host.starts_with('/') {
        return Ok(vec![Address::Unix(PathBuf::from(host))]);
    }
    let found = lookup_host((host, port)).await.map_err(|error| {
        Error::new(
            ErrorKind::Unreachable,
            format!("{host} can't be found: {error}"),
        )
    })?;
    Ok(found.map(Address::Tcp).collect())
}

async fn prepare_tls(host: &str, profile: &Profile) -> Result<Tls, Error> {
    let name = ServerName::try_from(host.to_owned()).map_err(|_| {
        wrong_profile(format!(
            "{host} is not a name that a certificate can be made out to"
        ))
    })?;
    let (mode, ca_file) = (profile.tls, profile.ca_file.clone());
    // It reads files.
    let connector =
        tokio::task::spawn_blocking(move || querent_tls::connector(mode, ca_file.as_deref()))
            .await
            .map_err(|_| Error::new(ErrorKind::Internal, "preparing TLS failed"))??;
    Ok(Tls {
        connector,
        host: host.to_owned(),
        name,
    })
}

/// What the server says before anything else.
struct Greeting {
    capabilities: u32,
    nonce: Vec<u8>,
    plugin: String,
    /// MariaDB can tell the names of types such as `uuid`.
    extended: bool,
}

fn greeting(wire: &mut Wire, packet: &[u8]) -> Result<Greeting, Error> {
    if packet.first() == Some(&0xff) {
        // Such as "too many connections", or a host that isn't allowed.
        return Err(server_error(packet));
    }
    let parsed = (|| {
        let mut reader = Reader::new(packet);
        if reader.u8()? != 10 {
            return None;
        }
        let version = String::from_utf8_lossy(reader.text()?).into_owned();
        let connection_id = reader.u32()?;
        let mut nonce = reader.bytes(8)?.to_vec();
        reader.u8()?;
        let low = u32::from(reader.u16()?);
        reader.u8()?;
        reader.u16()?;
        let capabilities = low | u32::from(reader.u16()?) << 16;
        let length = usize::from(reader.u8()?);
        reader.bytes(6)?;
        let mariadb = reader.u32()?;
        let extended = capabilities & LONG_PASSWORD == 0 && mariadb & EXTENDED_METADATA != 0;
        let second = reader.bytes(length.saturating_sub(8).max(13))?;
        nonce.extend_from_slice(second.strip_suffix(&[0]).unwrap_or(second));
        let plugin = reader.rest();
        let plugin = plugin.split(|&b| b == 0).next().unwrap_or_default();
        let plugin = String::from_utf8_lossy(plugin).into_owned();
        Some((
            version,
            connection_id,
            capabilities,
            nonce,
            plugin,
            extended,
        ))
    })();
    let Some((version, connection_id, capabilities, nonce, plugin, extended)) = parsed else {
        return Err(Error::new(
            ErrorKind::Unreachable,
            "what answers here doesn't speak the protocol of MySQL",
        ));
    };
    wire.mariadb = version.contains("MariaDB");
    // MariaDB puts `5.5.5-` in front for clients that only know old versions.
    let version = version.strip_prefix("5.5.5-").unwrap_or(&version);
    wire.version = version.split('-').next().unwrap_or_default().to_owned();
    wire.connection_id = connection_id;
    let needed = PROTOCOL_41 | SECURE_CONNECTION | PLUGIN_AUTH | DEPRECATE_EOF;
    if capabilities & needed != needed {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "this server is too old: Querent needs MySQL 8 or MariaDB 10.4 or later",
        ));
    }
    Ok(Greeting {
        capabilities,
        nonce,
        plugin,
        extended,
    })
}

async fn open(address: &Address) -> Result<Box<dyn Io>, Error> {
    let failed = |error: std::io::Error| {
        Error::new(
            ErrorKind::Unreachable,
            format!("no connection to {address}: {error}"),
        )
    };
    Ok(match address {
        Address::Tcp(address) => {
            let stream = TcpStream::connect(address).await.map_err(failed)?;
            // Otherwise a short command can wait for the answer to the one before.
            stream.set_nodelay(true).map_err(failed)?;
            querent_tls::keep_alive(&stream).map_err(failed)?;
            Box::new(stream)
        }
        Address::Unix(path) => Box::new(UnixStream::connect(path).await.map_err(failed)?),
        Address::Tunnel { socket, .. } => {
            Box::new(UnixStream::connect(socket).await.map_err(failed)?)
        }
    })
}

/// Connects, encrypts, signs in and sets the character set.
async fn sign_in(
    address: &Address,
    tls: Option<&Tls>,
    mode: TlsMode,
    login: &Login,
) -> Result<(Wire, bool), Error> {
    let mut wire = Wire::new(open(address).await?);
    let packet = wire.read().await.map_err(unreachable)?;
    let greeting = greeting(&mut wire, &packet)?;
    let mut capabilities = LONG_PASSWORD
        | LONG_FLAG
        | PROTOCOL_41
        | TRANSACTIONS
        | SECURE_CONNECTION
        | MULTI_RESULTS
        | PLUGIN_AUTH
        | DEPRECATE_EOF
        | greeting.capabilities & (CONNECT_ATTRS | LENENC_AUTH | SESSION_TRACK);
    if login.database.is_some() {
        capabilities |= CONNECT_WITH_DB;
    }
    wire.extended = greeting.extended;
    if greeting.extended {
        capabilities &= !LONG_PASSWORD;
    }
    let extended = if greeting.extended {
        EXTENDED_METADATA
    } else {
        0
    };

    let mut encrypted = false;
    let mut safe = matches!(address, Address::Unix(_));
    if let Some(tls) = tls {
        if greeting.capabilities & SSL != 0 {
            capabilities |= SSL;
            wire.write(&header(capabilities, extended)).await?;
            let sequence = wire.sequence();
            let (mariadb, version, id) = (wire.mariadb, wire.version.clone(), wire.connection_id);
            let extends = wire.extended;
            let stream = tls
                .connector
                .connect(tls.name.clone(), wire.into_stream())
                .await
                .map_err(|error| querent_tls::handshake_error(&error, &tls.host))?;
            wire = Wire::new(Box::new(stream));
            (wire.mariadb, wire.version, wire.connection_id) = (mariadb, version, id);
            wire.extended = extends;
            wire.set_sequence(sequence);
            safe = true;
            encrypted = true;
        } else if mode != TlsMode::Prefer {
            return Err(Error::new(
                ErrorKind::Tls,
                format!("{} doesn't offer TLS", tls.host),
            ));
        }
    }

    let mut plugin = greeting.plugin;
    if plugin != NATIVE && plugin != CACHING {
        // The server asks for the right one when this one isn't it.
        plugin = NATIVE.to_owned();
    }
    let password = login.password.as_ref().map_or("", Secret::expose);
    let mut response = header(capabilities, extended);
    response.extend_from_slice(login.user.as_bytes());
    response.push(0);
    let proof = proof(&plugin, password, &greeting.nonce);
    response.push(proof.len() as u8);
    response.extend_from_slice(&proof);
    if let Some(database) = &login.database {
        response.extend_from_slice(database.as_bytes());
        response.push(0);
    }
    response.extend_from_slice(plugin.as_bytes());
    response.push(0);
    if capabilities & CONNECT_ATTRS != 0 {
        let attribute = b"\x0cprogram_name\x07querent";
        response.push(attribute.len() as u8);
        response.extend_from_slice(attribute);
    }
    wire.write(&response).await?;
    authenticate(&mut wire, password, plugin, safe).await?;
    wire.signed_in();
    // The server converts all texts to this, whatever the tables use.
    wire.execute("set names utf8mb4").await?;
    Ok((wire, encrypted))
}

/// Nothing was signed in yet, so a broken connection means that the server isn't there.
fn unreachable(mut error: Error) -> Error {
    error.kind = ErrorKind::Unreachable;
    error
}

/// The beginning of the answer to the greeting, which is also the request for TLS.
fn header(capabilities: u32, mariadb: u32) -> Vec<u8> {
    let mut header = Vec::new();
    header.extend_from_slice(&capabilities.to_le_bytes());
    header.extend_from_slice(&MAX_PACKET.to_le_bytes());
    header.push(UTF8MB4);
    header.extend_from_slice(&[0; 19]);
    header.extend_from_slice(&mariadb.to_le_bytes());
    header
}

fn refused(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Authentication, message)
}

async fn authenticate(
    wire: &mut Wire,
    password: &str,
    mut plugin: String,
    safe: bool,
) -> Result<(), Error> {
    let mut switched = false;
    loop {
        let packet = wire.read().await?;
        match packet.first() {
            Some(0x00) => {
                wire.ok(&packet)?;
                return Ok(());
            }
            Some(0xff) => return Err(server_error(&packet)),
            // Another way to sign in, once.
            Some(0xfe) if !switched => {
                switched = true;
                let mut reader = Reader::new(&packet[1..]);
                let name = reader.text().ok_or_else(|| wire.garbage())?;
                plugin = String::from_utf8_lossy(name).into_owned();
                if plugin != NATIVE && plugin != CACHING {
                    // The password itself never goes where the server merely asks for it.
                    return Err(refused(format!(
                        "this user signs in with `{plugin}`, which Querent doesn't know. It \
                         knows `{CACHING}` and `{NATIVE}`"
                    )));
                }
                let data = reader.rest();
                let nonce = data.strip_suffix(&[0]).unwrap_or(data);
                let proof = proof(&plugin, password, nonce);
                wire.write(&proof).await?;
            }
            Some(0x01) if plugin == CACHING => match packet.get(1) {
                // The server remembers the password, and an OK follows.
                Some(3) => {}
                // It doesn't, and wants to have it. The other way is to ask for the server's
                // key and to encrypt with that, but whoever is in between could send theirs.
                Some(4) if safe => {
                    let mut clear = password.as_bytes().to_vec();
                    clear.push(0);
                    let sent = wire.write(&clear).await;
                    clear.fill(0);
                    sent?;
                }
                Some(4) => {
                    return Err(Error::new(
                        ErrorKind::Tls,
                        "this server wants the password itself, which Querent only sends over \
                         TLS or a Unix socket",
                    )
                    .hint("Use `tls = \"prefer\"` or stricter, or turn on TLS in the server."));
                }
                _ => return Err(wire.garbage()),
            },
            _ => return Err(wire.garbage()),
        }
    }
}

/// What proves that the password is known, without sending it.
fn proof(plugin: &str, password: &str, nonce: &[u8]) -> Vec<u8> {
    if password.is_empty() {
        return Vec::new();
    }
    let algorithm = if plugin == CACHING {
        &SHA256
    } else {
        &SHA1_FOR_LEGACY_USE_ONLY
    };
    let once = digest(algorithm, password.as_bytes());
    let twice = digest(algorithm, once.as_ref());
    let mut context = Context::new(algorithm);
    if plugin == CACHING {
        context.update(twice.as_ref());
        context.update(nonce);
    } else {
        context.update(nonce);
        context.update(twice.as_ref());
    }
    let mask = context.finish();
    once.as_ref()
        .iter()
        .zip(mask.as_ref())
        .map(|(a, b)| a ^ b)
        .collect()
}

#[cfg(test)]
mod tests {
    use querent_core::SshTunnel;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, UnixListener},
    };

    use super::*;

    /// What a server says first, with everything that the driver needs, and `more`.
    fn first_words_of_a_server(more: u32, plugin: &str) -> Vec<u8> {
        let mut greeting = vec![10];
        greeting.extend_from_slice(b"8.4.0\0\x01\0\0\x0012345678\0");
        let capabilities = PROTOCOL_41 | SECURE_CONNECTION | PLUGIN_AUTH | DEPRECATE_EOF | more;
        let [a, b, c, d] = capabilities.to_le_bytes();
        greeting.extend_from_slice(&[a, b, UTF8MB4, 2, 0, c, d, 21]);
        greeting.extend_from_slice(&[0; 10]);
        greeting.extend_from_slice(b"123456789012\0");
        greeting.extend_from_slice(plugin.as_bytes());
        greeting.push(0);
        greeting
    }

    /// A profile that leads through a tunnel, and what arrives at its far end: the driver's
    /// packets, up to the first that `answers` has nothing for.
    fn tunnel(
        tls: TlsMode,
        greeting: Vec<u8>,
        answers: Vec<Vec<u8>>,
    ) -> (Profile, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
        static NUMBER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let number = NUMBER.fetch_add(1, Ordering::SeqCst);
        let socket = PathBuf::from(format!("/tmp/q-my-{}-{number}", std::process::id()));
        let listener = UnixListener::bind(&socket).unwrap();
        let profile = Profile {
            host: Some("database.internal".to_owned()),
            user: Some("test".to_owned()),
            password: Some(Secret::new("not-for-the-wire".to_owned())),
            tls,
            ssh: Some(SshTunnel {
                host: "gate.internal".to_owned(),
                port: None,
                user: None,
            }),
            tunnel_socket: Some(socket.clone()),
            ..Profile::new(DatabaseKind::Mysql)
        };
        let server = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            std::fs::remove_file(socket).unwrap();
            let mut arrived = Vec::new();
            let mut answers = answers.into_iter();
            let mut send = Some(greeting);
            let mut number = 0;
            while let Some(packet) = send {
                let header = [packet.len() as u8, 0, 0, number];
                client.write_all(&header).await.unwrap();
                client.write_all(&packet).await.unwrap();
                let mut header = [0; 4];
                if client.read_exact(&mut header).await.is_err() {
                    break;
                }
                number = header[3] + 1;
                let mut packet = vec![0; usize::from(header[0])];
                client.read_exact(&mut packet).await.unwrap();
                arrived.push(packet);
                send = answers.next();
            }
            arrived
        });
        (profile, server)
    }

    #[tokio::test]
    async fn a_password_never_leaves_in_clear_text_through_a_tunnel_without_tls() {
        for mode in [TlsMode::Disable, TlsMode::Prefer] {
            let greeting = first_words_of_a_server(0, CACHING);
            // "I don't know this password, send it to me."
            let (profile, server) = tunnel(mode, greeting, vec![vec![1, 4]]);
            let Err(error) = connect(&profile, Purpose::User).await else {
                panic!("the driver went on");
            };
            assert_eq!(error.kind, ErrorKind::Tls, "{error:?}");
            let arrived = server.await.unwrap().concat();
            assert!(
                !arrived.windows(16).any(|w| w == b"not-for-the-wire"),
                "{mode:?}"
            );
        }
    }

    #[tokio::test]
    async fn prefer_uses_tls_through_a_tunnel() {
        let greeting = first_words_of_a_server(SSL, CACHING);
        let (profile, server) = tunnel(TlsMode::Prefer, greeting, Vec::new());
        // The server hangs up in place of the handshake.
        assert!(connect(&profile, Purpose::User).await.is_err());
        let arrived = server.await.unwrap();
        // The request for TLS, which says nothing about the user.
        assert_eq!(arrived[0].len(), 32);
        assert_ne!(
            u32::from_le_bytes(arrived[0][..4].try_into().unwrap()) & SSL,
            0
        );
    }

    #[tokio::test]
    async fn a_tunnel_without_tls_is_named_unless_the_database_is_behind_it() {
        for (host, is_open) in [
            ("database.internal", true),
            ("localhost", false),
            ("127.0.0.1", false),
        ] {
            let mut canceler = Canceler::unencrypted_at("127.0.0.1:1");
            canceler.address = Address::Tunnel {
                socket: PathBuf::from("/nowhere"),
                host: host.to_owned(),
                port: 3306,
            };
            assert_eq!(canceler.open_without_tls().is_some(), is_open, "{host}");
        }
    }

    #[tokio::test]
    async fn a_profile_with_ssh_and_no_tunnel_connects_nowhere() {
        let (mut profile, _) = tunnel(TlsMode::Prefer, Vec::new(), Vec::new());
        // Nobody comes, so the far end can't remove its socket itself.
        if let Some(socket) = profile.tunnel_socket.take() {
            std::fs::remove_file(socket).unwrap();
        }
        let Err(error) = connect(&profile, Purpose::User).await else {
            panic!("the driver went on");
        };
        assert_eq!(error.kind, ErrorKind::Internal, "{error:?}");
    }

    #[tokio::test]
    async fn require_does_not_go_on_with_a_server_without_tls() {
        // What a server says first, with everything that the driver needs, except TLS.
        let mut greeting = vec![10];
        greeting.extend_from_slice(b"8.4.0\0\x01\0\0\x0012345678\0");
        let capabilities = PROTOCOL_41 | SECURE_CONNECTION | PLUGIN_AUTH | DEPRECATE_EOF;
        let [a, b, c, d] = capabilities.to_le_bytes();
        greeting.extend_from_slice(&[a, b, UTF8MB4, 2, 0, c, d, 21]);
        greeting.extend_from_slice(&[0; 10]);
        greeting.extend_from_slice(b"123456789012\0mysql_native_password\0");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let header = [greeting.len() as u8, 0, 0, 0];
            client.write_all(&header).await.unwrap();
            client.write_all(&greeting).await.unwrap();
            // Kept open, so that a driver that goes on doesn't fail for another reason.
            let _ = tokio::io::copy(&mut client, &mut tokio::io::sink()).await;
        });
        let profile = Profile {
            host: Some("127.0.0.1".to_owned()),
            port: Some(port),
            user: Some("test".to_owned()),
            tls: TlsMode::Require,
            ..Profile::new(DatabaseKind::Mysql)
        };
        let result = timeout(Duration::from_secs(12), connect(&profile, Purpose::User)).await;
        let Ok(Err(error)) = result else {
            panic!("the driver went on");
        };
        assert_eq!(error.kind, ErrorKind::Tls, "{error:?}");
    }
}
