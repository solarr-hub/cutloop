#![recursion_limit = "256"]
//! CutLoop — 100% native Rust, local-first multi-channel AI Video Studio.
//!
//! The library crate holds every subsystem so the `cutloop` binary stays thin and the
//! integration tests in `tests/` can drive the real HTTP router.

pub mod agents;
pub mod audio_lib;
pub mod auth;
pub mod captions;
pub mod config;
pub mod db;
pub mod events;
pub mod harvester;
pub mod jobs;
pub mod learning;
pub mod probes;
pub mod publisher;
pub mod renderer;
pub mod resp;
pub mod router;
pub mod scheduler;
pub mod server;
pub mod tasks;
pub mod telemetry;
pub mod updater;
pub mod util;
pub mod vault;
