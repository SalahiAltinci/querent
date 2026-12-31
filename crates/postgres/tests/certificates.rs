//! TLS with the certificates that servers really have, and with somebody in between. The
//! certificates come from the `openssl` program, because libraries that make
//! certificates know no version 1.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]
#![allow(deprecated, reason = "see `connector` in querent-tls")]

mod common;

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use common::{connect, port, profile, refusal, run, user, value, with_role};
use querent_core::{ErrorKind, Profile, Purpose, Secret, TlsMode};
use tempfile::TempDir;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    task::AbortHandle,
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        crypto::ring::{default_provider, sign::any_supported_type},
        pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
        server::{ClientHello, ResolvesServerCert},
        sign::CertifiedKey,
    },
};

/// Makes certificates in a folder. Each has a key of the same name.
struct Authority(TempDir);

impl Authority {
    fn new() -> Self {
        Self(TempDir::new().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn openssl(&self, arguments: &str) -> String {
        let output = Command::new("openssl")
            .args(arguments.split(' '))
            .current_dir(self.0.path())
            .output()
            .expect("this test needs the program openssl");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "openssl {arguments}: {errors}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn key(&self, name: &str) {
        self.openssl(&format!("genrsa -out {name}.key 2048"));
    }

    /// Version 3 and signed by itself, as `openssl req -x509` makes them.
    fn own(&self, name: &str, common_name: &str) {
        self.key(name);
        self.openssl(&format!(
            "req -new -x509 -sha256 -days 30 -key {name}.key -out {name}.pem -subj /CN={common_name}"
        ));
    }

    /// Signed by another one, or by itself. Without extensions the version is 1.
    fn signed(&self, name: &str, common_name: &str, by: &str, extensions: &str, more: &str) {
        self.key(name);
        self.openssl(&format!(
            "req -new -sha256 -key {name}.key -out {name}.csr -subj /CN={common_name}"
        ));
        let signer = match by == name {
            true => format!("-signkey {name}.key"),
            false => format!("-CA {by}.pem -CAkey {by}.key -set_serial 7"),
        };
        let extra = if extensions.is_empty() {
            String::new()
        } else {
            self.write("extensions", extensions);
            " -extfile extensions".to_owned()
        };
        self.openssl(&format!(
            "x509 -req -in {name}.csr -out {name}.pem {signer} {more}{extra}"
        ));
        let version = if extensions.is_empty() {
            "Version: 1 "
        } else {
            "Version: 3 "
        };
        let text = self.openssl(&format!("x509 -in {name}.pem -noout -text"));
        assert!(text.contains(version), "{text}");
    }

    /// Signed by itself, in the past.
    fn expired(&self, name: &str, common_name: &str) {
        self.key(name);
        self.openssl(&format!(
            "req -new -sha256 -key {name}.key -out {name}.csr -subj /CN={common_name}"
        ));
        self.write("index", "");
        self.write("serial", "01\n");
        let settings = "[ca]\ndefault_ca = here\n[here]\ndatabase = index\nserial = serial\n\
                        new_certs_dir = .\ndefault_md = sha256\npolicy = any\n[any]\n\
                        commonName = supplied\n";
        self.write("settings", settings);
        self.openssl(&format!(
            "ca -batch -selfsign -config settings -keyfile {name}.key -in {name}.csr \
             -out {name}.pem -startdate 200101000000Z -enddate 210101000000Z -notext"
        ));
    }

    fn certificate(&self, name: &str) -> CertificateDer<'static> {
        CertificateDer::from_pem_file(self.path(&format!("{name}.pem"))).unwrap()
    }
}

#[derive(Debug)]
struct Shows(Arc<CertifiedKey>);

impl ResolvesServerCert for Shows {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }
}

/// What the server in between does with the other half of the way.
#[derive(Clone)]
enum Upstream {
    /// Like a gateway that takes the encryption off.
    Plain,
    /// Encrypts again, and so can read and pass on everything.
    Encrypted {
        connector: TlsConnector,
        /// Hides that the password exchange can be tied to the certificate.
        strip: bool,
    },
}

