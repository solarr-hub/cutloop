#![recursion_limit = "256"]
//! CutLoop — 100% native Rust, local-first multi-channel AI Video Studio.
//!
//! The library crate holds every subsystem so the `cutloop` binary stays thin and the
//! integration tests in `tests/` can drive the real HTTP router.

pub mod agents;
pub mod audio_lib;
pub mod auth;
pub mod bench;
pub mod board;
pub mod brain;
pub mod browser_publisher;
pub mod captions;
pub mod captions_ass;
pub mod chat;
pub mod cluster;
pub mod collab_timeline;
pub mod comfy;
pub mod config;
pub mod db;
pub mod desktop;
pub mod events;
pub mod harvester;
pub mod installer;
pub mod jobs;
pub mod learning;
pub mod motion;
pub mod nextgen;
pub mod onboarding;
pub mod packs;
pub mod posting;
pub mod probes;
pub mod production;
pub mod providers;
pub mod publisher;
pub mod remote;
pub mod renderer;
pub mod resp;
pub mod router;
pub mod scheduler;
pub mod server;
pub mod server_v1;
pub mod story;
pub mod swarm_scheduler;
pub mod taste;
pub mod tasks;
pub mod telemetry;
pub mod titles;
pub mod updater;
pub mod util;
pub mod vault;
pub mod views;
pub mod voices;
pub mod wall;
pub mod watchlist;
pub mod workflows;
