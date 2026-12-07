//! Validated, zeroized, and debug-redacted credential types for Tapo protocols.

use std::fmt;

use zeroize::Zeroizing;

use crate::error::{Error, ErrorKind};

const CREDENTIAL_FIELD_BYTES_MAX: usize = 1024;
const MD5_HEX_LEN: usize = 32;
const SHA256_HEX_LEN: usize = 64;

/// Camera Account credentials used for legacy HTTPS control and RTSP/ONVIF.
#[derive(Clone)]
pub struct CameraCredentials {
    username: Zeroizing<String>,
    password: Zeroizing<String>,
}

impl CameraCredentials {
    /// Constructs validated camera account credentials.
    ///
    /// Rejects empty fields, control characters, fields exceeding 1024 bytes, and the
    /// insecure `"none"` username associated with CVE-2022-37255.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] if validation fails.
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Result<Self, Error> {
        let username = validate_username(username.into())?;
        let password = validate_secret_text(password.into())?;
        Ok(Self { username, password })
    }

    /// Returns the validated camera username.
    #[must_use]
    pub fn username(&self) -> &str {
        &self.username
    }

    /// Returns the camera password for local cryptographic derivation.
    #[must_use]
    pub fn password(&self) -> &str {
        &self.password
    }
}

impl fmt::Debug for CameraCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CameraCredentials([REDACTED])")
    }
}

/// TP-Link cloud/KLAP account credentials used by KLAP v1 and v2 devices.
#[derive(Clone)]
pub struct KlapCredentials {
    email: Zeroizing<String>,
    password: Zeroizing<String>,
}

impl KlapCredentials {
    /// Constructs validated KLAP account credentials.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] if email or password is empty, `"none"`,
    /// oversized, or contains ASCII control characters.
    pub fn new(email: impl Into<String>, password: impl Into<String>) -> Result<Self, Error> {
        let email = validate_username(email.into())?;
        let password = validate_secret_text(password.into())?;
        Ok(Self { email, password })
    }

    /// Returns the validated TP-Link account email or username.
    #[must_use]
    pub fn email(&self) -> &str {
        &self.email
    }

    /// Returns the KLAP password for local key derivation.
    #[must_use]
    pub fn password(&self) -> &str {
        &self.password
    }
}

impl fmt::Debug for KlapCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("KlapCredentials([REDACTED])")
    }
}

/// Typed port 8800 media secret supporting raw passwords or pre-derived digests.
#[derive(Clone)]
pub enum MediaSecret {
    /// Plaintext TP-Link account password, hashed locally on demand.
    Raw(Zeroizing<String>),
    /// Pre-derived 32-character hexadecimal MD5 password digest.
    Md5Hex(Zeroizing<String>),
    /// Pre-derived 64-character hexadecimal SHA-256 password digest.
    Sha256Hex(Zeroizing<String>),
}

impl MediaSecret {
    /// Validates a raw media password.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] when empty, oversized, or containing control bytes.
    pub fn raw(password: impl Into<String>) -> Result<Self, Error> {
        Ok(Self::Raw(validate_secret_text(password.into())?))
    }

    /// Validates a 32-character hexadecimal MD5 digest and normalizes it to uppercase.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] if the string is not exactly 32 hex characters.
    pub fn md5_hex(hex: impl AsRef<str>) -> Result<Self, Error> {
        Ok(Self::Md5Hex(validate_exact_hex(hex.as_ref(), MD5_HEX_LEN)?))
    }

    /// Validates a 64-character hexadecimal SHA-256 digest and normalizes it to uppercase.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] if the string is not exactly 64 hex characters.
    pub fn sha256_hex(hex: impl AsRef<str>) -> Result<Self, Error> {
        Ok(Self::Sha256Hex(validate_exact_hex(
            hex.as_ref(),
            SHA256_HEX_LEN,
        )?))
    }
}

impl fmt::Debug for MediaSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Raw(_) => formatter.write_str("MediaSecret::Raw([REDACTED])"),
            Self::Md5Hex(_) => formatter.write_str("MediaSecret::Md5Hex([REDACTED])"),
            Self::Sha256Hex(_) => formatter.write_str("MediaSecret::Sha256Hex([REDACTED])"),
        }
    }
}

/// Username and typed media secret for TCP 8800 Digest and Key-Exchange sessions.
#[derive(Clone)]
pub struct MediaCredentials {
    username: Zeroizing<String>,
    secret: MediaSecret,
}

impl MediaCredentials {
    /// Creates validated TCP 8800 media credentials.
    ///
    /// Rejects empty usernames and the CVE-2022-37255 `"none"` bypass username.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] when `username` is invalid.
    pub fn new(username: impl Into<String>, secret: MediaSecret) -> Result<Self, Error> {
        let username = validate_username(username.into())?;
        Ok(Self { username, secret })
    }

    /// Creates media credentials with the standard `"admin"` Digest username.
    #[must_use]
    pub fn admin(secret: MediaSecret) -> Self {
        Self {
            username: Zeroizing::new("admin".to_owned()),
            secret,
        }
    }

    /// Returns the validated Digest username.
    #[must_use]
    pub fn username(&self) -> &str {
        &self.username
    }

    /// Returns the typed media secret.
    #[must_use]
    pub const fn secret(&self) -> &MediaSecret {
        &self.secret
    }
}

impl fmt::Debug for MediaCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MediaCredentials")
            .field("secret", &self.secret)
            .finish_non_exhaustive()
    }
}

fn validate_username(raw: String) -> Result<Zeroizing<String>, Error> {
    let checked = validate_secret_text(raw)?;
    if checked.eq_ignore_ascii_case("none")
        || checked
            .bytes()
            .any(|byte| matches!(byte, b'"' | b'\\' | b':'))
    {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(checked)
}

fn validate_secret_text(raw: String) -> Result<Zeroizing<String>, Error> {
    if raw.is_empty()
        || raw.len() > CREDENTIAL_FIELD_BYTES_MAX
        || raw.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(Zeroizing::new(raw))
}

fn validate_exact_hex(raw: &str, expected_len: usize) -> Result<Zeroizing<String>, Error> {
    assert!(
        expected_len == MD5_HEX_LEN || expected_len == SHA256_HEX_LEN,
        "hex digest length must be 32 or 64"
    );
    if raw.len() != expected_len || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(Zeroizing::new(raw.to_ascii_uppercase()))
}