/// Speaks TLS with any certificate and key, and hands everything on to the test database.
struct Gateway {
    port: u16,
    task: AbortHandle,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Gateway {
    async fn start(certificate: CertificateDer<'static>, key: &Path, upstream: Upstream) -> Self {
        let key = any_supported_type(&PrivateKeyDer::from_pem_file(key).unwrap()).unwrap();
        let shows = Shows(Arc::new(CertifiedKey::new(vec![certificate], key)));
        let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(shows));
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(pass_on(client, acceptor.clone(), upstream.clone()));
            }
        };
        Self {
            port,
            task: tokio::spawn(accept).abort_handle(),
        }
    }

    fn profile(&self, host: &str, tls: TlsMode, ca_file: Option<PathBuf>) -> Profile {
        Profile {
            host: Some(host.to_owned()),
            port: Some(self.port),
            tls,
            ca_file,
            ..profile()
        }
    }
}

const ASK_FOR_TLS: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];

/// Ends without a word when anything goes wrong, like a server.
async fn pass_on(mut client: TcpStream, acceptor: TlsAcceptor, upstream: Upstream) {
    let mut start = [0; 8];
    client.read_exact(&mut start).await.unwrap();
    if start != ASK_FOR_TLS {
        // Then somebody has given up on TLS. The tests notice it by what the server says.
        let mut server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
        server.write_all(&start).await.unwrap();
        let _ = copy_bidirectional(&mut client, &mut server).await;
        return;
    }
    client.write_all(b"S").await.unwrap();
    let Ok(mut client) = acceptor.accept(client).await else {
        return;
    };
    let mut server = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
    match upstream {
        Upstream::Plain => {
            let _ = copy_bidirectional(&mut client, &mut server).await;
        }
        Upstream::Encrypted { connector, strip } => {
            server.write_all(&ASK_FOR_TLS).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), b'S');
            let name = ServerName::try_from("localhost").unwrap();
            let mut server = connector.connect(name, server).await.unwrap();
            if strip {
                strip_offer(&mut client, &mut server).await;
            }
            let _ = copy_bidirectional(&mut client, &mut server).await;
        }
    }
}

async fn strip_offer(
    client: &mut (impl AsyncRead + AsyncWrite + Unpin),
    server: &mut (impl AsyncRead + AsyncWrite + Unpin),
) {
    let length = client.read_u32().await.unwrap();
    let mut start = vec![0; length as usize - 4];
    client.read_exact(&mut start).await.unwrap();
    server.write_u32(length).await.unwrap();
    server.write_all(&start).await.unwrap();
    server.flush().await.unwrap();
    assert_eq!(server.read_u8().await.unwrap(), b'R');
    let mut offer = vec![0; server.read_u32().await.unwrap() as usize - 4];
    server.read_exact(&mut offer).await.unwrap();
    assert_eq!(offer, b"\0\0\0\x0aSCRAM-SHA-256-PLUS\0SCRAM-SHA-256\0\0");
    client
        .write_all(b"R\0\0\0\x17\0\0\0\x0aSCRAM-SHA-256\0\0")
        .await
        .unwrap();
    client.flush().await.unwrap();
}

