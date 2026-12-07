//! The paths of `recouvrance_core::paths`, but in tests the config folder is one of the
//! test run's own: a test never reads or changes the developer's config (settings, agents,
//! Argo CD logins...), nor sees what a running Recouvrance writes there meanwhile.

pub use recouvrance_core::paths::*;

/// A folder of this test run's own, in place of `$XDG_CONFIG_HOME/recouvrance`.
#[cfg(test)]
pub fn config_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("recouvrance-test-{}", std::process::id()))
}

#[cfg(test)]
mod tests {
    /// Whatever `XDG_CONFIG_HOME` and `HOME` say, tests keep to their own folder.
    #[test]
    fn tests_never_use_the_developers_config() {
        let dir = super::config_dir();
        assert_ne!(dir, recouvrance_core::paths::config_dir());
        assert!(dir.starts_with(std::env::temp_dir()), "{}", dir.display());
        assert!(!dir.starts_with(recouvrance_core::paths::home().join(".config")), "{}", dir.display());
    }
}
