//! Kubernetes backend. Everything here is read-only: it only issues GET, LIST
//! and WATCH requests (plus exec/port-forward, which the user starts explicitly).
//!
//! All network work runs on a dedicated tokio runtime; the UI awaits results
//! through `JoinHandle`s or channels, which work from any executor.

use std::future::Future;
use std::sync::LazyLock;

use anyhow::{Result, anyhow};
use kube::Client;
use kube::api::{Api, DynamicObject, ListParams};
use kube::discovery::ApiResource;

mod access;
pub(crate) mod argo;
mod cadence;
mod config;
mod discovery;
pub(crate) mod edit;
mod events;
mod exec;
#[cfg(feature = "dev")]
#[cfg(feature = "dev")]
pub(crate) mod experiments;
#[cfg(test)]
pub(crate) mod fake_api;
pub(crate) mod files;
mod follow;
mod forward;
pub(crate) mod gate;
pub(crate) mod lane;
pub(crate) mod lists;
mod log_pods;
mod login;
pub(crate) mod meter;
mod metrics;
pub(crate) mod names;
pub(crate) mod namespace_feed;
mod node_specs;
pub(crate) mod pod_copy;
mod pod_requests;
mod pods;
pub(crate) use recouvrance_core::podspec;
mod retry;
pub(crate) mod rollouts;
mod run_as;
pub(crate) mod short_names;
mod sources;
mod table;
pub(crate) mod topolvm;
mod unreachable;
mod writes;

pub(crate) use access::*;
pub(crate) use cadence::{Cadence, Freshness, Reading};
pub(crate) use config::*;
pub(crate) use discovery::*;
pub(crate) use events::*;
pub(crate) use exec::*;
pub(crate) use follow::{Follow, Followed, Keep, follow};
pub(crate) use forward::*;
pub(crate) use log_pods::*;
pub(crate) use login::userinfo_end;
pub(crate) use metrics::*;
pub(crate) use pod_requests::*;
pub(crate) use pods::*;
pub(crate) use run_as::*;
pub(crate) use sources::*;
pub(crate) use table::*;
pub(crate) use writes::*;

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .thread_name("kube-io")
        .build()
        .expect("tokio runtime")
});

/// Run a future on the tokio runtime and await it from any executor, in the lane of the
/// work that runs it (see `lane`).
pub async fn run<F, T>(f: F) -> Result<T>
where
    F: Future<Output = Result<T>> + Send + 'static,
    T: Send + 'static,
{
    RUNTIME.spawn(lane::carry(f)).await.map_err(|e| anyhow!("task failed: {e}"))?
}

/// Like `run`, but dropping the future stops the work (a Stop button, a closed view).
pub async fn run_abortable<F, T>(f: F) -> Result<T>
where
    F: Future<Output = Result<T>> + Send + 'static,
    T: Send + 'static,
{
    let task = RUNTIME.spawn(lane::carry(f));
    let _guard = TaskGuard(task.abort_handle());
    task.await.map_err(|e| anyhow!("task failed: {e}"))?
}

/// Aborts the tokio task when dropped, so closing a view stops its stream.
pub struct TaskGuard(tokio::task::AbortHandle);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub fn spawn_guarded<F>(f: F) -> TaskGuard
where
    F: Future<Output = ()> + Send + 'static,
{
    TaskGuard(RUNTIME.spawn(f).abort_handle())
}

/// Run work to completion even if nobody waits for it (cleanup).
pub fn spawn_detached<F>(f: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    RUNTIME.spawn(f);
}

#[derive(Clone)]
pub struct ObjectRef {
    pub kind: Kind,
    pub name: String,
    pub namespace: Option<String>,
    pub uid: String,
}

pub async fn get_object(client: Client, obj: ObjectRef) -> Result<serde_json::Value> {
    get_object_opts(client, obj, false).await
}

/// The object, with `metadata.managedFields` kept when asked.
pub async fn get_object_opts(client: Client, obj: ObjectRef, keep_managed: bool) -> Result<serde_json::Value> {
    run(async move {
        let api: Api<DynamicObject> = match &obj.namespace {
            Some(ns) => Api::namespaced_with(client, ns, &obj.kind.ar),
            None => Api::all_with(client, &obj.kind.ar),
        };
        let mut value = serde_json::to_value(api.get(&obj.name).await?)?;
        if !keep_managed && let Some(meta) = value.get_mut("metadata").and_then(|m| m.as_object_mut()) {
            meta.remove("managedFields");
        }
        Ok(value)
    })
    .await
}