/// Whether a session could be opened. The server behind the gateway sees no encryption either
/// way, so a `prefer` that has given up looks the same; `require` shows that it was used.
async fn accepted(profile: &Profile) {
    let mut session = connect(profile, Purpose::User).await;
    assert_eq!(value(&mut *session, "select 1").await, "1");
    session.close().await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn certificates_that_psql_accepts_are_accepted() {
    let make = Authority::new();
    make.own("ca", "Test");
    make.own("own", "localhost");
    make.signed("own1", "localhost", "own1", "", "-sha256 -days 30");
    make.signed("leaf1", "localhost", "ca", "", "-sha256 -days 30");
    let names = "subjectAltName=DNS:elsewhere.example,IP:127.0.0.1";
    make.signed("names", "localhost", "ca", names, "-sha256 -days 30");
    make.signed(
        "mail",
        "localhost",
        "ca",
        "subjectAltName=email:a@b.example",
        "-sha256 -days 30",
    );

    for (name, trusted, by_name, by_address) in [
        // Signed by itself, and the file with the trusted certificates holds just this one.
        ("own", "own", true, false),
        ("own1", "own1", true, false),
        // Version 1, which `openssl x509 -req` makes without being asked.
        ("leaf1", "ca", true, false),
        // The common name counts only if there is no other name of the same kind.
        ("names", "ca", false, true),
        ("mail", "ca", true, false),
    ] {
        let key = make.path(&format!("{name}.key"));
        let gateway = Gateway::start(make.certificate(name), &key, Upstream::Plain).await;
        let trusted = Some(make.path(&format!("{trusted}.pem")));
        accepted(&gateway.profile("127.0.0.1", TlsMode::Require, None)).await;
        accepted(&gateway.profile("127.0.0.1", TlsMode::VerifyCa, trusted.clone())).await;
        for (host, matches) in [("localhost", by_name), ("127.0.0.1", by_address)] {
            let profile = gateway.profile(host, TlsMode::VerifyFull, trusted.clone());
            if matches {
                accepted(&profile).await;
            } else {
                let error = refusal(&profile, Purpose::User).await;
                assert_eq!(error.kind, ErrorKind::Tls, "{name}: {error}");
                assert!(error.message.contains("made out to"), "{name}: {error}");
            }
        }
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn certificates_that_prove_nothing_are_refused_with_the_reason() {
    let make = Authority::new();
    make.own("ca", "Test");
    // The same name, but another key.
    make.own("fake", "Test");
    make.own("own", "localhost");
    make.signed("own1", "localhost", "own1", "", "-sha256 -days 30");
    make.signed("forged", "localhost", "fake", "", "-sha256 -days 30");
    make.signed("stranger", "localhost", "own", "", "-sha256 -days 30");
    make.signed("weak", "localhost", "ca", "", "-sha1 -days 30");
    make.expired("old", "localhost");

    for (name, key, trusted, reason) in [
        ("forged", "forged", "ca", "signature is wrong"),
        ("stranger", "stranger", "ca", "version 1"),
        ("weak", "weak", "ca", "SHA-1"),
        ("old", "old", "old", "expired"),
        // Anybody can show a certificate. Only its owner has the key.
        ("own", "own1", "own", "signature"),
        ("own1", "own", "own1", "signature"),
    ] {
        let key = make.path(&format!("{key}.key"));
        let gateway = Gateway::start(make.certificate(name), &key, Upstream::Plain).await;
        let trusted = Some(make.path(&format!("{trusted}.pem")));
        for mode in [TlsMode::VerifyCa, TlsMode::VerifyFull, TlsMode::Require] {
            let profile = gateway.profile("localhost", mode, trusted.clone());
            let error = refusal(&profile, Purpose::User).await;
            assert_eq!(error.kind, ErrorKind::Tls, "{name}: {error}");
            let text = error.message.to_lowercase();
            assert!(text.contains(&reason.to_lowercase()), "{name}: {error}");
        }
        // Without anything to check against, it is only about encryption.
        accepted(&gateway.profile("localhost", TlsMode::Require, None)).await;
    }
}

/// With `require`, somebody in between can show any certificate. But then the password exchange
/// is about another certificate than the one of the server, which notices it.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn nobody_in_between_can_pass_the_password_exchange_on() {
    let make = Authority::new();
    make.own("own", "localhost");
    let mut admin = user().await;
    make.write(
        "server.pem",
        &value(&mut *admin, "select pg_read_file('/tls/ca.pem')").await,
    );
    let mut roots = RootCertStore::empty();
    roots.add(make.certificate("server")).unwrap();
    let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(config));
    for strip in [false, true] {
        let upstream = Upstream::Encrypted {
            connector: connector.clone(),
            strip,
        };
        let key = make.path("own.key");
        let gateway = Gateway::start(make.certificate("own"), &key, upstream).await;
        for mode in [TlsMode::Require, TlsMode::Prefer] {
            let profile = gateway.profile("localhost", mode, None);
            let error = refusal(&profile, Purpose::User).await;
            assert_eq!(error.kind, ErrorKind::Authentication, "{strip}: {error}");
        }
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_password_with_too_many_rounds_of_hashing_says_so() {
    let mut admin = user().await;
    let version = value(&mut *admin, "show server_version_num").await;
    // Earlier versions have no such setting.
    if version.parse::<u32>().unwrap() < 160_000 {
        return;
    }
    with_role(&profile(), "", async |admin, login| {
        for (rounds, accepted) in [(100_000, true), (100_001, false)] {
            run(admin, &format!("set scram_iterations = {rounds}")).await;
            let change = format!("alter role {} password 'other'", login.user);
            run(admin, &change).await;
            let own = Profile {
                user: Some(login.user.clone()),
                password: Some(Secret::new("other".to_owned())),
                ..profile()
            };
            if accepted {
                connect(&own, Purpose::User).await.close().await;
            } else {
                let error = refusal(&own, Purpose::User).await;
                assert_eq!(error.kind, ErrorKind::Unsupported, "{error}");
                assert!(error.message.contains("scram_iterations"), "{error}");
            }
        }
    })
    .await;
}
