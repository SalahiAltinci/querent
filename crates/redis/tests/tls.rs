//! The modes of TLS, against a server in between that speaks TLS and passes on to the test
//! server. The certificates come from the `openssl` program.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]
#![allow(deprecated, reason = "see src/tls.rs")]

mod common;

use std::{path::Path, process::Command, sync::Arc};

use common::{PORT, connect, profile, value};
use querent_core::{ErrorKind, Profile, Purpose, TlsMode};
use tempfile::TempDir;
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::ring::default_provider,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};

fn openssl(folder: &Path, arguments: &str) {
    let output = Command::new("openssl")
        .args(arguments.split(' '))
        .current_dir(folder)
        .output()
        .expect("this test needs the program openssl");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "openssl {arguments}: {errors}");
}

/// An authority, and a certificate of it for `localhost`.
fn certificates() -> TempDir {
    let folder = TempDir::new().unwrap();
    let path = folder.path();
    openssl(
        path,
        "req -x509 -newkey rsa:2048 -nodes -days 30 -subj /CN=authority -keyout ca.key -out ca.pem",
    );
    openssl(
        path,
        "req -x509 -newkey rsa:2048 -nodes -days 30 -subj /CN=other -keyout other.key -out other.pem",
    );
    openssl(
        path,
        "req -new -newkey rsa:2048 -nodes -subj /CN=localhost -keyout server.key -out server.csr",
    );
    std::fs::write(
        path.join("server.ext"),
        "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\n",
    )
    .unwrap();
    openssl(
        path,
        "x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 30 -extfile \
         server.ext -out server.pem",
    );
    folder
}

async fn server(folder: &Path) -> u16 {
    let certificate = CertificateDer::from_pem_file(folder.join("server.pem")).unwrap();
    let key = PrivateKeyDer::from_pem_file(folder.join("server.key")).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut client) = acceptor.accept(stream).await {
                    let mut server = TcpStream::connect(("127.0.0.1", PORT)).await.unwrap();
                    let _ = copy_bidirectional(&mut client, &mut server).await;
                }
            });
        }
    });
    port
}

async fn answers(profile: &Profile) -> Result<(), ErrorKind> {
    let mut session = connect(profile, Purpose::User)
        .await
        .map_err(|error| error.kind)?;
    assert_eq!(value(&mut *session, "ping").await, "PONG");
    Ok(())
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn every_mode_of_tls_checks_what_it_says() {
    let folder = certificates();
    let port = server(folder.path()).await;
    let with = |mode, host: &str, ca: Option<&str>| {
        let mut profile = profile();
        profile.host = Some(host.to_owned());
        profile.port = Some(port);
        profile.tls = mode;
        profile.ca_file = ca.map(|name| folder.path().join(name));
        profile
    };
    use TlsMode::{Disable, Prefer, Require, VerifyCa, VerifyFull};
    for (mode, host, ca, expected) in [
        (Prefer, "localhost", None, Ok(())),
        (Require, "127.0.0.1", None, Ok(())),
        (Require, "localhost", Some("other.pem"), Err(ErrorKind::Tls)),
        (VerifyCa, "127.0.0.1", Some("ca.pem"), Ok(())),
        (
            VerifyCa,
            "localhost",
            Some("other.pem"),
            Err(ErrorKind::Tls),
        ),
        (VerifyFull, "localhost", Some("ca.pem"), Ok(())),
        (VerifyFull, "127.0.0.1", Some("ca.pem"), Err(ErrorKind::Tls)),
        (VerifyFull, "localhost", None, Err(ErrorKind::Tls)),
        (Disable, "localhost", None, Err(ErrorKind::Unreachable)),
    ] {
        let found = answers(&with(mode, host, ca)).await;
        assert_eq!(found, expected, "{mode:?} {host} {ca:?}");
    }
    // A server without TLS: `prefer` stays without, the others refuse.
    let mut plain = profile();
    assert_eq!(answers(&plain).await, Ok(()));
    plain.tls = Require;
    assert_eq!(answers(&plain).await, Err(ErrorKind::Tls));
}
