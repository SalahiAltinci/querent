//! What the TLS modes of a profile mean, for every driver: the same as `sslmode` in `psql`.
//!
//! `rustls` itself is stricter than OpenSSL, and refuses certificates that many database
//! servers have. So this module checks some of them itself: a self-signed one that is
//! trusted by name, one of version 1, and one with the host only in its common name.

mod alive;

use std::{net::IpAddr, path::Path, sync::Arc};

use querent_core::{Error, ErrorKind, TlsMode};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, OtherError, RootCertStore,
    SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_name,
    },
    crypto::{CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
    server::ParsedCertificate,
};
use sha2::{Digest, Sha256, Sha384, Sha512};
use tokio_rustls::TlsConnector;
use x509_cert::{
    certificate::{CertificateInner, Raw, Version},
    der::{AnyRef, Decode, Encode},
    ext::pkix::{SubjectAltName, name::GeneralName},
};

pub use alive::keep_alive;

type Certificate = CertificateInner<Raw>;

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
        (TlsMode::VerifyCa, _) | (TlsMode::Require, Some(_)) => {
            Arc::new(Trusted::new(ca_file, provider.clone(), false)?)
        }
        (TlsMode::VerifyFull, _) => Arc::new(Trusted::new(ca_file, provider.clone(), true)?),
        (TlsMode::Disable | TlsMode::Prefer | TlsMode::Require, _) => Arc::new(Anybody),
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
        CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
            failure(&format!("the certificate of {host} has expired")).detail(problem.to_string())
        }
        CertificateError::Other(OtherError(problem)) => {
            failure(&format!("the certificate of {host} was refused: {problem}"))
        }
        problem => failure(&format!("the certificate of {host} was refused: {problem}")),
    }
}

/// What `tls-server-end-point` ties the password exchange to: the certificate, hashed as in its
/// own signature. Nothing for a signature that has no such hash.
pub fn end_point(certificate: &[u8]) -> Option<Vec<u8>> {
    let parsed = Certificate::from_der(certificate).ok()?;
    let algorithm = parsed.signature_algorithm().oid.to_string();
    Some(match algorithm.as_str() {
        // MD5 and SHA-1 count as SHA-256 here, then RSA and ECDSA with SHA-256.
        "1.2.840.113549.1.1.4"
        | "1.2.840.113549.1.1.5"
        | "1.2.840.10045.4.1"
        | "1.2.840.113549.1.1.11"
        | "1.2.840.10045.4.3.2" => Sha256::digest(certificate).to_vec(),
        "1.2.840.113549.1.1.12" | "1.2.840.10045.4.3.3" => Sha384::digest(certificate).to_vec(),
        "1.2.840.113549.1.1.13" | "1.2.840.10045.4.3.4" => Sha512::digest(certificate).to_vec(),
        _ => return None,
    })
}

fn refused(problem: CertificateError) -> rustls::Error {
    rustls::Error::InvalidCertificate(problem)
}

fn refused_because(reason: &'static str) -> rustls::Error {
    refused(CertificateError::Other(OtherError(Arc::from(Box::<
        dyn std::error::Error + Send + Sync,
    >::from(
        reason
    )))))
}

/// For `verify-ca` and `verify-full`.
#[derive(Debug)]
struct Trusted {
    /// The same certificates twice, because `inner` doesn't show its own.
    roots: Vec<CertificateDer<'static>>,
    inner: Arc<WebPkiServerVerifier>,
    provider: Arc<CryptoProvider>,
    check_name: bool,
}

