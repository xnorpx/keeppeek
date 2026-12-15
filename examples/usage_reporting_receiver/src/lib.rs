//! Publishable receiver service for opt-in KeepPeek usage reporting.
//!
//! Raw per-installation rows are pseudonymous, expire within 60 days, and stay private.
//! The receiver never stores source IP addresses or location data.

pub mod aggregate;
pub mod http;
pub mod retention;
pub mod schema;
pub mod store;
