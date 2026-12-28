//! Explicit TLS trust policies and rustls verifier construction for Tapo HTTPS.

use std::fmt;
use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, PeerMisbehaved, RootCertStore,
    SignatureScheme,
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::{Error, ErrorKind};

/// Explicit server-certificate trust policy for Tapo HTTPS endpoints.
///
/// Never disables certificate verification silently. Callers must opt into fingerprint pinning or
/// local-LAN trust explicitly.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum TlsPolicy {
    /// Verify the certificate chain and hostname against bundled Mozilla WebPKI roots.
    Strict,
    /// Pin the exact SHA-256 digest of the server's leaf DER certificate.
    PinnedSha256([u8; 32]),
    /// Accept any server certificate on a trusted local LAN while still checking TLS signatures.
    InsecureLocal,
}

impl fmt::Debug for TlsPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Strict => formatter.write_str("TlsPolicy::Strict"),
            Self::PinnedSha256(pin) => {
                let mut hex = String::with_capacity(64);
                for byte in pin {
                    use fmt::Write as _;
                    let _ = write!(hex, "{byte:02x}");
                }
                formatter
                    .debug_tuple("TlsPolicy::PinnedSha256")
                    .field(&hex)
                    .finish()
            }
            Self::InsecureLocal => formatter.write_str("TlsPolicy::InsecureLocal"),
        }
    }
}

/// Computes the SHA-256 fingerprint of a DER-encoded X.509 leaf certificate.
#[must_use]
pub fn leaf_cert_sha256(der: &[u8]) -> [u8; 32] {
    Sha256::digest(der).into()
}

