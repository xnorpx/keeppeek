//! Compact ONVIF SOAP schema types and `quick-xml` serializers.

pub mod b_2;
#[cfg(feature = "devicemgmt")]
pub mod devicemgmt;
#[cfg(feature = "event")]
pub mod event;
#[cfg(feature = "media")]
pub mod media;
pub mod onvif;
#[cfg(feature = "ptz")]
pub mod ptz;
pub mod soap_envelope;
pub mod transport;
pub mod ws_addr;
pub mod ws_discovery;
pub mod xsd;

mod xml;

#[cfg(test)]
mod tests;
