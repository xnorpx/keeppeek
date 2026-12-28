//! Synchronous SOAP transport contract and typed XML request helper.

use std::fmt;

/// Classifies failures returned by an ONVIF SOAP transport exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Serialization(String),
    Deserialization(String),
    Authorization(String),
    Redirection(String),
    Connection(String),
    Timeout(String),
    Protocol(String),
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Serialization(msg) => write!(f, "Serialization failed: {msg}"),
            Self::Deserialization(msg) => write!(f, "Deserialization failed: {msg}"),
            Self::Authorization(msg) => write!(f, "Authorization failed: {msg}"),
            Self::Redirection(msg) => write!(f, "Redirection error: {msg}"),
            Self::Connection(msg) => write!(f, "Connection error: {msg}"),
            Self::Timeout(msg) => write!(f, "Timeout occurred: {msg}"),
            Self::Protocol(msg) => write!(f, "Protocol error: {msg}"),
            Self::Other(msg) => write!(f, "Other: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for String {
    fn from(error: Error) -> Self {
        error.to_string()
    }
}

/// Sends a SOAP body payload and returns the unwrapped response body XML.
pub trait Transport {
    /// Executes one blocking SOAP exchange.
    ///
    /// # Errors
    /// Returns transport, authentication, redirect, timeout, or protocol errors.
    fn request(&self, message: &str) -> Result<String, Error>;
}

/// Serializes an ONVIF request or payload into XML without proc macros.
pub trait XmlSerialize {
    /// Encodes `self` into an XML string.
    ///
    /// # Errors
    /// Returns a description when XML encoding fails.
    fn to_xml(&self) -> Result<String, String>;
}

/// Deserializes an ONVIF response or payload from XML without proc macros.
pub trait XmlDeserialize: Sized {
    /// Parses `Self` from an XML string.
    ///
    /// # Errors
    /// Returns a description when XML structure or scalar values are invalid.
    fn from_xml(xml: &str) -> Result<Self, String>;
}

/// Serializes `request`, executes it over `transport`, and parses the XML response.
///
/// # Errors
/// Returns [`Error::Serialization`], any transport [`Error`], or [`Error::Deserialization`].
pub fn request<T: Transport, R: XmlSerialize, S: XmlDeserialize>(
    transport: &T,
    request: &R,
) -> Result<S, Error> {
    let encoded = request.to_xml().map_err(Error::Serialization)?;
    let payload = strip_xml_declaration(&encoded);
    let response = transport.request(payload)?;
    S::from_xml(&response).map_err(Error::Deserialization)
}

fn strip_xml_declaration(xml: &str) -> &str {
    let trimmed = xml.trim_start();
    if trimmed.starts_with("<?")
        && let Some((_, rest)) = trimmed.split_once("?>")
    {
        return rest;
    }
    xml
}

#[cfg(test)]
mod tests {
    use super::strip_xml_declaration;

    #[test]
    fn strips_optional_xml_declaration() {
        assert_eq!(
            strip_xml_declaration(r#"<?xml version="1.0" encoding="utf-8"?><element />"#),
            "<element />"
        );
        assert_eq!(strip_xml_declaration("<element />"), "<element />");
    }
}
