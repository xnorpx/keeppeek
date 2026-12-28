//! Bounded RFC 7235 challenge parsing plus Basic (RFC 7617) and Digest (RFC 7616) responses.

use std::borrow::Cow;
use std::fmt::Write as _;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use md5::Md5;
use rand::RngExt as _;
use sha2::{Digest as _, Sha256};

use crate::rtsp::table::is_tchar;

const MAX_CHALLENGES: usize = 16;
const MAX_CHALLENGE_PARAMS: usize = 32;
const MAX_HEADER_BYTES: usize = 8_192;

const _: () = {
    assert!(MAX_CHALLENGES > 0);
    assert!(MAX_CHALLENGE_PARAMS > 0);
    assert!(MAX_HEADER_BYTES > 0);
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParamValue<'a> {
    unescaped: Cow<'a, str>,
}

impl<'a> ParamValue<'a> {
    pub(super) fn unescaped(&self) -> &str {
        &self.unescaped
    }

    pub(super) fn as_escaped(&self) -> Cow<'_, str> {
        escape_quoted(&self.unescaped)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Challenge<'a> {
    pub scheme: &'a str,
    pub params: Vec<(&'a str, ParamValue<'a>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ParseError;

pub(super) struct PasswordParams<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub uri: &'a str,
    pub method: &'a str,
    pub body: Option<&'a [u8]>,
}

#[derive(Clone, Debug)]
pub(super) enum PasswordClient {
    Basic,
    Digest(DigestClient),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DigestAlgorithm {
    Md5,
    Md5Sess,
    Sha256,
    Sha256Sess,
}

impl DigestAlgorithm {
    fn parse(raw: &str) -> Option<Self> {
        if raw.eq_ignore_ascii_case("MD5") {
            Some(Self::Md5)
        } else if raw.eq_ignore_ascii_case("MD5-sess") {
            Some(Self::Md5Sess)
        } else if raw.eq_ignore_ascii_case("SHA-256") {
            Some(Self::Sha256)
        } else if raw.eq_ignore_ascii_case("SHA-256-sess") {
            Some(Self::Sha256Sess)
        } else {
            None
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Md5 => "MD5",
            Self::Md5Sess => "MD5-sess",
            Self::Sha256 => "SHA-256",
            Self::Sha256Sess => "SHA-256-sess",
        }
    }

