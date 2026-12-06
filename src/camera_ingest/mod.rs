//! Local FTP/SMTP push ingest for battery and standalone IP cameras.

mod auth;
mod config;
mod events;
mod ftp;
mod mp4_ingest;
mod runtime;
mod smtp;
mod snapshot;

#[cfg(test)]
mod tests;

#[doc(inline)]
pub use config::{Config, FtpConfig, IngestProtocol, SmtpConfig, SourceConfig};
pub(crate) use config::{remove_camera_source, validate_raw_secrets};
pub(crate) use runtime::Runtime;
#[doc(inline)]
pub use runtime::WakeRegistry;