impl Trusted {
    fn new(
        ca_file: Option<&Path>,
        provider: Arc<CryptoProvider>,
        check_name: bool,
    ) -> Result<Self, Error> {
        let (roots, store) = match ca_file {
            Some(file) => roots_in(file)?,
            None => {
                let mut store = RootCertStore::empty();
                let roots = rustls_native_certs::load_native_certs().certs;
                // Systems have certificates that can't be parsed. The others still count.
                store.add_parsable_certificates(roots.iter().cloned());
                if store.is_empty() {
                    return Err(failure("this system has no list of trusted certificates")
                        .hint("Name a file with the certificate to trust in `ca-file`."));
                }
                (roots, store)
            }
        };
        let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider.clone())
            .build()
            .map_err(|error| failure(&error.to_string()))?;
        Ok(Self {
            roots,
            inner,
            provider,
            check_name,
        })
    }

    /// Whether the certificate comes from somebody trusted and is still valid. The answer is
    /// true if that has settled the name too.
    fn check_origin(
        &self,
        certificate: &CertificateDer<'_>,
        parsed: Option<&Certificate>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<bool, rustls::Error> {
        if let Some(parsed) = parsed {
            let body = parsed.tbs_certificate();
            if self.roots.contains(certificate) && body.issuer() == body.subject() {
                check_time(parsed, now)?;
                return Ok(false);
            }
            if body.version() == Version::V1 {
                self.check_signature(certificate, parsed)?;
                check_time(parsed, now)?;
                return Ok(false);
            }
        }
        let checked = self
            .inner
            .verify_server_cert(certificate, intermediates, name, ocsp, now);
        match checked {
            Ok(_) => Ok(true),
            // The name is checked last, so everything else was fine.
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Version 1 has no way to say what a certificate is for, so only the trusted ones
    /// themselves may have signed it, not others in between.
    fn check_signature(
        &self,
        certificate: &CertificateDer<'_>,
        parsed: &Certificate,
    ) -> Result<(), rustls::Error> {
        let unreadable = |_| refused(CertificateError::BadEncoding);
        let signed = {
            // The exact bytes, not what writing them again would give.
            let whole = AnyRef::from_der(certificate).map_err(unreadable)?;
            signed_part(whole.value()).ok_or_else(|| refused(CertificateError::BadEncoding))?
        };
        let algorithm = parsed.signature_algorithm().to_der().map_err(unreadable)?;
        let signature = parsed.signature().raw_bytes();
        let issuer = parsed.tbs_certificate().issuer();
        let mut issuer_known = false;
        for root in &self.roots {
            let Ok(root) = Certificate::from_der(root) else {
                continue;
            };
            if root.tbs_certificate().subject() != issuer {
                continue;
            }
            issuer_known = true;
            let Some((key_algorithm, key)) = public_key(&root) else {
                continue;
            };
            let all = self.provider.signature_verification_algorithms.all;
            if all.iter().any(|candidate| {
                is_contents(&algorithm, candidate.signature_alg_id().as_ref())
                    && is_contents(&key_algorithm, candidate.public_key_alg_id().as_ref())
                    && candidate.verify_signature(&key, signed, signature).is_ok()
            }) {
                return Ok(());
            }
        }
        Err(if issuer_known {
            refused_because(
                "its signature is wrong, or made in a way that is no longer safe, such as SHA-1 \
                 or a short key",
            )
        } else {
            refused_because(
                "it is of the old version 1, and none of the trusted certificates has signed it \
                 directly",
            )
        })
    }

    fn check_handshake(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let wrong = || refused(CertificateError::BadSignature);
        let parsed = Certificate::from_der(certificate).map_err(|_| wrong())?;
        let (key_algorithm, key) = public_key(&parsed).ok_or_else(wrong)?;
        let known = self.provider.signature_verification_algorithms.mapping;
        let candidates = known
            .iter()
            .filter(|(scheme, _)| *scheme == signature.scheme)
            .flat_map(|(_, algorithms)| algorithms.iter());
        for candidate in candidates {
            if is_contents(&key_algorithm, candidate.public_key_alg_id().as_ref())
                && candidate
                    .verify_signature(&key, message, signature.signature())
                    .is_ok()
            {
                return Ok(HandshakeSignatureValid::assertion());
            }
        }
        Err(wrong())
    }
}

/// The first of the three parts of a certificate, with its header.
fn signed_part(certificate: &[u8]) -> Option<&[u8]> {
    // Tag and length. A length over 127 says how many bytes it takes itself.
    let first = usize::from(*certificate.get(1)?);
    let length = match first {
        0..=0x7f => 2 + first,
        0x81..=0x84 => {
            let digits = certificate.get(2..2 + (first & 0x7f))?;
            let length = digits
                .iter()
                .fold(0, |length, digit| length << 8 | usize::from(*digit));
            2 + digits.len() + length
        }
        _ => return None,
    };
    certificate.get(..length)
}

/// The algorithm, written as in the certificate, and the key itself.
fn public_key(certificate: &Certificate) -> Option<(Vec<u8>, Vec<u8>)> {
    let key = certificate.tbs_certificate().subject_public_key_info();
    let algorithm = key.algorithm.to_der().ok()?;
    Some((algorithm, key.subject_public_key.raw_bytes().to_vec()))
}

/// The algorithms of `rustls` are written without the header around them.
fn is_contents(value: &[u8], contents: &[u8]) -> bool {
    AnyRef::from_der(value).is_ok_and(|value| value.value() == contents)
}

fn check_time(certificate: &Certificate, now: UnixTime) -> Result<(), rustls::Error> {
    let validity = certificate.tbs_certificate().validity();
    let now = now.as_secs();
    if now < validity.not_before.to_unix_duration().as_secs() {
        return Err(refused(CertificateError::NotValidYet));
    }
    if now > validity.not_after.to_unix_duration().as_secs() {
        return Err(refused(CertificateError::Expired));
    }
    Ok(())
}

/// As in `psql`: the common name counts only when the certificate lists no names of this kind.
fn is_common_name(certificate: &Certificate, name: &ServerName<'_>) -> bool {
    let body = certificate.tbs_certificate();
    let listed = match body.get_extension::<SubjectAltName>() {
        Ok(None) => false,
        Ok(Some((_, names))) => names.0.iter().any(|listed| match name {
            ServerName::IpAddress(_) => matches!(listed, GeneralName::IpAddress(_)),
            _ => matches!(listed, GeneralName::DnsName(_)),
        }),
        Err(_) => true,
    };
    if listed {
        return false;
    }
    let Ok(Some(common)) = body.subject().common_name() else {
        return false;
    };
    let common = common.value();
    match name {
        ServerName::DnsName(host) => matches_host(&common, host.as_ref()),
        ServerName::IpAddress(address) => common.parse() == Ok(IpAddr::from(*address)),
        _ => false,
    }
}

/// `*.example.com` stands for one more label, and nothing else.
fn matches_host(pattern: &str, host: &str) -> bool {
    if pattern.eq_ignore_ascii_case(host) {
        return true;
    }
    let (Some(pattern), Some((first, rest))) = (pattern.strip_prefix("*."), host.split_once('.'))
    else {
        return false;
    };
    !first.is_empty() && pattern.contains('.') && pattern.eq_ignore_ascii_case(rest)
}

fn roots_in(file: &Path) -> Result<(Vec<CertificateDer<'static>>, RootCertStore), Error> {
    let problem = |reason: String| {
        Error::new(
            ErrorKind::Profile,
            format!(
                "the certificates in {} can't be used: {reason}",
                file.display()
            ),
        )
    };
    let roots: Vec<_> = CertificateDer::pem_file_iter(file)
        .and_then(Iterator::collect)
        .map_err(|error| problem(error.to_string()))?;
    let mut store = RootCertStore::empty();
    for root in &roots {
        store
            .add(root.clone())
            .map_err(|error| problem(error.to_string()))?;
    }
    if roots.is_empty() {
        return Err(problem("there is none in it".to_owned()));
    }
    Ok((roots, store))
}

impl ServerCertVerifier for Trusted {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let parsed = Certificate::from_der(certificate).ok();
        let parsed = parsed.as_ref();
        let named = self.check_origin(certificate, parsed, intermediates, name, ocsp, now)?;
        if named || !self.check_name || parsed.is_some_and(|parsed| is_common_name(parsed, name)) {
            return Ok(ServerCertVerified::assertion());
        }
        // Not for version 1, which has no other names than the common one.
        let listed = ParsedCertificate::try_from(certificate)
            .map_err(|_| refused(CertificateError::NotValidForName))?;
        verify_server_name(&listed, name)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        if ParsedCertificate::try_from(certificate).is_err() {
            return self.check_handshake(message, certificate, signature);
        }
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        if ParsedCertificate::try_from(certificate).is_err() {
            // Version 1.3 has dropped the old kind of RSA signatures.
            if matches!(
                signature.scheme,
                SignatureScheme::RSA_PKCS1_SHA256
                    | SignatureScheme::RSA_PKCS1_SHA384
                    | SignatureScheme::RSA_PKCS1_SHA512
            ) {
                return Err(refused(CertificateError::BadSignature));
            }
            return self.check_handshake(message, certificate, signature);
        }
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// For `prefer` and `require`, which encrypt but don't look at who is on the other side. So
/// nothing about the certificate matters, not even whether the server has its key: somebody in
/// between could show one of their own.
#[derive(Debug)]
struct Anybody;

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
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ECDSA_NISTP521_SHA512,
            SignatureScheme::ED25519,
            SignatureScheme::ED448,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::ECDSA_SHA1_Legacy,
            SignatureScheme::RSA_PKCS1_SHA1,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_star_stands_for_one_label() {
        assert!(matches_host("DB.example.com", "db.example.com"));
        assert!(matches_host("*.example.com", "db.example.com"));
        assert!(!matches_host("*.example.com", "a.db.example.com"));
        assert!(!matches_host("*.example.com", "example.com"));
        assert!(!matches_host("*.com", "example.com"));
        assert!(!matches_host("*", "localhost"));
    }
}