    fn hash_hex(self, bytes: &[u8]) -> String {
        match self {
            Self::Md5 | Self::Md5Sess => hex::encode(Md5::digest(bytes)),
            Self::Sha256 | Self::Sha256Sess => hex::encode(Sha256::digest(bytes)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DigestQop {
    Auth,
    AuthInt,
}

impl DigestQop {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::AuthInt => "auth-int",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct DigestClient {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    algorithm: DigestAlgorithm,
    algorithm_explicit: bool,
    qop: Option<DigestQop>,
    nc: u32,
    cnonce: String,
}

impl TryFrom<&str> for PasswordClient {
    type Error = ParseError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let challenges = parse_challenges(value)?;
        let mut basic_available = false;
        for challenge in &challenges {
            if challenge.scheme.eq_ignore_ascii_case("Digest")
                && let Ok(digest) = DigestClient::from_challenge(challenge)
            {
                return Ok(Self::Digest(digest));
            }
            if challenge.scheme.eq_ignore_ascii_case("Basic") {
                basic_available = true;
            }
        }
        if basic_available {
            Ok(Self::Basic)
        } else {
            Err(ParseError)
        }
    }
}

impl PasswordClient {
    pub(super) fn respond(&mut self, params: &PasswordParams<'_>) -> Result<String, ParseError> {
        if has_forbidden_header_chars(params.username)
            || has_forbidden_header_chars(params.password)
            || has_forbidden_header_chars(params.uri)
            || params.method.is_empty()
            || !params.method.bytes().all(is_tchar)
        {
            return Err(ParseError);
        }
        match self {
            Self::Basic => {
                if params.username.contains(':') {
                    return Err(ParseError);
                }
                let raw = format!("{}:{}", params.username, params.password);
                Ok(format!("Basic {}", STANDARD.encode(raw.as_bytes())))
            }
            Self::Digest(digest) => digest.respond(params),
        }
    }
}

impl DigestClient {
    fn from_challenge(challenge: &Challenge<'_>) -> Result<Self, ParseError> {
        let mut realm = None;
        let mut nonce = None;
        let mut opaque = None;
        let mut algorithm = DigestAlgorithm::Md5;
        let mut algorithm_explicit = false;
        let mut qop = None;
        let mut saw_qop = false;

        for (key, value) in &challenge.params {
            let val = value.unescaped();
            if has_forbidden_header_chars(val) {
                return Err(ParseError);
            }
            if key.eq_ignore_ascii_case("realm") {
                realm = Some(val.to_owned());
            } else if key.eq_ignore_ascii_case("nonce") {
                nonce = Some(val.to_owned());
            } else if key.eq_ignore_ascii_case("opaque") {
                opaque = Some(val.to_owned());
            } else if key.eq_ignore_ascii_case("algorithm") {
                algorithm = DigestAlgorithm::parse(val).ok_or(ParseError)?;
                algorithm_explicit = true;
            } else if key.eq_ignore_ascii_case("qop") {
                saw_qop = true;
                for option in val.split(',').map(str::trim) {
                    if option == "auth" {
                        qop = Some(DigestQop::Auth);
                        break;
                    }
                    if option == "auth-int" && qop.is_none() {
                        qop = Some(DigestQop::AuthInt);
                    }
                }
            }
        }
        if saw_qop && qop.is_none() {
            return Err(ParseError);
        }
        let mut random_bytes = [0_u8; 8];
        rand::rng().fill(&mut random_bytes);
        Ok(Self {
            realm: realm.ok_or(ParseError)?,
            nonce: nonce.ok_or(ParseError)?,
            opaque,
            algorithm,
            algorithm_explicit,
            qop,
            nc: 0,
            cnonce: hex::encode(random_bytes),
        })
    }

    fn respond(&mut self, params: &PasswordParams<'_>) -> Result<String, ParseError> {
        self.nc = self.nc.checked_add(1).ok_or(ParseError)?;
        let nc_hex = format!("{:08x}", self.nc);

        let ha1_base = self
            .algorithm
            .hash_hex(format!("{}:{}:{}", params.username, self.realm, params.password).as_bytes());
        let ha1 = match self.algorithm {
            DigestAlgorithm::Md5 | DigestAlgorithm::Sha256 => ha1_base,
            DigestAlgorithm::Md5Sess | DigestAlgorithm::Sha256Sess => self
                .algorithm
                .hash_hex(format!("{ha1_base}:{}:{}", self.nonce, self.cnonce).as_bytes()),
        };

        let ha2 = match self.qop {
            None | Some(DigestQop::Auth) => self
                .algorithm
                .hash_hex(format!("{}:{}", params.method, params.uri).as_bytes()),
            Some(DigestQop::AuthInt) => {
                let body = params.body.ok_or(ParseError)?;
                let body_hash = self.algorithm.hash_hex(body);
                self.algorithm
                    .hash_hex(format!("{}:{}:{body_hash}", params.method, params.uri).as_bytes())
            }
        };

        let response_hex = match self.qop {
            Some(qop) => self.algorithm.hash_hex(
                format!(
                    "{ha1}:{}:{nc_hex}:{}:{}:{ha2}",
                    self.nonce,
                    self.cnonce,
                    qop.as_str()
                )
                .as_bytes(),
            ),
            None => self
                .algorithm
                .hash_hex(format!("{ha1}:{}:{ha2}", self.nonce).as_bytes()),
        };

        let mut out = String::with_capacity(256);
        let _ = write!(
            out,
            "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{}\", response=\"{response_hex}\"",
            escape_quoted(params.username),
            escape_quoted(&self.realm),
            escape_quoted(&self.nonce),
            escape_quoted(params.uri),
        );
        if self.algorithm_explicit {
            let _ = write!(out, ", algorithm={}", self.algorithm.as_str());
        }
        if let Some(opaque) = &self.opaque {
            let _ = write!(out, ", opaque=\"{}\"", escape_quoted(opaque));
        }
        if let Some(qop) = self.qop {
            let _ = write!(
                out,
                ", qop={}, nc={nc_hex}, cnonce=\"{}\"",
                qop.as_str(),
                self.cnonce
            );
        }
        Ok(out)
    }
}

pub(super) fn parse_challenges(input: &str) -> Result<Vec<Challenge<'_>>, ParseError> {
    if input.len() > MAX_HEADER_BYTES {
        return Err(ParseError);
    }
    let mut cursor = skip_ows_and_commas(input);
    if cursor.is_empty() {
        return Err(ParseError);
    }
    let (first_scheme, rest) = take_token(cursor).ok_or(ParseError)?;
    cursor = rest;

    let mut challenges = Vec::new();
    let mut current = Challenge {
        scheme: first_scheme,
        params: Vec::new(),
    };

    while !cursor.is_empty() {
        if cursor.starts_with(',') {
            cursor = skip_ows_and_commas(cursor);
            if cursor.is_empty() {
                break;
            }
        } else {
            let trimmed = skip_ows(cursor);
            if trimmed.len() == cursor.len() {
                return Err(ParseError);
            }
            cursor = trimmed;
            if cursor.is_empty() {
                break;
            }
            if cursor.starts_with(',') {
                cursor = skip_ows_and_commas(cursor);
                if cursor.is_empty() {
                    break;
                }
            }
        }

        let (tok, after_tok) = take_token(cursor).ok_or(ParseError)?;
        let after_tok_ows = skip_ows(after_tok);
        if let Some(after_eq) = after_tok_ows.strip_prefix('=') {
            if current.params.len() >= MAX_CHALLENGE_PARAMS {
                return Err(ParseError);
            }
            let val_start = skip_ows(after_eq);
            if current.params.is_empty() && after_eq.is_empty() {
                // Token68 challenge (e.g. `Bearer abcd=`). Ignore raw token68 value and advance.
                cursor = skip_ows(after_tok_ows.trim_start_matches('='));
            } else {
                let (val, after_val) = take_param_value(val_start)?;
                current.params.push((tok, val));
                cursor = skip_ows(after_val);
            }
            if !cursor.is_empty() && !cursor.starts_with(',') {
                return Err(ParseError);
            }
        } else if current.params.is_empty() && after_tok.starts_with('=') {
            return Err(ParseError);
        } else {
            if challenges.len() >= MAX_CHALLENGES {
                return Err(ParseError);
            }
            challenges.push(current);
            current = Challenge {
                scheme: tok,
                params: Vec::new(),
            };
            cursor = after_tok;
        }
    }

    if challenges.len() >= MAX_CHALLENGES {
        return Err(ParseError);
    }
    challenges.push(current);
    Ok(challenges)
}

fn skip_ows(s: &str) -> &str {
    s.trim_start_matches([' ', '\t'])
}

fn skip_ows_and_commas(mut s: &str) -> &str {
    loop {
        let next = s.trim_start_matches([' ', '\t', ',']);
        if next.len() == s.len() {
            return s;
        }
        s = next;
    }
}

fn take_token(s: &str) -> Option<(&str, &str)> {
    let end = s.bytes().position(|b| !is_tchar(b)).unwrap_or(s.len());
    if end == 0 {
        None
    } else {
        Some(s.split_at(end))
    }
}

fn take_param_value(s: &str) -> Result<(ParamValue<'_>, &str), ParseError> {
    if let Some(after_open) = s.strip_prefix('"') {
        let mut unescaped = String::new();
        let mut has_escape = false;
        let bytes = after_open.as_bytes();
        let mut idx = 0;
        while idx < bytes.len() {
            match bytes[idx] {
                b'"' => {
                    let cow = if has_escape {
                        Cow::Owned(unescaped)
                    } else {
                        Cow::Borrowed(&after_open[..idx])
                    };
                    return Ok((ParamValue { unescaped: cow }, &after_open[idx + 1..]));
                }
                b'\\' => {
                    idx += 1;
                    if idx >= bytes.len() {
                        return Err(ParseError);
                    }
                    if !has_escape {
                        unescaped.push_str(&after_open[..idx - 1]);
                        has_escape = true;
                    }
                    let ch = after_open[idx..].chars().next().ok_or(ParseError)?;
                    if !is_quoted_pair_char(ch) {
                        return Err(ParseError);
                    }
                    unescaped.push(ch);
                    idx += ch.len_utf8();
                }
                b if b < 0x20 && b != b'\t' || b == 0x7f => return Err(ParseError),
                _ => {
                    let ch = after_open[idx..].chars().next().ok_or(ParseError)?;
                    if has_escape {
                        unescaped.push(ch);
                    }
                    idx += ch.len_utf8();
                }
            }
        }
        Err(ParseError)
    } else {
        let (tok, rest) = take_token(s).ok_or(ParseError)?;
        Ok((
            ParamValue {
                unescaped: Cow::Borrowed(tok),
            },
            rest,
        ))
    }
}

const fn is_quoted_pair_char(ch: char) -> bool {
    ch == '\t' || ch == ' ' || (ch >= '\x21' && ch != '\x7f')
}

fn has_forbidden_header_chars(s: &str) -> bool {
    s.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
}

fn escape_quoted(s: &str) -> Cow<'_, str> {
    if s.contains(['\\', '"']) {
        let mut out = String::with_capacity(s.len() + 4);
        for ch in s.chars() {
            if matches!(ch, '\\' | '"') {
                out.push('\\');
            }
            out.push(ch);
        }
        Cow::Owned(out)
    } else {
        Cow::Borrowed(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc2617_md5_digest_vector_matches() {
        let challenge = concat!(
            r#"Digest realm="testrealm@host.com", "#,
            r#"qop="auth,auth-int", "#,
            r#"nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", "#,
            r#"opaque="5ccc069c403ebaf9f0171e9517f40e41""#
        );
        let Ok(PasswordClient::Digest(mut digest)) = PasswordClient::try_from(challenge) else {
            panic!("expected Digest client");
        };
        digest.cnonce = "0a4f113b".to_owned();
        let header = digest
            .respond(&PasswordParams {
                username: "Mufasa",
                password: "Circle Of Life",
                uri: "/dir/index.html",
                method: "GET",
                body: Some(&[]),
            })
            .unwrap();
        assert!(header.contains(r#"response="6629fae49393a05397450978507c4ef1""#));
        assert!(header.contains("nc=00000001"));
        assert!(header.contains("qop=auth"));
    }

    #[test]
    fn basic_and_sha256_challenges_and_malformed_inputs_behave_safely() {
        let mut basic = PasswordClient::try_from(r#"Basic realm="Cam""#).unwrap();
        let auth = basic
            .respond(&PasswordParams {
                username: "admin",
                password: "secret",
                uri: "rtsp://127.0.0.1/main",
                method: "DESCRIBE",
                body: Some(&[]),
            })
            .unwrap();
        assert_eq!(auth, "Basic YWRtaW46c2VjcmV0");

        let multi = r#"Basic realm="Cam", Digest realm="Cam", nonce="abc123", algorithm=SHA-256, qop="auth""#;
        let mut client = PasswordClient::try_from(multi).unwrap();
        let sha_header = client
            .respond(&PasswordParams {
                username: "admin",
                password: "secret",
                uri: "rtsp://127.0.0.1/main",
                method: "DESCRIBE",
                body: Some(&[]),
            })
            .unwrap();
        assert!(sha_header.starts_with("Digest "));
        assert!(sha_header.contains("algorithm=SHA-256"));

        assert!(parse_challenges(r#"Digest realm="unterminated, nonce="x""#).is_err());
        assert!(parse_challenges(r#"Digest realm="cam" nonce="x""#).is_err());
    }
}
