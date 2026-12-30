//! What the TLS modes mean, which is the same as `sslmode` in `psql`.

use std::{path::Path, sync::Arc};

use querent_core::{Error, ErrorKind, TlsMode};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};
use tokio_rustls::TlsConnector;

/// Reads files, so it may block.
#[allow(
    deprecated,
    reason = "ring knows no key exchange that resists quantum computers. The alternative needs a \
              C toolchain, see Cargo.toml"
)]
pub fn connector(mode: TlsMode, ca_file: Option<&Path>) -> Result<TlsConnector, Error> {
    let provider = Arc::new(ring::default_provider());
    let verifier: Arc<dyn ServerCertVerifier> = match (mode, ca_file) {
        // `psql` treats `require` like `verify-ca` when there is a file with certificates.
        (TlsMode::VerifyCa, _) | (TlsMode::Require, Some(_)) => Arc::new(AnyName {
            inner: trusted(ca_file, &provider)?,
        }),
        (TlsMode::VerifyFull, _) => trusted(ca_file, &provider)?,
        (TlsMode::Disable | TlsMode::Prefer | TlsMode::Require, _) => Arc::new(Anybody {
            provider: Arc::clone(&provider),
        }),
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| failure(&error.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

fn failure(message: &str) -> Error {
    Error::new(ErrorKind::Tls, message)
}

/// Checks the certificate and the name in it.
fn trusted(
    ca_file: Option<&Path>,
    provider: &Arc<CryptoProvider>,
) -> Result<Arc<WebPkiServerVerifier>, Error> {
    let mut roots = RootCertStore::empty();
    match ca_file {
        Some(file) => {
            let problem = |reason: String| {
                Error::new(
                    ErrorKind::Profile,
                    format!(
                        "the certificates in {} can't be used: {reason}",
                        file.display()
                    ),
                )
            };
            let certificates =
                CertificateDer::pem_file_iter(file).map_err(|error| problem(error.to_string()))?;
            for certificate in certificates {
                let certificate = certificate.map_err(|error| problem(error.to_string()))?;
                roots
                    .add(certificate)
                    .map_err(|error| problem(error.to_string()))?;
            }
            if roots.is_empty() {
                return Err(problem("there is none in it".to_owned()));
            }
        }
        None => {
            // Systems have certificates that can't be parsed. The others still count.
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            if roots.is_empty() {
                return Err(failure("this system has no list of trusted certificates")
                    .hint("Name a file with the certificate to trust in `ca-file`."));
            }
        }
    }
    WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(provider))
        .build()
        .map_err(|error| failure(&error.to_string()))
}

/// Explains why there is no encrypted connection.
pub fn handshake_error(error: &std::io::Error, host: &str) -> Error {
    let source = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>());
    let Some(rustls::Error::InvalidCertificate(problem)) = source else {
        return failure(&format!("no agreement on TLS with {host}: {error}"));
    };
    match problem {
        CertificateError::UnknownIssuer => failure(&format!(
            "the certificate of {host} is not signed by anybody that is trusted here"
        ))
        .hint("Name a file with the certificate to trust in `ca-file`."),
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
            failure(&format!("the certificate is not made out to {host}"))
                .detail(problem.to_string())
                .hint("Connect with a name in the certificate, or use `tls = \"verify-ca\"`.")
        }
        problem => failure(&format!("the certificate of {host} was refused: {problem}")),
    }
}

/// For `verify-ca`: the certificate has to be trusted but may be for another name.
#[derive(Debug)]
struct AnyName {
    inner: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for AnyName {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let checked = self
            .inner
            .verify_server_cert(certificate, intermediates, name, ocsp, now);
        match checked {
            // The name is checked last, so everything else was fine.
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            checked => checked,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner
            .verify_tls12_signature(message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner
            .verify_tls13_signature(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// For `prefer` and `require`, which encrypt but don't look at who is on the other side.
#[derive(Debug)]
struct Anybody {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Anybody {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