/// YAML for display, with Secret values masked unless revealed.
pub fn to_yaml(value: &serde_json::Value, is_secret: bool, reveal_secrets: bool) -> Result<String> {
    if !is_secret || reveal_secrets {
        return Ok(crate::yaml::to_string(value)?);
    }
    let mut value = value.clone();
    mask_secret_values(&mut value);
    Ok(crate::yaml::to_string(&value)?)
}

const MASK: &str = "••••••";

/// `kubectl apply` keeps a full copy of the object, values included, in this annotation.
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// Hide a Secret's values (keys stay visible): `data`, `stringData`, and the copy
/// `kubectl apply` keeps in an annotation.
pub fn mask_secret_values(value: &mut serde_json::Value) {
    for field in ["data", "stringData"] {
        if let Some(data) = value.get_mut(field).and_then(|d| d.as_object_mut()) {
            for v in data.values_mut() {
                *v = serde_json::Value::String(MASK.into());
            }
        }
    }
    if let Some(v) = value.pointer_mut(&format!("/metadata/annotations/{}", LAST_APPLIED.replace('/', "~1"))) {
        *v = serde_json::Value::String(MASK.into());
    }
}

/// An error as a person reads it: the API server's own message (not kube's debug dump of
/// the whole Status), a context's login command that failed by its program and error, a
/// connection that failed by its reason (refused, DNS, TLS), otherwise the error chain.
pub fn short_error(e: &anyhow::Error) -> String {
    if let Some(said) = login::login_failure(e.as_ref()) {
        return said;
    }
    for cause in e.chain() {
        if let Some(kube::Error::Api(status)) = cause.downcast_ref::<kube::Error>() {
            // A plain-text body ("404 page not found\n") keeps its newline.
            return impersonation_refused(&status.message).unwrap_or_else(|| status.message.trim().to_string());
        }
    }
    if let Some(said) = unreachable::connect_failure(e.as_ref()) {
        return said;
    }
    let text = format!("{e:#}");
    // A timeout from the connect or request deadline, said plainly instead of
    // "ServiceError: client error (Connect): client error (Connect): deadline has elapsed".
    if text.contains("deadline has elapsed") || text.contains("request timed out") {
        let step = if text.contains("Connect") { "connecting to the API server" } else { "waiting for the API server" };
        return format!("The cluster did not answer (timed out {step})");
    }
    text.trim().to_string()
}

/// An error with what was being done when it happened, as `{e:#}` says it. A context's login
/// command that failed is said alone (its program, exit code and last stderr line), without
/// kube's `ServiceError` and the request around it; a connection that failed by its reason
/// (as [`short_error`] says it), after what was being done.
pub fn error_chain(e: &anyhow::Error) -> String {
    if let Some(said) = login::login_failure(e.as_ref()) {
        return said;
    }
    if let Some(said) = unreachable::connect_failure(e.as_ref()) {
        // What was being done, up to kube's or hyper's error, or a cause that already prints the
        // next one (kube-runtime's watcher error holds hyper's text).
        let texts: Vec<String> = e.chain().map(ToString::to_string).collect();
        let doing = (e.chain().zip(&texts).enumerate())
            .take_while(|(i, (c, text))| {
                !c.is::<kube::Error>()
                    && !unreachable::is_connect(*c)
                    && !texts.get(i + 1).is_some_and(|next| text.contains(next.as_str()))
            })
            .map(|(_, (_, text))| text.clone());
        return doing.chain([said]).collect::<Vec<_>>().join(": ");
    }
    format!("{e:#}")
}

/// The HTTP status of an API error (403 forbidden, 404 not found…), if it is one.
pub fn api_status(e: &anyhow::Error) -> Option<u16> {
    e.chain().find_map(|c| match c.downcast_ref::<kube::Error>() {
        Some(kube::Error::Api(status)) => Some(status.code),
        _ => None,
    })
}

/// A time from k8s-openapi, which is still on jiff 0.2, as this crate's `jiff::Timestamp`.
/// Nanoseconds carry over unchanged; `None` only past the range both versions share.
pub fn timestamp(t: k8s_openapi::jiff::Timestamp) -> Option<jiff::Timestamp> {
    jiff::Timestamp::from_nanosecond(t.as_nanosecond()).ok()
}

/// How long ago `t` was, as kubectl's AGE column says it: "45s", "3m", "5h", "3d", "2y".
pub fn age(t: jiff::Timestamp) -> String {
    duration_text(jiff::Timestamp::now().as_second() - t.as_second())
}

/// A duration as kubectl says it, in its largest unit with at least two of them: "45s",
/// "3m", "5h", "3d", "2y". Negative counts as 0.
pub fn duration_text(secs: i64) -> String {
    match secs.max(0) {
        s if s < 120 => format!("{s}s"),
        s if s < 3600 * 2 => format!("{}m", s / 60),
        s if s < 86400 * 2 => format!("{}h", s / 3600),
        s if s < 86400 * 365 * 2 => format!("{}d", s / 86400),
        s => format!("{}y", s / (86400 * 365)),
    }
}

