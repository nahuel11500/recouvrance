//! Who a write may run as, like `kubectl --as`: set per context in Settings → Contexts.

use http::HeaderValue;
use serde::{Deserialize, Serialize};

/// Who to act as: a user, and groups when given (`--as`, `--as-group`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub user: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
}

impl Identity {
    /// The identity trimmed, or None when there is no user, or a part could not be sent as a
    /// header: never a different identity than the one written.
    pub fn usable(self) -> Option<Self> {
        let user = self.user.trim().to_string();
        let groups: Vec<String> = self.groups.iter().map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect();
        let sendable = |s: &str| HeaderValue::from_str(s).is_ok();
        (!user.is_empty() && sendable(&user) && groups.iter().all(|g| sendable(g))).then_some(Self { user, groups })
    }

    /// `user`, then `(group, group)` when there are groups.
    pub fn label(&self) -> String {
        match self.groups.is_empty() {
            true => self.user.clone(),
            false => format!("{} ({})", self.user, self.groups.join(", ")),
        }
    }

    /// `--as user --as-group g…`, quoted for a shell.
    pub fn kubectl_flags(&self) -> String {
        let quote = |s: &str| crate::shell::shell_word(s);
        let mut flags = format!("--as {}", quote(&self.user));
        for g in &self.groups {
            flags.push_str(&format!(" --as-group {}", quote(g)));
        }
        flags
    }
}
