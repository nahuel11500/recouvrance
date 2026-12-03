//! Write mode, checked when a request is sent rather than when its dialog opened.
//!
//! The UI asks for write mode before a write, but a dialog, a dry run or a file picker can
//! sit between that check and the request; turning write mode off meanwhile must still stop
//! it. Every request of the UI's clients passes through the app's `WriteGate`, which refuses what
//! changes the cluster (or opens a shell in it) while write mode is off, or always on a
//! context set read-only in Settings → Contexts. The agents' clients have no gate: their own
//! rules decide, write mode is the UI's (the MCP server refuses their writes to a read-only
//! context itself).

use std::sync::atomic::{AtomicBool, Ordering};

/// Mirrors the UI's write mode; off until the user turns it on.
static UI_WRITES: AtomicBool = AtomicBool::new(false);

pub fn set_ui_writes(on: bool) {
    UI_WRITES.store(on, Ordering::SeqCst);
}

pub fn ui_writes() -> bool {
    UI_WRITES.load(Ordering::SeqCst)
}

/// The refusal, worded for the error shown where the write was started.
pub const WRITES_OFF: &str = "write actions are off: turn them on to change the cluster";

/// The refusal of a write to a read-only context, worded like [`WRITES_OFF`].
pub fn read_only_refusal(context: &str) -> String {
    format!("{context} is read-only: change it in Settings → Contexts to write to it")
}

/// Whether a request changes the cluster or opens a shell in it, and so needs write mode.
/// Reads, watches, logs and port-forwards don't; neither do server-side dry runs, the
/// permission checks (`SelfSubjectAccessReview`, `SelfSubjectRulesReview`, who am I) and
/// the removal of a node shell pod or of a copy of a pod (`pod_copy`) and the hangup of a
/// closed shell, which must go even after write mode is turned off.
pub fn needs_writes(method: &http::Method, path: &str, query: &str) -> bool {
    let stream = path.ends_with("/exec") || path.ends_with("/attach");
    if path.ends_with("/exec") && is_hangup_command(&query_values(query, "command")) {
        return false;
    }
    if *method == http::Method::GET {
        return stream;
    }
    if path.ends_with("/portforward") {
        return false;
    }
    if query.split('&').any(|p| p == "dryRun=All") {
        return false;
    }
    let checks = ["/apis/authorization.k8s.io/", "/apis/authentication.k8s.io/"];
    if *method == http::Method::POST && checks.iter().any(|c| path.starts_with(c)) && !path.contains("/tokenreviews") {
        return false;
    }
    let node_shell_cleanup = *method == http::Method::DELETE
        && path.starts_with(&format!("/api/v1/namespaces/{NODE_SHELL_NS}/pods/recouvrance-node-shell-"));
    let copy_cleanup = *method == http::Method::DELETE && is_pod_copy(path);
    !node_shell_cleanup && !copy_cleanup
}

/// The values of `key` in a query string, in order and decoded (`+` is a space).
fn query_values(query: &str, key: &str) -> Vec<String> {
    let decode = |s: &str| {
        let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
        while i < b.len() {
            let hex = b.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit));
            let hex = hex.and_then(|h| std::str::from_utf8(h).ok());
            match (b[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
                (b'%', Some(byte)) => {
                    out.push(byte);
                    i += 3;
                }
                (c, _) => {
                    out.push(if c == b'+' { b' ' } else { c });
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .filter(|(k, _)| decode(k) == key)
        .map(|(_, v)| decode(v))
        .collect()
}

/// Whether `path` is a copy of a pod made to read its files, in any namespace.
fn is_pod_copy(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/namespaces/") else { return false };
    match rest.split('/').collect::<Vec<_>>().as_slice() {
        [ns, "pods", name] => !ns.is_empty() && name.starts_with(POD_COPY_PREFIX),
        _ => false,
    }
}

/// Hangs up the processes of the session given as `$1`, as a terminal closing does: SIGHUP,
/// then SIGCONT for stopped jobs, to every process whose environment carries its mark.
/// Closing the exec's connection doesn't: with a tty the runtime only detaches, and the shell
/// (with whatever runs in it) stays in the container. Processes the shell's user can't
/// signal and ones that ignore SIGHUP (`nohup`) stay, as they would.
pub const HANGUP_SCRIPT: &str = r#"for p in /proc/[0-9]*; do
case "$(cat "$p/environ")" in
*"RECOUVRANCE_SESSION=$1"*) kill -HUP "${p#/proc/}"; kill -CONT "${p#/proc/}";;
esac
done 2>/dev/null"#;

/// The command that hangs up session `id`.
pub fn hangup_command(id: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), HANGUP_SCRIPT.into(), "sh".into(), id.into()]
}

