//! Reaching the server, TLS, and signing in.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use std::{path::PathBuf, time::Duration};

use common::{Proxy, Tls, connect, fail, port, profile, refusal, run, unique_name, user, value};
use querent_core::{ErrorKind, Login, Profile, Purpose, Secret, SshTunnel, TlsMode};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream, UnixListener},
    time::{Instant, timeout},
};

const IS_ENCRYPTED: &str = "select ssl from pg_stat_ssl where pid = pg_backend_pid()";

/// Writes a certificate of the test server to a file.
async fn certificate(folder: &TempDir, name: &str) -> PathBuf {
    let mut session = user().await;
    let sql = format!("select pg_read_file('/tls/{name}')");
    let path = folder.path().join(name);
    std::fs::write(&path, value(&mut *session, &sql).await).unwrap();
    path
}

fn with_tls(host: &str, tls: TlsMode, ca_file: Option<PathBuf>) -> Profile {
    Profile {
        host: Some(host.to_owned()),
        tls,
        ca_file,
        ..profile()
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn each_reason_for_no_connection_has_its_own_kind() {
    let wrong_password = Profile {
        password: Some(Secret::new("wrong-hunter2".to_owned())),
        ..profile()
    };
    let error = refusal(&wrong_password, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Authentication);
    assert_eq!(error.code.as_deref(), Some("28P01"));
    assert!(!format!("{error:?}").contains("hunter2"));

    let no_password = Profile {
        password: None,
        ..profile()
    };
    let error = refusal(&no_password, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Profile);

    let no_database = Profile {
        database: Some("nowhere".to_owned()),
        ..profile()
    };
    let error = refusal(&no_database, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::NoDatabase);
    assert!(error.message.contains("nowhere"));

    let no_host = Profile {
        host: Some("nowhere.invalid".to_owned()),
        ..profile()
    };
    let error = refusal(&no_host, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Unreachable);

    // A port that was free a moment ago.
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = Profile {
        port: Some(free.local_addr().unwrap().port()),
        ..profile()
    };
    drop(free);
    let error = refusal(&closed, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Unreachable);
}

#[tokio::test]
async fn a_profile_that_cannot_work_is_refused_before_connecting() {
    let mut unknown = profile();
    unknown.options.insert("color".to_owned(), "red".to_owned());
    let no_user = Profile {
        user: None,
        ..profile()
    };
    let no_host = Profile {
        host: None,
        ..profile()
    };
    for profile in [unknown, no_user, no_host] {
        let error = refusal(&profile, Purpose::User).await;
        assert_eq!(error.kind, ErrorKind::Profile, "{error}");
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_tls_modes_mean_what_they_mean_in_psql() {
    let folder = TempDir::new().unwrap();
    let trusted = Some(certificate(&folder, "ca.pem").await);
    // A certificate that has signed nothing.
    let stranger = Some(certificate(&folder, "server.pem").await);
    let accepted = [
        ("127.0.0.1", TlsMode::Disable, None, "f"),
        ("127.0.0.1", TlsMode::Prefer, None, "t"),
        ("127.0.0.1", TlsMode::Require, None, "t"),
        ("127.0.0.1", TlsMode::Require, trusted.clone(), "t"),
        ("127.0.0.1", TlsMode::VerifyCa, trusted.clone(), "t"),
        ("localhost", TlsMode::VerifyFull, trusted.clone(), "t"),
    ];
    for (host, mode, file, encrypted) in accepted {
        let mut session = connect(&with_tls(host, mode, file), Purpose::User).await;
        assert_eq!(value(&mut *session, IS_ENCRYPTED).await, encrypted);
    }
    let refused = [
        // The certificate is only for `localhost`.
        ("127.0.0.1", TlsMode::VerifyFull, trusted),
        ("127.0.0.1", TlsMode::Require, stranger.clone()),
        ("127.0.0.1", TlsMode::VerifyCa, stranger.clone()),
        ("localhost", TlsMode::VerifyFull, stranger),
        // The system knows nothing about the authority of the tests.
        ("localhost", TlsMode::VerifyFull, None),
        ("localhost", TlsMode::VerifyCa, None),
    ];
    for (host, mode, file) in refused {
        let error = refusal(&with_tls(host, mode, file), Purpose::User).await;
        assert_eq!(error.kind, ErrorKind::Tls, "{host} {mode:?}: {error}");
    }
    let missing = Some(folder.path().join("missing.pem"));
    let error = refusal(
        &with_tls("localhost", TlsMode::VerifyCa, missing),
        Purpose::User,
    )
    .await;
    assert_eq!(error.kind, ErrorKind::Profile);
    assert!(error.message.contains("missing.pem"));
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn only_prefer_goes_on_without_encryption() {
    for tls in [Tls::No, Tls::Broken] {
        let proxy = Proxy::start(tls).await;
        let with = |tls| Profile {
            tls,
            ..proxy.profile()
        };
        let mut session = connect(&with(TlsMode::Prefer), Purpose::User).await;
        assert_eq!(value(&mut *session, IS_ENCRYPTED).await, "f");
        for mode in [TlsMode::Require, TlsMode::VerifyCa, TlsMode::VerifyFull] {
            let error = refusal(&with(mode), Purpose::User).await;
            assert_eq!(error.kind, ErrorKind::Tls, "{mode:?}: {error}");
        }
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_host_that_begins_with_a_slash_is_a_unix_socket() {
    let folder = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    let listener = UnixListener::bind(folder.path().join(".s.PGSQL.7")).unwrap();
    tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
        copy_bidirectional(&mut client, &mut server).await
    });
    let profile = Profile {
        host: Some(folder.path().to_str().unwrap().to_owned()),
        port: Some(7),
        // Means nothing for a socket, as in psql.
        tls: TlsMode::VerifyFull,
        ..profile()
    };
    let mut session = connect(&profile, Purpose::User).await;
    assert_eq!(value(&mut *session, "select 1").await, "1");
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn through_a_tunnel_certificates_are_still_checked_against_the_host() {
    let folder = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    let socket = folder.path().join("s");
    let listener = UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
                copy_bidirectional(&mut client, &mut server).await
            });
        }
    });
    let trusted = Some(certificate(&folder, "ca.pem").await);
    let through = |host| Profile {
        // Nothing answers there, so whatever works went through the tunnel.
        port: Some(1),
        ssh: Some(SshTunnel {
            host: "jump.example.com".to_owned(),
            port: None,
            user: None,
        }),
        tunnel_socket: Some(socket.clone()),
        ..with_tls(host, TlsMode::VerifyFull, trusted.clone())
    };
    let mut session = connect(&through("localhost"), Purpose::User).await;
    assert_eq!(value(&mut *session, IS_ENCRYPTED).await, "t");
    // This opens a second connection.
    let canceler = session.canceler();
    let (error, ()) = tokio::join!(fail(&mut *session, "select pg_sleep(20)"), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        canceler.cancel().await.unwrap();
    });
    assert_eq!(error.kind, ErrorKind::Cancelled);

    // Only the machine at the end of the tunnel would know this name.
    let error = refusal(&through("db.internal.invalid"), Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Tls, "{error}");

    let forgotten = Profile {
        tunnel_socket: None,
        ..through("localhost")
    };
    let error = refusal(&forgotten, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Internal, "{error}");
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_answers_is_unreachable_after_a_while() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = Profile {
        port: Some(listener.local_addr().unwrap().port()),
        ..profile()
    };
    let started = Instant::now();
    let error = refusal(&silent, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Unreachable);
    assert!(started.elapsed() <= Duration::from_secs(16));
}

