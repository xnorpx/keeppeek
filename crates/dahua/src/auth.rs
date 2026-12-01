use std::fmt;

use digest_auth::{AuthContext, HttpMethod, WwwAuthenticateHeader};

use crate::error::{Error, Kind};
use crate::request::{Method, Request};

const AUTH_HEADER_SIZE_BYTES_MAX: usize = 8192;
const AUTH_FIELD_SIZE_BYTES_MAX: usize = 1024;

/// Camera credentials whose diagnostic formatting never reveals username or password.
pub struct Credentials {
    username: String,
    password: String,
}

impl Credentials {
    /// Stores credentials for later validation by [`Session::new`].
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
        }
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Credentials([REDACTED])")
    }
}

/// Wire-ready `Authorization` header value with redacted diagnostic output.
pub struct Authorization(String);

impl Authorization {
    /// Exposes the sensitive header value solely for transmission to the target device.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Authorization {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Authorization([REDACTED])")
    }
}

enum Challenge {
    Digest(WwwAuthenticateHeader),
    Basic,
}

/// Per-origin authentication state driven by supplied challenges and caller nonces.
pub struct Session {
    credentials: Credentials,
    challenge: Option<Challenge>,
    allow_basic_auth: bool,
}

impl Session {
    /// Creates an authentication session with Basic authentication disabled by default.
    ///
    /// # Errors
    /// Rejects empty usernames, unsafe header characters, and fields over 1 KiB.
    pub fn new(credentials: Credentials) -> Result<Self, Error> {
        Self::with_basic_auth(credentials, false)
    }

    /// Creates an authentication session with an explicit Basic authentication policy.
    ///
    /// Basic authentication is only used when explicitly challenged by the peer and
    /// `allow_basic_auth` is `true`.
    ///
    /// # Errors
    /// Rejects empty usernames, unsafe header characters, and fields over 1 KiB.
    pub fn with_basic_auth(
        credentials: Credentials,
        allow_basic_auth: bool,
    ) -> Result<Self, Error> {
        if credentials.username.is_empty()
            || !quoted_value_is_safe(&credentials.username)
            || credentials.password.len() > AUTH_FIELD_SIZE_BYTES_MAX
            || credentials
                .password
                .bytes()
                .any(|byte| byte.is_ascii_control())
        {
            return Err(Error::new(Kind::InvalidInput));
        }
        Ok(Self {
            credentials,
            challenge: None,
            allow_basic_auth,
        })
    }

    /// Reports whether fallback Basic authentication is permitted when challenged.
    pub const fn allow_basic_auth(&self) -> bool {
        self.allow_basic_auth
    }

    /// Installs a `WWW-Authenticate` challenge and reports whether it was marked stale.
    ///
    /// Clears any prior challenge state before validating the new header.
    ///
    /// # Errors
    /// Rejects disallowed Basic challenges, malformed Digest parameters, and oversized headers.
    pub fn handle_challenge(&mut self, header: impl AsRef<str>) -> Result<bool, Error> {
        self.challenge = None;
        let header = header.as_ref();
        if header.len() > AUTH_HEADER_SIZE_BYTES_MAX
            || header.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(Error::new(Kind::Authentication));
        }
        let (scheme, parameters) = header
            .split_once(' ')
            .ok_or_else(|| Error::new(Kind::Authentication))?;
        if scheme.eq_ignore_ascii_case("Digest") {
            let challenge = digest_auth::parse(parameters)?;
            if challenge.nonce.is_empty()
                || !quoted_value_is_safe(&challenge.realm)
                || !quoted_value_is_safe(&challenge.nonce)
                || challenge
                    .opaque
                    .as_deref()
                    .is_some_and(|value| !quoted_value_is_safe(value))
            {
                return Err(Error::new(Kind::Authentication));
            }
            let stale = challenge.stale;
            self.challenge = Some(Challenge::Digest(challenge));
            return Ok(stale);
        }
        if scheme.eq_ignore_ascii_case("Basic") {
            if !self.allow_basic_auth {
                return Err(Error::new(Kind::Authentication));
            }
            self.challenge = Some(Challenge::Basic);
            return Ok(false);
        }
        Err(Error::new(Kind::Authentication))
    }

    /// Signs a request using the installed challenge and caller-supplied client nonce.
    ///
    /// Returns `Ok(None)` before any challenge has been installed.
    ///
    /// # Errors
    /// Rejects unsafe or empty client nonces, exhausted nonce counts, and colons in Basic usernames.
    pub fn authorization(
        &mut self,
        request: &Request,
        client_nonce: impl AsRef<str>,
    ) -> Result<Option<Authorization>, Error> {
        let Some(challenge) = self.challenge.as_mut() else {
            return Ok(None);
        };
        match challenge {
            Challenge::Basic => {
                if self.credentials.username.contains(':') {
                    return Err(Error::new(Kind::Authentication));
                }
                let raw = format!(
                    "{}:{}",
                    self.credentials.username, self.credentials.password
                );
                Ok(Some(Authorization(format!(
                    "Basic {}",
                    encode_base64(raw.as_bytes())
                ))))
            }
            Challenge::Digest(challenge) => {
                let client_nonce = client_nonce.as_ref();
                if client_nonce.is_empty()
                    || !quoted_value_is_safe(client_nonce)
                    || challenge.nc == u32::MAX
                {
                    return Err(Error::new(Kind::Authentication));
                }
                let method = match request.method() {
                    Method::Get => HttpMethod::GET,
                    Method::Put => HttpMethod::PUT,
                    Method::Post => HttpMethod::POST,
                    Method::Delete => HttpMethod::DELETE,
                };
                let mut context = AuthContext::new_with_method(
                    self.credentials.username.as_str(),
                    self.credentials.password.as_str(),
                    request.resource(),
                    Some(request.body()),
                    method,
                );
                context.set_custom_cnonce(client_nonce);
                Ok(Some(Authorization(
                    challenge.respond(&context)?.to_string(),
                )))
            }
        }
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Session")
            .field("has_challenge", &self.challenge.is_some())
            .field("allow_basic_auth", &self.allow_basic_auth)
            .finish_non_exhaustive()
    }
}

fn quoted_value_is_safe(value: &str) -> bool {
    value.len() <= AUTH_FIELD_SIZE_BYTES_MAX
        && !value
            .bytes()
            .any(|byte| byte.is_ascii_control() || matches!(byte, b'"' | b'\\'))
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        output.push(char::from(TABLE[((triple >> 18) & 0x3f) as usize]));
        output.push(char::from(TABLE[((triple >> 12) & 0x3f) as usize]));
        output.push(if chunk.len() > 1 {
            char::from(TABLE[((triple >> 6) & 0x3f) as usize])
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            char::from(TABLE[(triple & 0x3f) as usize])
        } else {
            '='
        });
    }
    output
}