/// Whether `command` is [`hangup_command`] of a session (a 32-digit hex id). The write gate
/// lets it through: it ends a shell opened while write mode was on, and must still go
/// after write mode is turned off.
pub fn is_hangup_command(command: &[String]) -> bool {
    let [sh, c, script, zero, id] = command else { return false };
    sh == "sh"
        && c == "-c"
        && script == HANGUP_SCRIPT
        && zero == "sh"
        && id.len() == 32
        && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Namespace where node shell pods run (usually allowed to be privileged).
pub const NODE_SHELL_NS: &str = "kube-system";

/// The start of every copy of a pod made to read its files. Deleting a pod named so needs no
/// write mode: a copy must go even after write mode is turned off.
pub const POD_COPY_PREFIX: &str = "recouvrance-copy-";

#[cfg(test)]
mod tests {
    use super::{NODE_SHELL_NS, needs_writes};
    use http::Method;

    #[test]
    fn writes_and_shells_need_write_mode_reads_do_not() {
        let p = "/api/v1/namespaces/shop/pods/web-1";
        assert!(!needs_writes(&Method::GET, p, ""));
        assert!(!needs_writes(&Method::GET, "/api/v1/pods", "watch=true"));
        assert!(!needs_writes(&Method::GET, &format!("{p}/log"), "follow=true"));
        assert!(needs_writes(&Method::DELETE, p, ""));
        assert!(needs_writes(&Method::PATCH, p, ""));
        assert!(needs_writes(&Method::PUT, p, ""));
        assert!(needs_writes(&Method::POST, "/api/v1/namespaces/shop/pods", ""));
        assert!(needs_writes(&Method::POST, &format!("{p}/eviction"), ""));
        // A shell opens with a GET (websocket upgrade) or a POST.
        assert!(needs_writes(&Method::GET, &format!("{p}/exec"), "command=sh"));
        assert!(needs_writes(&Method::POST, &format!("{p}/attach"), ""));
        // Port-forwards, dry runs and permission checks are not writes.
        assert!(!needs_writes(&Method::GET, &format!("{p}/portforward"), ""));
        assert!(!needs_writes(&Method::POST, &format!("{p}/portforward"), ""));
        assert!(!needs_writes(&Method::PATCH, p, "dryRun=All&fieldManager=recouvrance"));
        assert!(!needs_writes(&Method::POST, "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews", ""));
        assert!(!needs_writes(&Method::POST, "/apis/authorization.k8s.io/v1/selfsubjectrulesreviews", ""));
        assert!(!needs_writes(&Method::POST, "/apis/authentication.k8s.io/v1/selfsubjectreviews", ""));
        // A ServiceAccount token is a write; removing a node shell pod is not.
        assert!(needs_writes(&Method::POST, "/api/v1/namespaces/shop/serviceaccounts/ci/token", ""));
        let shell = format!("/api/v1/namespaces/{NODE_SHELL_NS}/pods/recouvrance-node-shell-abc123");
        assert!(!needs_writes(&Method::DELETE, &shell, ""));
        assert!(needs_writes(&Method::DELETE, "/api/v1/namespaces/shop/pods/recouvrance-node-shell-abc123", ""));
        // Nor is removing a copy of a pod, in any namespace; only a pod, and only removing it.
        let copy = "/api/v1/namespaces/shop/pods/recouvrance-copy-abc123-web-1";
        assert!(!needs_writes(&Method::DELETE, copy, ""));
        assert!(needs_writes(&Method::POST, "/api/v1/namespaces/shop/pods", ""));
        assert!(needs_writes(&Method::PATCH, copy, ""));
        assert!(needs_writes(&Method::GET, &format!("{copy}/exec"), "command=sh"));
        assert!(needs_writes(&Method::DELETE, &format!("{copy}/ephemeralcontainers"), ""));
        assert!(needs_writes(&Method::DELETE, "/api/v1/namespaces/shop/configmaps/recouvrance-copy-abc123", ""));
        assert!(needs_writes(&Method::DELETE, "/api/v1/namespaces/shop/pods/web-recouvrance-copy-1", ""));
        assert!(needs_writes(&Method::DELETE, "/api/v1/namespaces/shop/pods", "labelSelector=recouvrance-copy-x"));
    }
}
