//! Recouvrance's logic that needs no UI and no cluster: settings.json, the kubeconfig merge,
//! the write gate's rules, pod specs and selectors, condition polarity, and the small helpers
//! they share (paths, private files, YAML). It builds and tests on its own in seconds
//! (`cargo test -p recouvrance-core`); the app re-exports it where its modules were.

pub mod age;
pub mod argo;
pub mod gate;
pub mod glob;
pub mod identity;
pub mod kubeconfig;
pub mod node_affinity;
pub mod paths;
pub mod pod_selection;
pub mod podspec;
pub mod private_files;
pub mod quantity;
pub mod settings;
pub mod shell;
pub mod status;
pub mod volume_usage;
pub mod yaml;

/// A fresh directory for a test.
#[cfg(test)]
pub(crate) fn test_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("recouvrance-test-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
