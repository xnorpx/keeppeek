//! Transport-neutral MCP types, secret redaction, embedded skills, CLI secret store, and stdio client.
//!
//! Implements JSON-RPC 2.0 and MCP `2025-03-26` framing alongside the `keeppeek secret` and
//! `keeppeek mcp` CLI helpers.

pub mod protocol;
pub mod redaction;
pub mod secret_cli;
pub mod skill;
pub mod stdio;
