//! Reaching the server, TLS, and signing in.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]
#![allow(deprecated, reason = "see `connector` in querent-tls")]

mod common;

use std::{
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use common::{
    admin, agent_as, as_user, connect, port, profile, refusal, run, run_with, value, with_user,
};
use querent_core::{ErrorKind, Limits, Login, Profile, Purpose, Secret, TlsMode};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    task::AbortHandle,
    time::{Instant, sleep, timeout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::ring::default_provider,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn each_reason_for_no_connection_has_its_own_kind() {
    let wrong_password = Profile {
        password: Some(Secret::new("wrong-hunter2".to_owned())),
        ..profile()
    };
    let error = refusal(&wrong_password, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Authentication);
    assert_eq!(error.code.as_deref(), Some("ORA-01017"));
    assert!(!format!("{error:?}").contains("hunter2"));

    let nobody = Profile {
        user: Some("nobody".to_owned()),
        ..profile()
    };
    let error = refusal(&nobody, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Authentication);

    let no_password = Profile {
        password: None,
        ..profile()
    };
    let error = refusal(&no_password, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::Profile);

    let no_service = Profile {
        database: Some("nowhere".to_owned()),
        ..profile()
    };
    let error = refusal(&no_service, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::NoDatabase);
    assert!(error.message.contains("`nowhere`"));
    assert!(error.hint.unwrap().contains("lsnrctl services"));

    let mut no_sid = Profile {
        database: None,
        ..profile()
    };
    no_sid.options.insert("sid".to_owned(), "nosid".to_owned());
    let error = refusal(&no_sid, Purpose::User).await;
    assert_eq!(error.kind, ErrorKind::NoDatabase);
    assert!(error.message.contains("SID `nosid`"));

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
#[ignore = "needs scripts/test-db.sh up"]
async fn logins_that_the_server_does_not_let_in_say_why() {
    with_user("", "", async |admin, login| {
        let user = login.user.clone();
        let profile = as_user(login);
        let mut expect = async |sql: String, code: &str| {
            if !sql.is_empty() {
                run(admin, &sql).await;
            }
            let error = refusal(&profile, Purpose::User).await;
            assert_eq!(error.kind, ErrorKind::Authentication, "{error:?}");
            assert_eq!(error.code.as_deref(), Some(code));
        };
        expect(String::new(), "ORA-01045").await;
        let grant = format!("grant create session to {user}");
        expect(format!("alter user {user} account lock"), "ORA-28000").await;
        run(admin, &grant).await;
        run(admin, &format!("alter user {user} account unlock")).await;
        let expire = format!("alter user {user} password expire");
        run(admin, &expire).await;
        let error = refusal(&profile, Purpose::User).await;
        assert_eq!(error.code.as_deref(), Some("ORA-28001"));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_database_can_be_named_by_its_old_sid() {
    let mut by_sid = Profile {
        database: None,
        user: Some("system".to_owned()),
        ..profile()
    };
    by_sid.options.insert("sid".to_owned(), "FREE".to_owned());
    let mut session = connect(&by_sid, Purpose::User).await;
    let sql = "select sys_context('userenv', 'instance_name') from dual";
    assert_eq!(value(&mut *session, sql).await, "FREE");
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn passwords_of_every_length_and_with_any_character_work() {
    let mut admin = admin().await;
    let user = common::unique_name();
    run(&mut *admin, &format!("create user {user} identified by x")).await;
    run(&mut *admin, &format!("grant create session to {user}")).await;
    let long = "0123456789".repeat(8);
    for password in ["x", "exactly16letters", "Größe € 😀 '&@/", &long] {
        let sql = format!("alter user {user} identified by \"{password}\"");
        run(&mut *admin, &sql).await;
        let login = Login {
            user: user.clone(),
            password: Some(Secret::new(password.to_owned())),
        };
        let mut session = connect(&as_user(login), Purpose::User).await;
        assert_eq!(value(&mut *session, "select 1 from dual").await, "1");
        session.close().await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    run(&mut *admin, &format!("drop user {user}")).await;
    admin.close().await;
}

#[tokio::test]
async fn a_profile_that_cannot_work_is_refused_before_connecting() {
    let changed = |change: fn(&mut Profile)| {
        let mut profile = profile();
        change(&mut profile);
        profile
    };
    for (profile, reason) in [
        (
            changed(|profile| {
                profile.options.insert("color".to_owned(), "red".to_owned());
            }),
            "`color`",
        ),
        (
            changed(|profile| {
                profile.options.insert("sid".to_owned(), "x".to_owned());
            }),
            "`sid`",
        ),
        (changed(|profile| profile.user = None), "`user`"),
        (changed(|profile| profile.host = None), "`host`"),
        (changed(|profile| profile.database = None), "`database`"),
        (
            changed(|profile| profile.database = Some("a)(SID=b".to_owned())),
            "service",
        ),
    ] {
        let error = refusal(&profile, Purpose::User).await;
        assert_eq!(error.kind, ErrorKind::Profile, "{error}");
        assert!(error.message.contains(reason), "{error}");
    }
}

/// Speaks TLS with a new certificate for `localhost`, and hands everything on to the test
/// database without it.
struct Gateway {
    port: u16,
    folder: TempDir,
    task: AbortHandle,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Gateway {
    async fn start() -> Self {
        let folder = TempDir::new().unwrap();
        for name in ["server", "stranger"] {
            let arguments = format!(
                "req -new -x509 -newkey rsa:2048 -nodes -sha256 -days 30 -keyout {name}.key -out \
                 {name}.pem -subj /CN=localhost -addext subjectAltName=DNS:localhost"
            );
            let output = Command::new("openssl")
                .args(arguments.split(' '))
                .current_dir(folder.path())
                .output()
                .expect("this test needs the program openssl");
            assert!(output.status.success());
        }
        let certificate = CertificateDer::from_pem_file(folder.path().join("server.pem")).unwrap();
        let key = PrivateKeyDer::from_pem_file(folder.path().join("server.key")).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let own_port = listener.local_addr().unwrap().port();
        let accept = async move {
            while let Ok((client, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    // Tells a client without TLS so, and hangs up.
                    let Ok(mut client) = acceptor.accept(client).await else {
                        return;
                    };
                    let mut server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
                    let _ = copy_bidirectional(&mut client, &mut server).await;
                });
            }
        };
        Self {
            port: own_port,
            folder,
            task: tokio::spawn(accept).abort_handle(),
        }
    }

    fn profile(&self, host: &str, tls: TlsMode, ca_file: Option<&str>) -> Profile {
        let ca_file: Option<PathBuf> = ca_file.map(|name| self.folder.path().join(name));
        Profile {
            host: Some(host.to_owned()),
            port: Some(self.port),
            tls,
            ca_file,
            ..profile()
        }
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn the_tls_modes_mean_what_they_mean_in_psql() {
    let gateway = Gateway::start().await;
    let own = Some("server.pem");
    for (host, mode, file) in [
        ("127.0.0.1", TlsMode::Prefer, None),
        ("127.0.0.1", TlsMode::Require, None),
        ("127.0.0.1", TlsMode::VerifyCa, own),
        ("localhost", TlsMode::VerifyFull, own),
    ] {
        let mut session = connect(&gateway.profile(host, mode, file), Purpose::User).await;
        // Long enough for several records of TLS.
        let sql = "select count(*) from (select 1 from dual connect by level <= 10)";
        assert_eq!(value(&mut *session, sql).await, "10");
        let (_, ran) = run(
            &mut *session,
            "select rpad('x', 1000, 'x') from dual connect by level <= 200",
        )
        .await;
        assert_eq!(ran.rows.len(), 200);
        session.close().await;
    }
    for (host, mode, file) in [
        // The certificate is only for `localhost`.
        ("127.0.0.1", TlsMode::VerifyFull, own),
        ("127.0.0.1", TlsMode::Require, Some("stranger.pem")),
        ("localhost", TlsMode::VerifyFull, Some("stranger.pem")),
        ("localhost", TlsMode::VerifyFull, None),
        ("localhost", TlsMode::Disable, None),
    ] {
        let error = refusal(&gateway.profile(host, mode, file), Purpose::User).await;
        assert_eq!(error.kind, ErrorKind::Tls, "{host} {mode:?}: {error}");
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_port_without_tls_is_used_only_with_prefer_or_disable() {
    for (tls, works) in [
        (TlsMode::Prefer, true),
        (TlsMode::Disable, true),
        (TlsMode::Require, false),
        (TlsMode::VerifyCa, false),
        (TlsMode::VerifyFull, false),
    ] {
        let profile = Profile { tls, ..profile() };
        if works {
            connect(&profile, Purpose::User).await.close().await;
        } else {
            let error = refusal(&profile, Purpose::User).await;
            assert_eq!(error.kind, ErrorKind::Tls, "{tls:?}: {error}");
            assert!(error.hint.unwrap().contains("2484"));
        }
    }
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

/// Answers every client with the same, and then hangs up or not.
async fn stranger(answer: &'static [u8], stays: bool) -> Profile {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((mut client, _)) = listener.accept().await {
            let mut request = [0; 8];
            let _ = client.read_exact(&mut request).await;
            let _ = client.write_all(answer).await;
            if stays {
                open.push(client);
            }
        }
    });
    Profile {
        port: Some(port),
        ..profile()
    }
}

#[tokio::test]
async fn something_else_than_oracle_is_told_apart() {
    for (answer, stays) in [
        (&b"HTTP/1.1 400 Bad Request\r\n\r\n"[..], true),
        (b"", false),
        // The server greets first, as MySQL does.
        (b"\x4a\0\0\0\x0a8.4.0\0", true),
        // A length that nobody means.
        (b"\0\x03\0\0\x02\0\0\0", true),
        // Lets us in, with a message that is too short.
        (b"\0\x0a\0\0\x02\0\0\0\x01\x3f", true),
    ] {
        for tls in [TlsMode::Prefer, TlsMode::Disable] {
            let other = Profile {
                tls,
                ..stranger(answer, stays).await
            };
            let refused = refusal(&other, Purpose::User);
            let error = timeout(Duration::from_secs(5), refused).await.unwrap();
            assert_eq!(error.kind, ErrorKind::Unreachable, "{answer:?}: {error}");
        }
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn agents_sign_in_as_their_own_user_and_never_with_the_password_of_the_user() {
    with_user("create session", "", async |_, login| {
        let user = login.user.to_uppercase();
        let who = "select sys_context('userenv', 'session_user') || ' ' || \
                   sys_context('userenv', 'client_program_name') from dual";
        let mut agent = agent_as(login.clone()).await;
        let answer = value(&mut *agent, who).await;
        assert_eq!(answer, format!("{user} querent agent"));
        agent.close().await;
        let without_password = Profile {
            agent_login: Some(Login {
                password: None,
                ..login
            }),
            ..profile()
        };
        let error = refusal(&without_password, Purpose::Agent).await;
        assert_eq!(error.kind, ErrorKind::Profile);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_closed_session_is_gone_from_the_server() {
    with_user("create session", "", async |admin, login| {
        let count = format!(
            "select count(*) from v$session where username = upper('{}')",
            login.user
        );
        let mut session = connect(&as_user(login), Purpose::User).await;
        value(&mut *session, "select 1 from dual").await;
        assert_eq!(value(admin, &count).await, "1");
        session.close().await;
        assert_eq!(value(admin, &count).await, "0");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_session_that_somebody_ends_is_lost() {
    with_user("create session", "", async |admin, login| {
        let mut session = connect(&as_user(login), Purpose::User).await;
        let sql = "select sys_context('userenv', 'sid') || ',' || dbms_debug_jdwp.current_session_serial from dual";
        let id = value(&mut *session, sql).await;
        let kill = format!("alter system kill session '{id}' immediate");
        if let (Err(error), _) = run_with(admin, &kill, Limits::default()).await {
            // A busy server says that it will happen in a moment.
            assert_eq!(error.code.as_deref(), Some("ORA-00031"), "{error:?}");
        }
        let ends = async {
            loop {
                let (result, _) =
                    run_with(&mut *session, "select 1 from dual", Limits::default()).await;
                match result {
                    Ok(_) => sleep(Duration::from_millis(20)).await,
                    Err(error) => break error,
                }
            }
        };
        let error = timeout(Duration::from_secs(60), ends).await.unwrap();
        assert_eq!(error.kind, ErrorKind::Lost, "{error:?}");
        assert!(session.is_lost());
    })
    .await;
}

/// Claims that the server listens for urgent bytes. To clients that then send one, it doesn't
/// answer any more, as the port forwarding of Docker, or hangs up. Counts these clients.
async fn swallower(hangs_up: Arc<AtomicBool>) -> (u16, Arc<AtomicUsize>) {
    /// Where the first half of the options is in the packet that lets the client in.
    const OPTIONS: usize = 10;
    /// The last byte of the flags of the newest versions.
    const FLAGS: usize = 44;
    const URGENT: u8 = 0x04;
    const TEST_IT: u8 = 0x01;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let own_port = listener.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let (hangs_up, counter) = (Arc::clone(&hangs_up), Arc::clone(&counter));
            tokio::spawn(async move {
                let mut server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
                let mut packet = vec![0; 4096];
                let size = client.read(&mut packet).await.unwrap();
                server.write_all(&packet[..size]).await.unwrap();
                // After the head of the packet come two versions and the options.
                if packet[12] & URGENT != 0 {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let size = server.read(&mut packet).await.unwrap();
                    packet[OPTIONS] |= URGENT;
                    packet[FLAGS] |= TEST_IT;
                    client.write_all(&packet[..size]).await.unwrap();
                    if !hangs_up.load(Ordering::SeqCst) {
                        while let Ok(1..) = client.read(&mut packet).await {}
                    }
                    return;
                }
                let _ = copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    (own_port, count)
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn where_urgent_bytes_are_swallowed_the_connection_does_without_them() {
    let hangs_up = Arc::new(AtomicBool::new(true));
    let (port, count) = swallower(Arc::clone(&hangs_up)).await;
    let profile = Profile {
        port: Some(port),
        ..profile()
    };
    // Any other failure says nothing about them, so the next attempt tries them again.
    for tries in 1..3 {
        let error = refusal(&profile, Purpose::User).await;
        assert_eq!(error.kind, ErrorKind::Unreachable);
        assert_eq!(count.load(Ordering::SeqCst), tries);
    }
    hangs_up.store(false, Ordering::SeqCst);
    for quickly in [false, true] {
        let started = Instant::now();
        let mut session = connect(&profile, Purpose::User).await;
        assert_eq!(started.elapsed() < Duration::from_secs(1), quickly);
        assert_eq!(count.load(Ordering::SeqCst), 3);
        let (_, ran) = run(&mut *session, "select 1 from dual").await;
        assert!(ran.notices[0].message.contains("can't be cancelled"));
        session.close().await;
    }
}
