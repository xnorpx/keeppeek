use p256::ecdsa::{DerSignature, SigningKey, signature::Signer as _};
use p256::elliptic_curve::Generate as _;
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use rcgen::{
    Certificate, CertificateParams, KeyIdMethod, PKCS_ECDSA_P256_SHA256, PublicKeyData,
    SerialNumber, SignatureAlgorithm, SigningKey as RcgenSigningKey,
};

use crate::crypto::sha256_bytes;

/// Pure-Rust ECDSA P-256 signing key implementing [`rcgen::SigningKey`].
pub struct P256CertKey {
    signing_key: SigningKey,
    public_sec1: Vec<u8>,
    pkcs8_der: Vec<u8>,
    pkcs8_pem: String,
}

impl std::fmt::Debug for P256CertKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("P256CertKey")
            .finish_non_exhaustive()
    }
}

impl P256CertKey {
    /// Generates a fresh random ECDSA P-256 certificate signing key.
    ///
    /// # Errors
    /// Returns an error if PKCS#8 serialization fails.
    pub fn generate() -> anyhow::Result<Self> {
        let signing_key = SigningKey::generate();
        let public_sec1 = signing_key
            .verifying_key()
            .to_sec1_point(false)
            .as_bytes()
            .to_vec();
        let pkcs8_der = signing_key.to_pkcs8_der()?.as_bytes().to_vec();
        let pkcs8_pem = signing_key.to_pkcs8_pem(LineEnding::LF)?.to_string();
        Ok(Self {
            signing_key,
            public_sec1,
            pkcs8_der,
            pkcs8_pem,
        })
    }

    /// Returns the PKCS#8 DER-encoded private key bytes.
    #[must_use]
    pub fn pkcs8_der(&self) -> &[u8] {
        &self.pkcs8_der
    }

    /// Returns the PKCS#8 PEM-encoded private key text.
    #[must_use]
    pub fn pkcs8_pem(&self) -> &str {
        &self.pkcs8_pem
    }

    /// Populates `serial_number` and SHA-256 `key_identifier_method` on `params`
    /// for `rcgen` builds without the `crypto` feature.
    pub fn prepare_params(&self, params: &mut CertificateParams) {
        if params.serial_number.is_none() {
            let digest = sha256_bytes(&self.public_sec1);
            let mut serial = digest[..20].to_vec();
            serial[0] = (serial[0] & 0x7f) | 0x01;
            params.serial_number = Some(SerialNumber::from(serial));
        }
        let spki_digest = sha256_bytes(&self.subject_public_key_info());
        params.key_identifier_method = KeyIdMethod::PreSpecified(spki_digest.to_vec());
    }
}

impl PublicKeyData for P256CertKey {
    fn der_bytes(&self) -> &[u8] {
        &self.public_sec1
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_ECDSA_P256_SHA256
    }
}

impl RcgenSigningKey for P256CertKey {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        let sig: DerSignature = self.signing_key.sign(msg);
        Ok(sig.as_bytes().to_vec())
    }
}

/// Generates a self-signed X.509 certificate and ECDSA P-256 key for `subject_alt_names`.
///
/// # Errors
/// Returns an error if `subject_alt_names` is invalid or certificate signing fails.
pub fn generate_self_signed_p256(
    subject_alt_names: impl Into<Vec<String>>,
) -> anyhow::Result<(Certificate, P256CertKey)> {
    let key = P256CertKey::generate()?;
    let mut params = CertificateParams::new(subject_alt_names)?;
    key.prepare_params(&mut params);
    let cert = params.self_signed(&key)?;
    Ok((cert, key))
}
