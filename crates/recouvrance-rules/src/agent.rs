//! An agent as agents.json keeps it, and the versions of that file the rules upgrade from.

use serde::{Deserialize, Serialize};

use crate::policy::Policy;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Agent {
    pub id: String,
    pub name: String,
    /// SHA-256 of the bearer token; the token itself is only shown once.
    pub token_sha256: String,
    pub enabled: bool,
    pub policy: Policy,
}

/// agents.json's `version` from which rules.yaml names every agent.
pub const SECTIONS_VERSION: u32 = 1;

/// agents.json's `version` from which rules check GitOps actions with their own verbs
/// (`refresh`, `sync`, `suspend`); before, they were `patch`.
pub const GITOPS_VERBS_VERSION: u32 = 2;

/// agents.json's current `version`.
pub const CONFIG_VERSION: u32 = GITOPS_VERBS_VERSION;
