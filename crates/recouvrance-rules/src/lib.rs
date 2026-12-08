//! The agents' rules: the rule engine that decides each call of an agent (`policy`) and
//! rules.yaml, where the rules are read and written as text (`rules_file`). No UI and no
//! cluster here, so a change builds and tests in seconds (`cargo test -p recouvrance-rules`).

pub mod agent;
pub mod policy;
pub mod preview;
pub mod rules_file;

pub use agent::Agent;
pub use policy::{
    Access, ArgoPlace, Mode, PROTECTED, Policy, Rule, Verb, any_glob, argo_home_patterns, grants_write,
    is_protected_selector,
};

/// A fresh directory for a test.
#[cfg(test)]
pub(crate) fn test_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("recouvrance-test-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