/// List objects as JSON, optionally filtered by label selector.
pub async fn list_values(
    client: Client,
    ar: ApiResource,
    namespace: Option<String>,
    label_selector: Option<String>,
) -> Result<Vec<serde_json::Value>> {
    list_values_fields(client, ar, namespace, label_selector, None).await
}

pub async fn list_values_fields(
    client: Client,
    ar: ApiResource,
    namespace: Option<String>,
    label_selector: Option<String>,
    field_selector: Option<String>,
) -> Result<Vec<serde_json::Value>> {
    run(async move {
        let api: Api<DynamicObject> = match &namespace {
            Some(ns) => Api::namespaced_with(client, ns, &ar),
            None => Api::all_with(client, &ar),
        };
        let mut lp = ListParams::default();
        if let Some(l) = &label_selector {
            lp = lp.labels(l);
        }
        if let Some(f) = &field_selector {
            lp = lp.fields(f);
        }
        let list = api.list(&lp).await?;
        Ok(list.items.into_iter().filter_map(|o| serde_json::to_value(o).ok()).collect())
    })
    .await
}

/// Whether `read` is an older version of the object than `shown`, by resourceVersion.
/// The API calls it opaque, but every server in use numbers it as an increasing integer;
/// anything else is never called older.
pub fn older_version(read: &serde_json::Value, shown: &serde_json::Value) -> bool {
    let version = |v: &serde_json::Value| v.pointer("/metadata/resourceVersion")?.as_str()?.parse::<u64>().ok();
    let same = |p: &str| read.pointer(p) == shown.pointer(p);
    same("/metadata/uid") && matches!((version(read), version(shown)), (Some(a), Some(b)) if a < b)
}

pub fn ar_of<K: kube::Resource<DynamicType = ()>>() -> ApiResource {
    ApiResource::erase::<K>(&())
}

fn url_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub use recouvrance_core::pod_selection::{
    Selection, label_selection, pod_selected, pod_selection, selector_matches, service_selection,
};

impl recouvrance_core::pod_selection::KindOf for Kind {
    fn is(&self, group: &str, kind: &str) -> bool {
        Self::is(self, group, kind)
    }
}

