//! Signing in: what goes wrong and how it is named, TLS, and a server that asks for more than
//! it should. The last is a small version of a test with a hostile server: it listens on this
//! computer only and reads a few short packets.

#![allow(clippy::unwrap_used, reason = "a test")]

mod common;

use std::{io::Write, process::Command, time::Duration};

use common::*;
use querent_core::{
    ErrorKind, Login, Profile, Purpose, Secret, TlsMode,
    catalog::{ObjectKind, ObjectPath},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{Instant, timeout},
};

fn mariadb() -> bool {
    port() == 33079
}

fn with_password(password: &str) -> Profile {
    Profile {
        password: Some(Secret::new(password.to_owned())),
        ..profile()
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn failures_are_told_apart() {
    let error = refusal(&with_password("wrong"), Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Authentication, "{error:?}");
    assert!(!format!("{error:?}").contains("wrong"));

    let missing = Profile {
        database: Some("no_such_database".to_owned()),
        ..root()
    };
    let error = refusal(&missing, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::NoDatabase, "{error:?}");

    let closed = Profile {
        port: Some(1),
        ..profile()
    };
    assert_eq!(
        refusal(&closed, Purpose::User).await.kind,
        ErrorKind::Unreachable
    );

    let unknown = Profile {
        host: Some("querent.invalid".to_owned()),
        ..profile()
    };
    assert_eq!(
        refusal(&unknown, Purpose::User).await.kind,
        ErrorKind::Unreachable
    );

    let mut with_option = profile();
    with_option.options.insert("x".to_owned(), "1".to_owned());
    assert_eq!(
        refusal(&with_option, Purpose::User).await.kind,
        ErrorKind::Profile
    );
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_server_that_says_nothing_is_given_up() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = Profile {
        port: Some(listener.local_addr().unwrap().port()),
        ..profile()
    };
    let started = Instant::now();
    let error = refusal(&silent, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Unreachable, "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(40));
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_agent_signs_in_with_its_own_login_and_the_same_database() {
    in_database(async |_, database| {
        with_login(database, &[READ], async |login| {
            let profile = profile_in(database, &login);
            let mut agent = connect(&profile, Purpose::Agent).await;
            let who = value(
                &mut *agent,
                "select concat(current_user(), ' ', database())",
            )
            .await;
            assert_eq!(who, format!("{}@% {database}", login.user));
        })
        .await;
    })
    .await;
}

/// Where the server says whether the connection is encrypted.
async fn cipher(session: &mut dyn querent_core::Session) -> String {
    let (_, ran) = run(session, "show session status like 'Ssl_cipher'").await;
    ran.texts()[0][1].to_owned()
}

/// The certificate of the authority that the server has made for itself. Nothing for a server
/// that has none, which MariaDB doesn't keep in a file.
fn authority() -> Option<tempfile::NamedTempFile> {
    if mariadb() {
        return None;
    }
    let output = Command::new("docker")
        .args(["exec", "querent-mysql-1", "cat", "/var/lib/mysql/ca.pem"])
        .output()
        .expect("docker runs");
    assert!(output.status.success(), "{output:?}");
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&output.stdout).unwrap();
    Some(file)
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_modes_of_tls_mean_what_they_say() {
    for mode in [TlsMode::Prefer, TlsMode::Require] {
        let profile = Profile {
            tls: mode,
            ..root()
        };
        let mut session = connect(&profile, Purpose::User).await;
        // MariaDB without a certificate offers no TLS.
        if !mariadb() {
            assert_ne!(cipher(&mut *session).await, "", "{mode:?}");
        }
    }
    let plain = Profile {
        tls: TlsMode::Disable,
        ..root()
    };
    let mut session = connect(&plain, Purpose::User).await;
    assert_eq!(cipher(&mut *session).await, "");

    let Some(file) = authority() else { return };
    let trusting = |tls| Profile {
        tls,
        ca_file: Some(file.path().to_owned()),
        ..root()
    };
    let mut session = connect(&trusting(TlsMode::VerifyCa), Purpose::User).await;
    assert_ne!(cipher(&mut *session).await, "");
    // The certificate is made out to no host.
    let error = refusal(&trusting(TlsMode::VerifyFull), Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Tls, "{error:?}");
    // Nobody trusts this authority by itself.
    let strict = Profile {
        tls: TlsMode::VerifyCa,
        ..root()
    };
    assert_eq!(refusal(&strict, Purpose::User).await.kind, ErrorKind::Tls);
}

/// The server remembers a password for a while after it has been sent once. Until then it wants
/// to have it, which only goes over an encrypted connection.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_password_itself_never_goes_over_a_connection_without_tls() {
    if mariadb() {
        return;
    }
    in_database(async |_, database| {
        with_login(database, &[READ], async |login| {
            let plain = Profile {
                tls: TlsMode::Disable,
                user: Some(login.user.clone()),
                password: login.password.clone(),
                agent_login: None,
                ..profile_in(database, &login)
            };
            let error = refusal(&plain, Purpose::User).await;
            assert_eq!(error.kind, ErrorKind::Tls, "{error:?}");
            let encrypted = Profile {
                tls: TlsMode::Require,
                ..plain.clone()
            };
            connect(&encrypted, Purpose::User).await;
            let mut session = connect(&plain, Purpose::User).await;
            assert_eq!(cipher(&mut *session).await, "");
        })
        .await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_user_without_a_password_and_one_with_a_long_one_can_sign_in() {
    let name = unique_name();
    let long = "é'\"\\ pass".repeat(10);
    let mut admin = admin().await;
    for (user, password) in [(format!("{name}a"), ""), (format!("{name}b"), &*long)] {
        let quoted = password.replace('\\', "\\\\").replace('\'', "''");
        let create = format!("create user '{user}'@'%' identified by '{quoted}'");
        run(&mut *admin, &create).await;
        let login = Login {
            user: user.clone(),
            password: (!password.is_empty()).then(|| Secret::new(password.to_owned())),
        };
        let profile = Profile {
            database: None,
            user: Some(login.user),
            password: login.password,
            ..profile()
        };
        let result = timeout(Duration::from_secs(20), async {
            connect(&profile, Purpose::User).await;
        })
        .await;
        run(&mut *admin, &format!("drop user '{user}'@'%'")).await;
        result.unwrap();
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn load_data_local_is_refused_by_the_real_server() {
    in_database(async |s, database| {
        run(s, "create table t (line text)").await;
        let error = fail(s, "load data local infile '/etc/hosts' into table t").await;
        assert!(!s.is_lost(), "{error:?}");
        assert_eq!(value(s, "select count(*) from t").await, "0");
        let table = ObjectPath::new(ObjectKind::Relation, database, "t");
        assert!(s.definition(&table).await.is_ok());
    })
    .await;
}

// From here on the server is a pretended one.

async fn read(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut header = [0; 4];
    stream.read_exact(&mut header).await.ok()?;
    let length = u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize;
    assert!(length < 100_000);
    let mut packet = vec![0; length];
    stream.read_exact(&mut packet).await.ok()?;
    Some(packet)
}

async fn send(stream: &mut TcpStream, sequence: u8, packet: &[u8]) {
    let mut message = (packet.len() as u32).to_le_bytes()[..3].to_vec();
    message.push(sequence);
    message.extend_from_slice(packet);
    stream.write_all(&message).await.unwrap();
}

/// What a server says first, without TLS.
fn greeting() -> Vec<u8> {
    let mut packet = vec![10];
    packet.extend_from_slice(b"8.0.0\0");
    packet.extend_from_slice(&7u32.to_le_bytes());
    packet.extend_from_slice(b"12345678\0");
    // All that the driver needs, and the files that it must not offer.
    let capabilities: u32 = 0x8_0000 | 0x8000 | 0x200 | 0x100_0000 | 0x80 | 0x1_0000;
    packet.extend_from_slice(&(capabilities as u16).to_le_bytes());
    packet.push(45);
    packet.extend_from_slice(&[2, 0]);
    packet.extend_from_slice(&((capabilities >> 16) as u16).to_le_bytes());
    packet.push(21);
    packet.extend_from_slice(&[0; 10]);
    packet.extend_from_slice(b"123456789012\0");
    packet.extend_from_slice(b"mysql_native_password\0");
    packet
}

const OK: [u8; 7] = [0, 0, 0, 2, 0, 0, 0];

/// Greets a client, and gives what it has said it can do.
async fn pretend(listener: &TcpListener) -> (TcpStream, u32) {
    let (mut stream, _) = listener.accept().await.unwrap();
    send(&mut stream, 0, &greeting()).await;
    let response = read(&mut stream).await.unwrap();
    let flags = u32::from_le_bytes([response[0], response[1], response[2], response[3]]);
    (stream, flags)
}

#[tokio::test]
async fn a_server_that_asks_for_a_file_gets_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut stream, flags) = pretend(&listener).await;
        assert_eq!(flags & 0x80, 0, "files of this computer were offered");
        assert_eq!(flags & 0x1_0000, 0, "several statements were allowed");
        send(&mut stream, 2, &OK).await;
        read(&mut stream).await.unwrap();
        send(&mut stream, 1, &OK).await;
        let query = read(&mut stream).await.unwrap();
        assert_eq!(&query[1..], b"select 1");
        send(&mut stream, 1, b"\xfb/etc/hosts").await;
        let mut after = Vec::new();
        stream.read_to_end(&mut after).await.unwrap();
        after
    });
    let profile = Profile {
        port: Some(address),
        tls: TlsMode::Disable,
        ..profile()
    };
    let work = async {
        let mut session = connect(&profile, Purpose::User).await;
        let error = fail(&mut *session, "select 1").await;
        assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
        assert!(session.is_lost());
        drop(session);
        assert_eq!(server.await.unwrap(), Vec::<u8>::new());
    };
    timeout(Duration::from_secs(30), work).await.unwrap();
}

#[tokio::test]
async fn a_server_that_asks_for_the_password_itself_does_not_get_it() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut stream, _) = pretend(&listener).await;
        send(&mut stream, 2, b"\xfemysql_clear_password\0").await;
        let mut after = Vec::new();
        stream.read_to_end(&mut after).await.unwrap();
        after
    });
    let profile = Profile {
        port: Some(port),
        tls: TlsMode::Disable,
        ..profile()
    };
    let work = async {
        let error = refusal(&profile, Purpose::User).await;
        assert_eq!(error.kind, ErrorKind::Authentication, "{error:?}");
        assert_eq!(server.await.unwrap(), Vec::<u8>::new());
    };
    timeout(Duration::from_secs(30), work).await.unwrap();
}

/// Agents don't try again after `authentication`, which would count against a locked account.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_locked_account_and_one_with_too_many_connections_are_told_apart() {
    let user = unique_name();
    let mut admin = admin().await;
    let create = format!("create user '{user}'@'%' identified by 'only-a-test'");
    run(&mut *admin, &create).await;
    let profile = Profile {
        user: Some(user.clone()),
        password: Some(Secret::new("only-a-test".to_owned())),
        database: None,
        ..profile()
    };

    let limit = format!("alter user '{user}'@'%' with max_user_connections 1");
    run(&mut *admin, &limit).await;
    let first = connect(&profile, Purpose::User).await;
    let error = refusal(&profile, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Unreachable, "{error:?}");
    first.close().await;

    run(
        &mut *admin,
        &format!("alter user '{user}'@'%' account lock"),
    )
    .await;
    let error = refusal(&profile, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Authentication, "{error:?}");

    run(&mut *admin, &format!("drop user '{user}'@'%'")).await;
}
