//! Source-centric backup manager (working name). See `PLAN.md`.

pub mod api;
pub mod auth;
pub mod config;
pub mod domain;
pub mod engine;
pub mod events;
pub mod health;
pub mod maintenance;
pub mod metrics;
pub mod ops;
pub mod recovery;
pub mod scheduler;
pub mod secret;
pub mod server;
pub mod store;
pub mod web;
