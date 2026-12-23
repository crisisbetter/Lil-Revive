//! Modification analysis shared by game adapters.
pub mod dbpf;
pub mod refpack;
pub mod sims3pack;

use serde::Serialize;
use std::path::PathBuf;

/// The smallest thing that can be switched off on its own: a file or a folder.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ModUnit {
    pub path: PathBuf,
    pub name: String,
    /// Names of other units this one cannot run without.
    pub requires: Vec<String>,
    /// Prior suspicion from static analysis, 0..1. Only orders the tests.
    pub suspicion: f32,
}
