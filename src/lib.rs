// SPDX-License-Identifier: MIT OR Apache-2.0
//! `tsumugi` — a SQLite-backed TODO tracker exposed as an MCP server.
//!
//! The crate is organised in small layers:
//!
//! - [`models`]     — enums and data structures
//! - [`db`]         — SQLite connection and schema
//! - [`config`]     — paths and JSON configuration
//! - [`project`]    — resolving which project a task belongs to
//! - [`store`]      — task read/write operations
//! - [`comments`]   — scanning source files for TODO/FIXME tags
//! - [`formatting`] — rendering tasks as Markdown
//! - [`server`]     — the MCP server and its tools

pub mod apply;
pub mod closure;
pub mod coded;
pub mod comments;
pub mod config;
pub mod db;
pub mod doctor;
pub mod errors;
pub mod export;
pub mod formatting;
pub mod git;
pub mod graph;
pub mod hash;
pub mod hooks;
pub mod id;
pub mod invariants;
pub mod legacy;
pub mod migrate;
pub mod migrations;
pub mod models;
pub mod ops;
pub mod output;
pub mod plan;
pub mod project;
#[cfg(feature = "dev")]
pub mod sandbox;
pub mod server;
pub mod similarity;
pub mod store;
pub mod ulid;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
