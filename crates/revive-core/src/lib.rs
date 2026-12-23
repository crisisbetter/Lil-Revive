//! REVIVE core: everything except the user interface.
//!
//! Data flows one way: discovery -> index -> diagnostics -> reasoning -> plan,
//! and every change to the machine goes through [`exec`], which consults
//! [`security::policy`] and records an undo entry in [`backup`] first.

pub mod adapters;
pub mod ai;
pub mod app;
pub mod backup;
pub mod crash;
pub mod ctx;
pub mod db;
pub mod discovery;
pub mod exec;
pub mod indexer;
pub mod integrity;
pub mod isolation;
pub mod model;
pub mod mods;
pub mod orchestrator;
pub mod platform;
pub mod reason;
pub mod report;
pub mod security;
pub mod sysdiag;
pub mod util;
pub mod verify;