#[tokio::test]
async fn something_else_than_postgres_is_told_apart() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let mut request = [0; 8];
            let _ = client.read_exact(&mut request).await;
            let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
        }
    });
    for tls in [TlsMode::Prefer, TlsMode::Disable] {
        let other = Profile {
            port: Some(other_port),
            tls,
            ..profile()
        };
        let refused = refusal(&other, Purpose::User);
        let error = timeout(Duration::from_secs(12), refused).await.unwrap();
        assert_eq!(error.kind, ErrorKind::Unreachable, "{error}");
    }
}

/// Before anybody has signed in, the engine must not reserve memory because a stranger says so.
#[tokio::test]
async fn a_message_that_claims_to_be_huge_ends_the_connection_at_once() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((mut client, _)) = listener.accept().await {
            let _ = client.write_all(b"R\x7f\xff\xff\xff\0\0\0\x0a").await;
            // It stays open, so only the length can be the reason.
            open.push(client);
        }
    });
    let stranger = Profile {
        port: Some(port),
        tls: TlsMode::Disable,
        ..profile()
    };
    let refused = refusal(&stranger, Purpose::User);
    let error = timeout(Duration::from_secs(12), refused).await.unwrap();
    assert!(error.message.contains("too long"), "{error}");
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn agents_sign_in_as_their_own_user_and_never_with_the_password_of_the_user() {
    let mut admin = user().await;
    let role = unique_name();
    let create = format!("create role {role} login password 'agent-only'");
    run(&mut *admin, &create).await;
    let with = |password: Option<&str>| Profile {
        agent_login: Some(Login {
            user: role.clone(),
            password: password.map(|text| Secret::new(text.to_owned())),
        }),
        ..profile()
    };
    let who = "select current_user || ' ' || current_database()";
    let profile = with(Some("agent-only"));
    let mut agent = connect(&profile, Purpose::Agent).await;
    assert_eq!(value(&mut *agent, who).await, format!("{role} querent"));
    let mut own = connect(&profile, Purpose::User).await;
    assert_eq!(value(&mut *own, who).await, "querent querent");
    let missing = refusal(&with(None), Purpose::Agent).await;
    let wrong = refusal(&with(Some("querent")), Purpose::Agent).await;
    agent.close().await;
    run(&mut *admin, &format!("drop role {role}")).await;
    assert_eq!(missing.kind, ErrorKind::Profile);
    assert_eq!(wrong.kind, ErrorKind::Authentication);
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_closed_session_is_gone_from_the_server_and_rolled_back() {
    common::in_schema(async |session, schema| {
        run(session, "create table t (i int)").await;
        let mut other = user().await;
        let pid = value(&mut *other, "select pg_backend_pid()").await;
        run(&mut *other, "begin").await;
        run(&mut *other, &format!("insert into {schema}.t values (1)")).await;
        other.close().await;
        let still = format!("select count(*) from pg_stat_activity where pid = {pid}");
        assert_eq!(value(session, &still).await, "0");
        assert_eq!(value(session, "select count(*) from t").await, "0");
        let error = fail(session, "select * from missing").await;
        assert_eq!(error.code.as_deref(), Some("42P01"));
    })
    .await;
}