/// Builds a [`rustls::ClientConfig`] enforcing `policy` with the pure-Rust RustCrypto provider.
///
/// # Errors
/// Returns [`ErrorKind::Transport`] if rustls rejects the verifier or protocol configuration.
pub fn build_rustls_client_config(policy: TlsPolicy) -> Result<Arc<ClientConfig>, Error> {
    let provider = Arc::new(rustls_rustcrypto::provider());
    let supported = provider.signature_verification_algorithms;
    let verifier: Arc<dyn ServerCertVerifier> = match policy {
        TlsPolicy::Strict => {
            let mut roots = RootCertStore::empty();
            roots.add_parsable_certificates(
                webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned(),
            );
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
                .build()
                .map_err(|_| Error::new(ErrorKind::Transport))?
        }
        TlsPolicy::PinnedSha256(expected_sha256) => Arc::new(PinnedCertVerifier {
            expected_sha256,
            supported,
        }),
        TlsPolicy::InsecureLocal => Arc::new(InsecureLocalVerifier { supported }),
    };

    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(rustls::ALL_VERSIONS)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[derive(Debug)]
struct PinnedCertVerifier {
    expected_sha256: [u8; 32],
    supported: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let actual = leaf_cert_sha256(end_entity.as_ref());
        if bool::from(actual.ct_eq(&self.expected_sha256)) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::BadSignature,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_cert_handshake_signature(&self.supported, message, cert, dss, false)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_cert_handshake_signature(&self.supported, message, cert, dss, true)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

#[derive(Debug)]
struct InsecureLocalVerifier {
    supported: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for InsecureLocalVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_cert_handshake_signature(&self.supported, message, cert, dss, false)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_cert_handshake_signature(&self.supported, message, cert, dss, true)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

// ponytail: Tapo firmware (for example C225) serves X.509 v1 certificates over TLS 1.2 without a
// `[0] version` field, which `rustls::crypto::verify_tls12_signature` rejects in webpki's v3
// parser. Verifying against the leaf SPKI directly supports X.509 v1/v2/v3 uniformly.
fn verify_cert_handshake_signature(
    supported: &WebPkiSupportedAlgorithms,
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
    is_tls13: bool,
) -> Result<HandshakeSignatureValid, rustls::Error> {
    if is_tls13
        && matches!(
            dss.scheme,
            SignatureScheme::RSA_PKCS1_SHA1
                | SignatureScheme::RSA_PKCS1_SHA256
                | SignatureScheme::RSA_PKCS1_SHA384
                | SignatureScheme::RSA_PKCS1_SHA512
                | SignatureScheme::ECDSA_SHA1_Legacy
        )
    {
        return Err(PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into());
    }
    let Some(&(_, possible_algs)) = supported
        .mapping
        .iter()
        .find(|(scheme, _)| *scheme == dss.scheme)
    else {
        return Err(PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into());
    };
    let (spki_alg_id, spki_key) = extract_cert_spki(cert.as_ref())?;
    for alg in possible_algs {
        if alg.public_key_alg_id().as_ref() != spki_alg_id {
            continue;
        }
        if alg
            .verify_signature(spki_key, message, dss.signature())
            .is_ok()
        {
            return Ok(HandshakeSignatureValid::assertion());
        }
    }
    if !is_tls13
        && is_rsa_spki_alg_id(spki_alg_id)
        && verify_legacy_rsa1024_tls12_signature(dss.scheme, spki_key, message, dss.signature())
    {
        return Ok(HandshakeSignatureValid::assertion());
    }
    Err(rustls::Error::InvalidCertificate(
        CertificateError::BadSignature,
    ))
}

fn is_rsa_spki_alg_id(alg_id: &[u8]) -> bool {
    const RSA_OID_WITH_NULL: [u8; 13] = [
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
    ];
    const RSA_OID_NO_PARAMS: [u8; 11] = [
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01,
    ];
    alg_id == RSA_OID_WITH_NULL || alg_id == RSA_OID_NO_PARAMS
}

// ponytail: Tapo C225 firmware pairs its X.509 v1 cert with a 1024-bit RSA key over TLS 1.2.
// PinnedSha256 and InsecureLocal accept legacy 1024-bit RSA TLS 1.2 signatures via pure-Rust rsa.
fn verify_legacy_rsa1024_tls12_signature(
    scheme: SignatureScheme,
    spki_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> bool {
    use rsa::pkcs1::DecodeRsaPublicKey as _;
    use rsa::pkcs1v15::{Signature, VerifyingKey};
    use rsa::signature::Verifier as _;

    let Ok(public_key) = rsa::PublicKey::from_pkcs1_der(spki_key) else {
        return false;
    };
    let Ok(sig) = Signature::try_from(signature) else {
        return false;
    };
    match scheme {
        SignatureScheme::RSA_PKCS1_SHA512 => VerifyingKey::<sha2::Sha512>::new(public_key)
            .verify(message, &sig)
            .is_ok(),
        SignatureScheme::RSA_PKCS1_SHA256 => VerifyingKey::<Sha256>::new(public_key)
            .verify(message, &sig)
            .is_ok(),
        SignatureScheme::RSA_PKCS1_SHA1 => VerifyingKey::<sha1::Sha1>::new(public_key)
            .verify(message, &sig)
            .is_ok(),
        _ => false,
    }
}

fn extract_cert_spki(cert_der: &[u8]) -> Result<(&[u8], &[u8]), rustls::Error> {
    const MAX_CERT_DER_BYTES: usize = 64 * 1024;
    if cert_der.is_empty() || cert_der.len() > MAX_CERT_DER_BYTES {
        return Err(rustls::Error::InvalidCertificate(
            CertificateError::BadEncoding,
        ));
    }
    let mut outer = cert_der;
    let mut cert_seq = read_der_tlv(&mut outer, 0x30)?;
    if !outer.is_empty() {
        return Err(rustls::Error::InvalidCertificate(
            CertificateError::BadEncoding,
        ));
    }
    let mut tbs = read_der_tlv(&mut cert_seq, 0x30)?;
    if tbs.first().copied() == Some(0xA0) {
        let _ = read_der_tlv(&mut tbs, 0xA0)?;
    }
    for tag in [0x02_u8, 0x30, 0x30, 0x30, 0x30] {
        let _ = read_der_tlv(&mut tbs, tag)?;
    }
    let mut spki = read_der_tlv(&mut tbs, 0x30)?;
    let alg_id = read_der_tlv(&mut spki, 0x30)?;
    let key_bits = read_der_tlv(&mut spki, 0x03)?;
    if !spki.is_empty() || key_bits.is_empty() || key_bits[0] != 0x00 {
        return Err(rustls::Error::InvalidCertificate(
            CertificateError::BadEncoding,
        ));
    }
    Ok((alg_id, &key_bits[1..]))
}

fn read_der_tlv<'a>(input: &mut &'a [u8], expected_tag: u8) -> Result<&'a [u8], rustls::Error> {
    let bad = || rustls::Error::InvalidCertificate(CertificateError::BadEncoding);
    let (&tag, rest) = input.split_first().ok_or_else(bad)?;
    if tag != expected_tag {
        return Err(bad());
    }
    let (&len0, after_len0) = rest.split_first().ok_or_else(bad)?;
    let (len, body) = if len0 < 0x80 {
        (usize::from(len0), after_len0)
    } else {
        let count = usize::from(len0 & 0x7f);
        if count == 0 || count > 4 || after_len0.len() < count {
            return Err(bad());
        }
        let (len_bytes, tail) = after_len0.split_at(count);
        if len_bytes[0] == 0 {
            return Err(bad());
        }
        let mut acc = 0usize;
        for &byte in len_bytes {
            acc = (acc << 8) | usize::from(byte);
        }
        if acc < 0x80 {
            return Err(bad());
        }
        (acc, tail)
    };
    if body.len() < len {
        return Err(bad());
    }
    let (value, remaining) = body.split_at(len);
    *input = remaining;
    Ok(value)
}

#[cfg(feature = "ureq")]
pub(crate) mod connector {
    use std::fmt;
    use std::io::{Read, Write};
    use std::sync::Arc;

    use rustls::pki_types::ServerName;
    use rustls::{ClientConfig, ClientConnection, StreamOwned};
    use ureq::unversioned::transport::{
        Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
        TransportAdapter,
    };

    #[derive(Clone)]
    pub struct RustlsPolicyConnector(pub Arc<ClientConfig>);

    impl fmt::Debug for RustlsPolicyConnector {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter
                .debug_struct("RustlsPolicyConnector")
                .finish_non_exhaustive()
        }
    }

    impl<Inner: Transport> Connector<Inner> for RustlsPolicyConnector {
        type Out = Either<Inner, RustlsTransport>;

        fn connect(
            &self,
            details: &ConnectionDetails,
            chained: Option<Inner>,
        ) -> Result<Option<Self::Out>, ureq::Error> {
            let Some(transport) = chained else {
                return Ok(None);
            };
            if !details.needs_tls() || transport.is_tls() {
                return Ok(Some(Either::A(transport)));
            }
            let host = details
                .uri
                .host()
                .ok_or(ureq::Error::Tls("missing URI host for TLS"))?;
            let bare_host = host.trim_start_matches('[').trim_end_matches(']');
            let server_name = ServerName::try_from(bare_host.to_owned())
                .map_err(|_| ureq::Error::Tls("invalid TLS server name"))?;
            let mut conn = ClientConnection::new(Arc::clone(&self.0), server_name)
                .map_err(|err| ureq::Error::Other(Box::new(err)))?;
            let mut sock = TransportAdapter::new(transport.boxed(), details.current_time.clone());
            if !details.timeout.after.is_not_happening() {
                sock.set_timeout(details.timeout);
            }
            conn.complete_io(&mut sock)
                .map_err(map_handshake_io_error)?;
            let buffers = LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            );
            Ok(Some(Either::B(RustlsTransport {
                buffers,
                stream: StreamOwned { conn, sock },
            })))
        }
    }

    pub struct RustlsTransport {
        buffers: LazyBuffers,
        stream: StreamOwned<ClientConnection, TransportAdapter<Box<dyn Transport>>>,
    }

    impl fmt::Debug for RustlsTransport {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter
                .debug_struct("RustlsTransport")
                .finish_non_exhaustive()
        }
    }

    impl Transport for RustlsTransport {
        fn buffers(&mut self) -> &mut dyn Buffers {
            &mut self.buffers
        }

        fn transmit_output(
            &mut self,
            amount: usize,
            timeout: NextTimeout,
        ) -> Result<(), ureq::Error> {
            self.stream.get_mut().set_timeout(timeout);
            let output = &self.buffers.output()[..amount];
            self.stream.write_all(output)?;
            Ok(())
        }

        fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
            self.stream.get_mut().set_timeout(timeout);
            let input = self.buffers.input_append_buf();
            let amount = self.stream.read(input)?;
            self.buffers.input_appended(amount);
            Ok(amount > 0)
        }

        fn is_open(&mut self) -> bool {
            self.stream.get_mut().get_mut().is_open()
        }

        fn is_tls(&self) -> bool {
            true
        }
    }

    fn map_handshake_io_error(err: std::io::Error) -> ureq::Error {
        if let Some(inner) = err.get_ref()
            && inner.downcast_ref::<rustls::Error>().is_some()
        {
            let boxed = err.into_inner().expect("verified inner error exists");
            return ureq::Error::Other(boxed);
        }
        ureq::Error::Io(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs1::EncodeRsaPublicKey as _;
    use rsa::pkcs1v15::SigningKey;
    use rsa::signature::{SignatureEncoding as _, Signer as _};
    use rsa::{BoxedUint, PrivateKey};

    #[test]
    fn legacy_rsa1024_tls12_verifier_checks_sha1_sha256_and_sha512() {
        let mut p_bytes = [0_u8; 64];
        p_bytes[0] = 0xc0;
        p_bytes[61..64].copy_from_slice(&[1, 40, 153]);
        let mut q_bytes = [0_u8; 64];
        q_bytes[0] = 0xc0;
        q_bytes[61..64].copy_from_slice(&[9, 136, 19]);

        let p = BoxedUint::from_be_slice(&p_bytes, 512).unwrap();
        let q = BoxedUint::from_be_slice(&q_bytes, 512).unwrap();
        let private_key = PrivateKey::from_p_q(p, q, BoxedUint::from(65_537_u32)).unwrap();
        let spki_key = private_key.to_public_key().to_pkcs1_der().unwrap();
        let msg = b"tapo-c225-tls12-server-key-exchange";

        let sig_sha1 = SigningKey::<sha1::Sha1>::new(private_key.clone())
            .sign(msg)
            .to_vec();
        let sig_sha256 = SigningKey::<Sha256>::new(private_key.clone())
            .sign(msg)
            .to_vec();
        let sig_sha512 = SigningKey::<sha2::Sha512>::new(private_key)
            .sign(msg)
            .to_vec();

        for (scheme, sig) in [
            (SignatureScheme::RSA_PKCS1_SHA1, &sig_sha1),
            (SignatureScheme::RSA_PKCS1_SHA256, &sig_sha256),
            (SignatureScheme::RSA_PKCS1_SHA512, &sig_sha512),
        ] {
            assert!(verify_legacy_rsa1024_tls12_signature(
                scheme,
                spki_key.as_bytes(),
                msg,
                sig,
            ));
            assert!(!verify_legacy_rsa1024_tls12_signature(
                scheme,
                spki_key.as_bytes(),
                b"tampered-handshake",
                sig,
            ));
        }
        assert!(!verify_legacy_rsa1024_tls12_signature(
            SignatureScheme::RSA_PSS_SHA256,
            spki_key.as_bytes(),
            msg,
            &sig_sha256,
        ));
    }
}