/// GET a JSON path on the API server (None on any error, e.g. no permission).
pub async fn get_json(client: Client, path: String) -> Option<serde_json::Value> {
    run(async move { Ok(client.request::<serde_json::Value>(http::Request::get(path).body(Vec::new())?).await?) })
        .await
        .ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn durations_in_their_largest_unit() {
        use super::duration_text as d;
        assert_eq!(d(-5), "0s");
        assert_eq!(d(119), "119s");
        assert_eq!(d(150), "2m");
        assert_eq!(d(3 * 3600), "3h");
        assert_eq!(d(3 * 86400 + 5), "3d");
        assert_eq!(d(3 * 365 * 86400), "3y");
        // Each unit from two of it, as kubectl does.
        assert_eq!(d(120), "2m");
        assert_eq!(d(2 * 3600 - 1), "119m");
        assert_eq!(d(2 * 3600), "2h");
        assert_eq!(d(2 * 86400 - 1), "47h");
        assert_eq!(d(2 * 86400), "2d");
        assert_eq!(d(2 * 365 * 86400 - 1), "729d");
        assert_eq!(d(2 * 365 * 86400), "2y");
    }

    use super::*;

    #[test]
    fn dropping_an_abortable_run_stops_it() {
        use futures::FutureExt as _;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let mut work = Box::pin(run_abortable(async move {
            let _tx = tx;
            std::future::pending::<()>().await;
            Ok(())
        }));
        assert!(work.as_mut().now_or_never().is_none());
        drop(work);
        // The aborted task drops what it held.
        assert!(futures::executor::block_on(rx).is_err());
    }

    #[test]
    fn timeouts_are_said_plainly() {
        let connect = anyhow!("ServiceError: client error (Connect): client error (Connect): deadline has elapsed");
        assert_eq!(short_error(&connect), "The cluster did not answer (timed out connecting to the API server)");
        let request = anyhow!("ServiceError: request timed out");
        assert_eq!(short_error(&request), "The cluster did not answer (timed out waiting for the API server)");
        assert_eq!(short_error(&anyhow!("other")), "other");
        // A plain-text 404 body ends with a newline, which would break the line it is shown in.
        assert_eq!(short_error(&anyhow!("404 page not found\n")), "404 page not found");
    }

    #[test]
    fn secrets_are_masked_everywhere() {
        let applied = r#"{"apiVersion":"v1","kind":"Secret","data":{"config":"ZXhhbXBsZQ=="}}"#;
        let secret = serde_json::json!({
            "kind": "Secret",
            "metadata": {"name": "db", "annotations": {LAST_APPLIED: applied, "team": "a"}},
            "data": {"config": "ZXhhbXBsZQ=="},
            "stringData": {"note": "example"},
        });
        let masked = to_yaml(&secret, true, false).unwrap();
        assert!(!masked.contains("ZXhhbXBsZQ") && !masked.contains("example"), "{masked}");
        assert!(masked.contains("config:") && masked.contains("note:") && masked.contains("team: a"));
        assert!(to_yaml(&secret, true, true).unwrap().contains("example"));
        assert!(to_yaml(&secret, false, false).unwrap().contains("example"));
    }

    #[test]
    fn quantities() {
        assert_eq!(parse_cpu("250m"), 250.0);
        assert_eq!(parse_cpu("2"), 2000.0);
        assert_eq!(format_cores(250.0), "250m");
        assert_eq!(format_cores(1500.0), "1.5 cores");
        assert_eq!(format_cores(2000.0), "2 cores");
        assert_eq!(format_cores(187_600.0), "188 cores");
        assert_eq!(parse_cpu("1500000n"), 1.5);
        assert_eq!(parse_bytes("1Ki"), 1024.0);
        assert_eq!(parse_bytes("128Mi"), 128.0 * 1024.0 * 1024.0);
        assert_eq!(parse_bytes("1G"), 1e9);
        assert_eq!(format_cpu(1500.0), "1.50");
        assert_eq!(format_cpu(42.4), "42m");
        assert_eq!(format_bytes(256.0 * 1024.0 * 1024.0), "256Mi");
    }

    #[test]
    fn kind_aliases() {
        let ar = |group: &str, kind: &str, plural: &str| ApiResource {
            group: group.into(),
            version: "v1".into(),
            api_version: if group.is_empty() { "v1".into() } else { format!("{group}/v1") },
            kind: kind.into(),
            plural: plural.into(),
        };
        let kinds = vec![
            Kind { ar: ar("", "Pod", "pods"), namespaced: true, section: "Workloads", label: "Pods".into() },
            Kind {
                ar: ar("apps", "Deployment", "deployments"),
                namespaced: true,
                section: "Workloads",
                label: "Deployments".into(),
            },
            Kind {
                ar: ar("cert-manager.io", "Certificate", "certificates"),
                namespaced: true,
                section: CUSTOM_SECTION,
                label: "Certificate".into(),
            },
        ];
        assert_eq!(find_kind(&kinds, "po").unwrap().ar.kind, "Pod");
        assert_eq!(find_kind(&kinds, "deploy").unwrap().ar.kind, "Deployment");
        assert_eq!(find_kind(&kinds, "Deployment").unwrap().ar.kind, "Deployment");
        assert_eq!(find_kind(&kinds, "certificates.cert-manager.io").unwrap().ar.kind, "Certificate");
        assert!(find_kind(&kinds, "secrets").is_none());

        // Custom resources named like built-ins, in earlier sidebar sections.
        let mut kinds = vec![
            Kind {
                ar: ar("", "Service", "services"),
                namespaced: true,
                section: "Networking",
                label: "Services".into(),
            },
            Kind {
                ar: ar("rbac.authorization.k8s.io", "Role", "roles"),
                namespaced: true,
                section: "Access Control",
                label: "Roles".into(),
            },
            Kind {
                ar: ar("serving.knative.dev", "Service", "services"),
                namespaced: true,
                section: crd_section("serving.knative.dev"),
                label: "Service".into(),
            },
            Kind {
                ar: ar("iam.services.k8s.aws", "Role", "roles"),
                namespaced: true,
                section: crd_section("iam.services.k8s.aws"),
                label: "Role".into(),
            },
        ];
        sort_for_sidebar(&mut kinds);
        assert_eq!(kinds[0].ar.group, "serving.knative.dev");
        assert_eq!(find_kind(&kinds, "svc").unwrap().ar.group, "");
        assert_eq!(find_kind(&kinds, "Service").unwrap().ar.group, "");
        assert_eq!(find_kind(&kinds, "roles").unwrap().ar.group, "rbac.authorization.k8s.io");
        assert_eq!(find_kind(&kinds, "services.serving.knative.dev").unwrap().ar.group, "serving.knative.dev");
        assert_eq!(find_kind(&kinds, "roles.iam.services.k8s.aws").unwrap().ar.group, "iam.services.k8s.aws");
    }
}
