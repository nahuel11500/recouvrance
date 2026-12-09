//! What the app asks of the Argo CD API servers, counted for the developer tools: each request
//! by the shape of its path (an Application's name, a revision left out), with the bytes of its
//! answer; the application stream's bytes as they arrive. `RECOUVRANCE_ARGOTIME` prints it per
//! step, `RECOUVRANCE_METER` at the end of a run.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex, PoisonError};

/// Requests and bytes received, by path shape.
static COUNTS: LazyLock<Mutex<BTreeMap<String, (u64, u64)>>> = LazyLock::new(Default::default);

fn counts() -> std::sync::MutexGuard<'static, BTreeMap<String, (u64, u64)>> {
    COUNTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The shape of a request's path: its query dropped, an Application's name and a revision
/// replaced, so a request sent per Application adds up under one line.
pub fn shape(method: &str, url: &str) -> String {
    let path = url.split_once("://").map_or(url, |(_, rest)| rest.find('/').map_or("/", |i| &rest[i..]));
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let mut out: Vec<&str> = Vec::new();
    let mut previous = "";
    for part in path.split('/') {
        let shown = match previous {
            "applications" if !part.is_empty() => "{name}",
            "revisions" | "projects" => "{id}",
            _ => part,
        };
        out.push(shown);
        previous = part;
    }
    format!("{method} {}", out.join("/"))
}

/// A request sent to `url`, whose answer held `bytes`.
pub fn request(method: &str, url: &str, bytes: u64) {
    let mut all = counts();
    let entry = all.entry(shape(method, url)).or_default();
    entry.0 += 1;
    entry.1 += bytes;
}

/// More bytes of a request already counted (the application stream's).
pub fn received(method: &str, url: &str, bytes: u64) {
    counts().entry(shape(method, url)).or_default().1 += bytes;
}

/// Start counting again.
pub fn reset() {
    counts().clear();
}

/// The requests and bytes by path shape, and their sums.
pub fn snapshot() -> (Vec<(String, u64, u64)>, u64, u64) {
    let all = counts();
    let lines: Vec<(String, u64, u64)> = all.iter().map(|(k, (n, b))| (k.clone(), *n, *b)).collect();
    let (n, b) = lines.iter().fold((0, 0), |(n, b), (_, ln, lb)| (n + ln, b + lb));
    (lines, n, b)
}

/// Print what was counted, one line per path shape, then the sums.
pub fn print(prefix: &str) {
    let (lines, n, b) = snapshot();
    for (shape, count, bytes) in &lines {
        println!("{prefix} {shape}: {count} requests, {:.2} MB", *bytes as f64 / 1e6);
    }
    println!("{prefix} total: {n} requests, {:.2} MB", b as f64 / 1e6);
}

#[cfg(test)]
mod tests {
    use super::shape;

    #[test]
    fn names_and_revisions_are_left_out_of_a_shape() {
        let base = "https://argocd.local:8443";
        assert_eq!(shape("GET", &format!("{base}/api/v1/applications?fields=x")), "GET /api/v1/applications");
        assert_eq!(
            shape("GET", &format!("{base}/api/v1/applications/env-a/resource-tree?appNamespace=argocd")),
            "GET /api/v1/applications/{name}/resource-tree"
        );
        assert_eq!(
            shape("GET", &format!("{base}/api/v1/applications/env-a/revisions/abc123/metadata")),
            "GET /api/v1/applications/{name}/revisions/{id}/metadata"
        );
        assert_eq!(shape("GET", &format!("{base}/api/v1/projects/team")), "GET /api/v1/projects/{id}");
        assert_eq!(shape("GET", &format!("{base}/api/v1/stream/applications")), "GET /api/v1/stream/applications");
    }
}
