//! Writes: scale, restart, patch, apply, create, replace, delete, rollback, debug, drain, node shell, GitOps actions.

use anyhow::{Context as _, Result};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Client;
use kube::api::{Api, DynamicObject, ListParams};

use super::{Kind, ar_of, list_values, run, run_abortable, spawn_detached};

pub(super) fn dyn_api(client: Client, kind: &Kind, ns: Option<&str>) -> Api<DynamicObject> {
    match (kind.namespaced, ns) {
        (true, Some(ns)) => Api::namespaced_with(client, ns, &kind.ar),
        _ => Api::all_with(client, &kind.ar),
    }
}

pub(super) fn patch_params(dry_run: bool) -> kube::api::PatchParams {
    kube::api::PatchParams { dry_run, field_manager: Some("recouvrance-agent".into()), ..Default::default() }
}

pub async fn scale(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    name: String,
    replicas: i32,
    dry_run: bool,
) -> Result<String> {
    run(async move {
        let api = dyn_api(client, &kind, ns.as_deref());
        let patch = kube::api::Patch::Merge(serde_json::json!({ "spec": { "replicas": replicas } }));
        let s = api.patch_scale(&name, &patch_params(dry_run), &patch).await?;
        let now = s.spec.and_then(|sp| sp.replicas).unwrap_or(replicas);
        Ok(format!(
            "{}{} {name} scaled to {}",
            if dry_run { "[dry run] " } else { "" },
            kind.ar.kind,
            crate::plural::count(now, "replica")
        ))
    })
    .await
}

/// The replicas a workload asks for now, from its scale subresource: what `scale` changes.
/// Dropping the future stops the request.
pub async fn replicas(client: Client, kind: Kind, ns: Option<String>, name: String) -> Result<Option<i32>> {
    run_abortable(async move {
        let api = dyn_api(client, &kind, ns.as_deref());
        Ok(api.get_scale(&name).await?.spec.and_then(|s| s.replicas))
    })
    .await
}

/// What `kubectl rollout restart` does: bump a pod template annotation.
pub async fn rollout_restart(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    name: String,
    dry_run: bool,
) -> Result<String> {
    run(async move {
        let api = dyn_api(client, &kind, ns.as_deref());
        let now = jiff::Timestamp::now().to_string();
        let patch = kube::api::Patch::Merge(serde_json::json!({
            "spec": { "template": { "metadata": { "annotations": { "kubectl.kubernetes.io/restartedAt": now } } } }
        }));
        api.patch(&name, &patch_params(dry_run), &patch).await?;
        Ok(format!("{}{} {name} restarted", if dry_run { "[dry run] " } else { "" }, kind.ar.kind))
    })
    .await
}

/// A one-line summary, never the patched object: it may hold Secret values
/// the caller may not see (read it with a `get` that masks them).
pub async fn merge_patch(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    name: String,
    patch: serde_json::Value,
    dry_run: bool,
) -> Result<String> {
    run(async move {
        let api = dyn_api(client, &kind, ns.as_deref());
        let obj = api.patch(&name, &patch_params(dry_run), &kube::api::Patch::Merge(patch)).await?;
        let version = obj.metadata.resource_version.map_or_default(|v| format!(" (resourceVersion {v})"));
        Ok(format!("{}{} {name} patched{version}", if dry_run { "[dry run] " } else { "" }, kind.ar.kind))
    })
    .await
}

/// A server-side dry run of a patch of one object: the object as the server would have it
/// after. Nothing is changed, and dropping the future stops the request. The object may hold
/// Secret values: the caller decides what of it to show.
pub async fn dry_run_patch(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    name: String,
    patch: kube::api::Patch<serde_json::Value>,
) -> Result<serde_json::Value> {
    run_abortable(async move {
        let api = dyn_api(client, &kind, ns.as_deref());
        let obj = api.patch(&name, &patch_params(true), &patch).await?;
        Ok(serde_json::to_value(obj)?)
    })
    .await
}

/// Server-side apply of one object.
pub async fn apply(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    obj: serde_json::Value,
    dry_run: bool,
) -> Result<String> {
    let label = kind.ar.kind.clone();
    let name = obj.pointer("/metadata/name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    apply_value(client, kind, ns, obj, dry_run, false).await?;
    Ok(format!("{}{label} {name} applied", if dry_run { "[dry run] " } else { "" }))
}

/// Server-side apply of one object; returns the object as the server has it after (or
/// would have it, with `dry_run`). `force` takes over fields another manager owns.
pub async fn apply_value(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    obj: serde_json::Value,
    dry_run: bool,
    force: bool,
) -> Result<serde_json::Value> {
    run(async move {
        let name =
            obj.pointer("/metadata/name").and_then(|v| v.as_str()).context("object has no metadata.name")?.to_string();
        let api = dyn_api(client, &kind, ns.as_deref());
        let mut pp = kube::api::PatchParams::apply("recouvrance-agent");
        pp.dry_run = dry_run;
        pp.force = force;
        // Report misspelled fields instead of silently dropping them.
        pp.field_validation = Some(kube::api::ValidationDirective::Strict);
        let applied = api.patch(&name, &pp, &kube::api::Patch::Apply(obj)).await?;
        Ok(serde_json::to_value(applied)?)
    })
    .await
}

/// A strategic merge patch (lists of containers merge by name), like `kubectl patch`'s default.
pub async fn strategic_patch(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    name: String,
    patch: serde_json::Value,
    dry_run: bool,
) -> Result<String> {
    run(async move {
        let api = dyn_api(client, &kind, ns.as_deref());
        api.patch(&name, &patch_params(dry_run), &kube::api::Patch::Strategic(patch)).await?;
        Ok(format!("{}{} {name} patched", if dry_run { "[dry run] " } else { "" }, kind.ar.kind))
    })
    .await
}

/// Delete one object. With `uid`, only that object: one re-created under the same name since
/// the user picked it (a pod replaced by its ReplicaSet, a list that was out of date) is left
/// alone, the server refusing with a conflict. `cascade` says what happens to what it owns;
/// None leaves it to the kind's default.
pub async fn delete(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    name: String,
    uid: Option<String>,
    dry_run: bool,
    cascade: Option<Cascade>,
) -> Result<String> {
    run(async move {
        let api = dyn_api(client, &kind, ns.as_deref());
        let dp = kube::api::DeleteParams {
            dry_run,
            preconditions: preconditions(uid),
            propagation_policy: cascade.map(Cascade::policy),
            ..Default::default()
        };
        api.delete(&name, &dp).await?;
        Ok(format!(
            "{}{} {name} deleted{}",
            if dry_run { "[dry run] " } else { "" },
            kind.ar.kind,
            cascade.map_or("", Cascade::outcome)
        ))
    })
    .await
}

/// What a delete does with the objects the deleted one owns (its ReplicaSets, pods, Jobs),
/// like kubectl's `--cascade`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cascade {
    /// They are deleted after it, by the garbage collector (kubectl's default).
    Background,
    /// They are deleted first; it goes once they are gone.
    Foreground,
    /// They stay, without an owner: how a StatefulSet's volume claim templates or a
    /// workload's selector are changed without stopping its pods.
    Orphan,
}

impl Cascade {
    pub const ALL: [Self; 3] = [Self::Background, Self::Foreground, Self::Orphan];

    /// `background`, `foreground` or `orphan`, as kubectl's `--cascade` takes them.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str().eq_ignore_ascii_case(s.trim()))
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Foreground => "foreground",
            Self::Orphan => "orphan",
        }
    }

    /// The kubectl flag that asks for it.
    pub fn flag(self) -> String {
        format!("--cascade={}", self.as_str())
    }

    const fn policy(self) -> kube::api::PropagationPolicy {
        match self {
            Self::Background => kube::api::PropagationPolicy::Background,
            Self::Foreground => kube::api::PropagationPolicy::Foreground,
            Self::Orphan => kube::api::PropagationPolicy::Orphan,
        }
    }

    /// What a delete's message adds: only the cascades that differ from the usual.
    const fn outcome(self) -> &'static str {
        match self {
            Self::Background => "",
            Self::Foreground => " (what it owns first)",
            Self::Orphan => ", what it owns kept",
        }
    }
}

/// Delete the object a listed row shows, and only it. A row listed from its cells alone
/// (`Row::is_partial`, a big list in every namespace) has no uid: the object's is read
/// first and kept only when the object is not newer than the row (`listed_as`), so one
/// re-created under its name since the list is left alone, as with a uid.
pub async fn delete_row(client: Client, kind: Kind, row: std::sync::Arc<super::Row>) -> Result<String> {
    let uid = if row.is_partial() {
        let (c, k, r) = (client.clone(), kind.clone(), row.clone());
        run(async move {
            let meta = dyn_api(c, &k, r.namespace.as_deref()).get_metadata(&r.name).await?.metadata;
            let created = meta.creation_timestamp.and_then(|t| super::timestamp(t.0));
            if !listed_as(created, r.created) {
                anyhow::bail!("it was re-created since the list was read; refresh and try again");
            }
            Ok(meta.uid)
        })
        .await?
    } else {
        Some(row.uid.clone())
    };
    delete(client, kind, row.namespace.clone(), row.name.clone(), uid, false, None).await
}

/// How far this machine's clock may run behind the API server's: a row's creation time read
/// from its Age (`cells_row`) is this machine's now less the server's count.
const CLOCK_SKEW: jiff::SignedDuration = jiff::SignedDuration::from_secs(30);

/// Whether an object created at `created` is the one a row listed from its cells shows, its
/// creation read from its Age as `listed`. kubectl's Age rounds down, so `listed` is never
/// before the object's creation (give or take `CLOCK_SKEW`); an object re-created after the
/// list is newer than the list, so newer than `listed` too. Unknown times can't tell them apart: the
/// object is taken as the one listed, as before rows had a uid.
fn listed_as(created: Option<jiff::Timestamp>, listed: Option<jiff::Timestamp>) -> bool {
    match (created, listed) {
        (Some(created), Some(listed)) => created <= listed.checked_add(CLOCK_SKEW).unwrap_or(listed),
        _ => true,
    }
}

/// "Only if it is still this object", when its real uid is known (rows of a fast first load
/// have a stand-in: namespace/name).
fn preconditions(uid: Option<String>) -> Option<kube::api::Preconditions> {
    let uid = uid.filter(|u| !u.is_empty() && !u.contains('/'))?;
    Some(kube::api::Preconditions { uid: Some(uid), resource_version: None })
}

/// Whether an error is the API server's 404 (the object does not exist).
pub fn is_not_found(e: &anyhow::Error) -> bool {
    e.chain().any(|c| matches!(c.downcast_ref::<kube::Error>(), Some(kube::Error::Api(r)) if r.code == 404))
}

/// The namespaces the `Namespace` documents of a manifest create, seen in the order its
/// objects are applied. A dry run creates nothing, so the server refuses the dry run of every
/// later object in such a namespace (`namespaces "x" not found`), where the real apply creates
/// the namespace first and goes on. Every dry run of a manifest (the Apply view,
/// `apply_manifest`, `diff_manifest`, the approval preview) says those objects are not checked.
#[derive(Clone, Debug, Default)]
pub struct NewNamespaces(std::collections::HashSet<String>);

impl NewNamespaces {
    /// Counts `doc` when it is a `Namespace`: the documents after it may go in it.
    pub fn saw(&mut self, doc: &serde_json::Value) {
        let is_ns = doc["kind"] == "Namespace" && doc["apiVersion"] == "v1";
        if let Some(name) = doc.pointer("/metadata/name").and_then(|v| v.as_str()).filter(|_| is_ns) {
            self.0.insert(name.to_string());
        }
    }

    /// The namespaces the first `before` of `docs` create.
    pub fn of<'a>(docs: impl IntoIterator<Item = &'a serde_json::Value>, before: usize) -> Self {
        let mut seen = Self::default();
        docs.into_iter().take(before).for_each(|d| seen.saw(d));
        seen
    }

    /// Why the dry run of an object going in `ns` was not checked, when its error `e` only
    /// says that `ns`, a namespace an earlier document creates, doesn't exist yet. `None` for
    /// any other error.
    pub fn not_checked(&self, e: &anyhow::Error, ns: Option<&str>) -> Option<String> {
        let ns = ns.filter(|ns| self.0.contains(*ns))?;
        let missing = e.chain().any(|c| match c.downcast_ref::<kube::Error>() {
            Some(kube::Error::Api(s)) if s.code == 404 => match &s.details {
                Some(d) if !d.kind.is_empty() => d.kind == "namespaces" && d.name == ns,
                _ => s.message.trim() == format!("namespaces \"{ns}\" not found"),
            },
            _ => false,
        });
        missing.then(|| format!("not checked: its namespace {ns} doesn't exist yet, an earlier document creates it"))
    }
}

/// How long controllers get to run their finalizers before "Remove finalizers" clears them.
pub const FINALIZER_GRACE_SECS: u64 = 10;

/// How [`delete_with`] deletes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeleteOptions {
    /// Skip the grace period (`--grace-period=0 --force`).
    pub force: bool,
    /// Clear finalizers when the delete leaves the object stuck terminating. With a
    /// `cascade`, the garbage collector's own (`orphan`, `foregroundDeletion`) stay.
    pub strip_finalizers: bool,
    /// What happens to what it owns; None is the kind's default (background when forced).
    pub cascade: Option<Cascade>,
}

/// Delete with options (see [`DeleteOptions`]). Finalizers are cleared only when the delete
/// leaves the object stuck terminating (already before, or still after
/// `FINALIZER_GRACE_SECS`), so controllers that can still clean up get the chance to.
pub async fn delete_with(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    name: String,
    uid: Option<String>,
    opts: DeleteOptions,
) -> Result<String> {
    let DeleteOptions { force, strip_finalizers, cascade } = opts;
    run(async move {
        let api = dyn_api(client, &kind, ns.as_deref());
        let mut dp = if force {
            kube::api::DeleteParams {
                grace_period_seconds: Some(0),
                propagation_policy: Some(kube::api::PropagationPolicy::Background),
                ..Default::default()
            }
        } else {
            kube::api::DeleteParams::default()
        };
        if let Some(c) = cascade {
            dp.propagation_policy = Some(c.policy());
        }
        dp.preconditions = preconditions(uid);
        let was_stuck = strip_finalizers && stuck_terminating(api.get_opt(&name).await?.as_ref());
        api.delete(&name, &dp).await?;
        let mut stripped = false;
        if strip_finalizers {
            // Give its controllers time to finish, unless it was already stuck before.
            let (step, mut waited) = (std::time::Duration::from_millis(500), std::time::Duration::ZERO);
            let mut current = api.get_opt(&name).await?;
            while !was_stuck
                && stuck_terminating(current.as_ref())
                && waited < std::time::Duration::from_secs(FINALIZER_GRACE_SECS)
            {
                tokio::time::sleep(step).await;
                waited += step;
                current = api.get_opt(&name).await?;
            }
            // A few tries: the garbage collector may take its own finalizer off in between.
            for attempt in 1..=3 {
                let Some(o) = current.as_ref().filter(|o| stuck_terminating(Some(*o))) else { break };
                let had = o.metadata.finalizers.as_deref().unwrap_or_default();
                let kept = finalizers_kept(had, cascade);
                if kept.len() == had.len() {
                    // Only the garbage collector's are left: it removes them itself.
                    break;
                }
                // Kept ones are written back as a list, so only onto the list that was read.
                let patch = if kept.is_empty() {
                    serde_json::json!({"metadata": {"finalizers": null}})
                } else {
                    serde_json::json!({"metadata": {"finalizers": kept, "resourceVersion": o.metadata.resource_version}})
                };
                match api.patch(&name, &patch_params(false), &kube::api::Patch::Merge(&patch)).await {
                    // Its finalizers completed in between.
                    Err(kube::Error::Api(e)) if e.code == 404 => break,
                    Err(kube::Error::Api(e)) if e.code == 409 && attempt < 3 => current = api.get_opt(&name).await?,
                    r => {
                        r?;
                        stripped = true;
                        break;
                    }
                }
            }
        }
        Ok(format!(
            "{} {name} deleted{}{}{}",
            kind.ar.kind,
            if force { " (forced)" } else { "" },
            cascade.map_or("", Cascade::outcome),
            if stripped { ", finalizers removed" } else { "" }
        ))
    })
    .await
}

/// The garbage collector's own finalizers, put on by a delete's cascade: `orphan` takes the
/// owner off what it owns before the object goes, `foregroundDeletion` deletes those first.
const GC_FINALIZERS: [&str; 2] = ["orphan", "foregroundDeletion"];

/// The finalizers "Remove finalizers" leaves on an object. With a cascade asked for, the
/// garbage collector's stay: without `orphan`, the object would go while what it owns still
/// points to it, and the collector would then delete those, the very pods the user kept.
fn finalizers_kept(finalizers: &[String], cascade: Option<Cascade>) -> Vec<String> {
    if cascade.is_none() {
        return Vec::new();
    }
    finalizers.iter().filter(|f| GC_FINALIZERS.contains(&f.as_str())).cloned().collect()
}

/// Deleted, but kept by finalizers.
fn stuck_terminating(o: Option<&DynamicObject>) -> bool {
    o.is_some_and(|o| {
        o.metadata.deletion_timestamp.is_some() && o.metadata.finalizers.as_ref().is_some_and(|f| !f.is_empty())
    })
}

/// Evict one pod through the Eviction API, as a drain does for each of its pods: unlike a
/// delete, the API server refuses it when a PodDisruptionBudget would be broken, and the
/// error then names that budget. With `uid`, only that pod (see [`delete`]).
pub async fn evict(client: Client, ns: String, name: String, uid: Option<String>, dry_run: bool) -> Result<String> {
    run(async move {
        let api: Api<Pod> = Api::namespaced(client, &ns);
        let ep = kube::api::EvictParams {
            delete_options: Some(kube::api::DeleteParams { preconditions: preconditions(uid), ..Default::default() }),
            post_options: kube::api::PostParams { dry_run, ..Default::default() },
        };
        if let Err(e) = api.evict(&name, &ep).await {
            // The budget's refusal alone: kube's error would show only the generic message.
            let said = match &e {
                kube::Error::Api(s) => eviction_refusal(s),
                _ => None,
            };
            return Err(said.map_or_else(|| e.into(), anyhow::Error::msg));
        }
        Ok(format!("{}Pod {name} evicted", if dry_run { "[dry run] " } else { "" }))
    })
    .await
}

/// Why the API server refused an eviction for a PodDisruptionBudget, naming the budget: a 429
/// whose causes say which (`The disruption budget web needs 2 healthy pods and has 2
/// currently`). None for any other error, a 429 of API throttling too.
pub fn eviction_refusal(s: &kube::core::Status) -> Option<String> {
    let causes = s.details.as_ref().map_or_default(|d| d.causes.as_slice());
    let budget_cause = causes.iter().any(|c| c.reason == "DisruptionBudget");
    if s.code != 429 || !(budget_cause || s.message.contains("disruption budget")) {
        return None;
    }
    let said: Vec<String> = causes
        .iter()
        .filter(|c| c.reason == "DisruptionBudget" && !c.message.is_empty())
        .map(|c| {
            let budget = c.message.strip_prefix("The disruption budget ").and_then(|m| m.split_whitespace().next());
            match budget {
                Some(b) => format!("PodDisruptionBudget {b} refuses it: {}", c.message.trim()),
                None => c.message.trim().to_string(),
            }
        })
        .collect();
    if said.is_empty() {
        // An older API server, or one that says no more: its own message.
        return Some(format!("refused by a PodDisruptionBudget: {}", s.message.trim()));
    }
    Some(said.join("; "))
}

/// An eviction's error as said to people: the budget that refused it when there is one.
fn eviction_error(e: &kube::Error) -> String {
    match e {
        kube::Error::Api(s) => eviction_refusal(s).unwrap_or_else(|| e.to_string()),
        _ => e.to_string(),
    }
}

/// The annotation the External Secrets Operator watches to fetch an `ExternalSecret` from its
/// store now instead of at its next `refreshInterval`.
pub const FORCE_SYNC: &str = "force-sync";

/// Ask the External Secrets Operator to fetch an `ExternalSecret` again now, as its docs say:
/// `kubectl annotate externalsecret <name> force-sync=$(date +%s) --overwrite`. A new value
/// each time, so a second refresh is a change the operator sees too.
pub async fn force_sync_external_secret(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    name: String,
    dry_run: bool,
) -> Result<String> {
    let now = jiff::Timestamp::now().as_second().to_string();
    let patch = serde_json::json!({"metadata": {"annotations": {FORCE_SYNC: now}}});
    merge_patch(client, kind.clone(), ns, name.clone(), patch, dry_run).await?;
    Ok(format!(
        "{}{} {name}: refresh asked; the operator fetches it from its store now",
        if dry_run { "[dry run] " } else { "" },
        kind.ar.kind
    ))
}

/// Add an ephemeral debug container to a pod (like `kubectl debug -it --target`)
/// and wait until it runs. Returns the container name.
pub async fn add_debug_container(
    client: Client,
    ns: String,
    pod: String,
    image: String,
    target: Option<String>,
    dry_run: bool,
) -> Result<String> {
    let name = format!("debugger-{}", &uuid::Uuid::new_v4().simple().to_string()[..5]);
    let mut container = serde_json::json!({
        "name": name, "image": image, "stdin": true, "tty": true,
        "command": ["sh"], "terminationMessagePolicy": "File",
    });
    if let Some(t) = target.filter(|t| !t.is_empty()) {
        container["targetContainerName"] = t.into();
    }
    // Namespaces enforcing Pod Security need what `kubectl debug --profile=restricted` sets
    // (non-root, no privileges).
    let secure = |_: &str| {
        serde_json::json!({
            "allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]},
            "runAsNonRoot": true, "runAsUser": 65534, "seccompProfile": {"type": "RuntimeDefault"},
        })
    };
    let added = add_ephemeral(client, ns, pod, container, secure, dry_run).await?;
    Ok(if dry_run { format!("[dry run] debug container {added} accepted") } else { added })
}

/// Add ephemeral container `container` (its `name` set) to a pod and wait until it runs;
/// returns its name. Refused by Pod Security, it is tried once more with the
/// `securityContext` that `secure` gives for the level that refused (`baseline`,
/// `restricted`).
pub(crate) async fn add_ephemeral(
    client: Client,
    ns: String,
    pod: String,
    mut container: serde_json::Value,
    secure: impl FnOnce(&str) -> serde_json::Value + Send + 'static,
    dry_run: bool,
) -> Result<String> {
    run(async move {
        let api: Api<Pod> = Api::namespaced(client, &ns);
        let name = container["name"].as_str().unwrap_or_default().to_string();
        let pp = kube::api::PatchParams { dry_run, ..Default::default() };
        let patch = serde_json::json!({"spec": {"ephemeralContainers": [container.clone()]}});
        if let Err(e) = api.patch_ephemeral_containers(&pod, &pp, &kube::api::Patch::Strategic(&patch)).await {
            let Some(level) = pod_security_level(&e.to_string()) else { return Err(e.into()) };
            container["securityContext"] = secure(&level);
            let patch = serde_json::json!({"spec": {"ephemeralContainers": [container]}});
            api.patch_ephemeral_containers(&pod, &pp, &kube::api::Patch::Strategic(&patch)).await?;
        }
        if dry_run {
            return Ok(name);
        }
        for _ in 0..120 {
            let p = api.get(&pod).await?;
            let st = p.status.and_then(|s| s.ephemeral_container_statuses).unwrap_or_default();
            if let Some(cs) = st.iter().find(|c| c.name == name) {
                let state = cs.state.clone().unwrap_or_default();
                if state.running.is_some() {
                    return Ok(name);
                }
                // An image that can't be pulled, or a container the kubelet won't start (one
                // that would run as root in a pod that says non-root).
                if let Some(w) = state.waiting.as_ref().filter(|w| {
                    matches!(
                        w.reason.as_deref(),
                        Some("ErrImagePull" | "ImagePullBackOff" | "InvalidImageName" | "CreateContainerConfigError")
                    )
                }) {
                    anyhow::bail!(
                        "{}: {}",
                        w.reason.clone().unwrap_or_default(),
                        w.message.clone().unwrap_or_default()
                    );
                }
                if let Some(t) = state.terminated {
                    anyhow::bail!("debug container exited: {}", t.reason.unwrap_or_default());
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        anyhow::bail!("debug container {name} did not start within 60s")
    })
    .await
}

/// The Pod Security level an API error says refused a change (`violates PodSecurity
/// "restricted:latest"` gives `restricted`), or none when it isn't such a refusal.
pub(crate) fn pod_security_level(error: &str) -> Option<String> {
    let (_, after) = error.split_once("PodSecurity")?;
    let level = after.trim_start().strip_prefix('"').unwrap_or_default();
    let level: String = level.chars().take_while(char::is_ascii_alphabetic).collect();
    Some(if level.is_empty() { "restricted".to_string() } else { level })
}

pub use recouvrance_core::gate::NODE_SHELL_NS;

/// Start a privileged pod on `node` that enters the host's namespaces (a node
/// shell), wait for it to run, and return its name. It deletes itself after
/// four hours at most; callers delete it when done. If the caller stops waiting
/// (its page closed), the pod is deleted as soon as it exists.
pub async fn create_node_shell(client: Client, node: String, image: String, dry_run: bool) -> Result<String> {
    let (tx, rx) = futures::channel::oneshot::channel::<Result<String>>();
    let cleanup = client.clone();
    spawn_detached(async move {
        let result = start_node_shell(client, node, image, dry_run).await;
        if let Err(Ok(name)) = tx.send(result)
            && !dry_run
        {
            delete_node_shell(cleanup, name);
        }
    });
    rx.await.map_err(|_| anyhow::anyhow!("node shell creation stopped"))?
}

async fn start_node_shell(client: Client, node: String, image: String, dry_run: bool) -> Result<String> {
    run(async move {
        let api: Api<Pod> = Api::namespaced(client, NODE_SHELL_NS);
        let name = format!("recouvrance-node-shell-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
        let pod: Pod = serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": NODE_SHELL_NS, "labels": {"app.kubernetes.io/managed-by": "recouvrance", "recouvrance/node-shell": "true"}},
            "spec": {
                "nodeName": node,
                "hostPID": true, "hostNetwork": true, "hostIPC": true,
                "restartPolicy": "Never",
                "activeDeadlineSeconds": 14400,
                "terminationGracePeriodSeconds": 0,
                "priorityClassName": "system-node-critical",
                "tolerations": [{"operator": "Exists"}],
                "containers": [{
                    "name": "shell", "image": image,
                    "stdin": true, "tty": true,
                    "command": ["nsenter", "--target", "1", "--mount", "--uts", "--ipc", "--net", "--pid", "--", "sh", "-c", "command -v bash >/dev/null && exec bash -l || exec sh -l"],
                    "securityContext": {"privileged": true},
                }],
            },
        }))?;
        let pp = kube::api::PostParams { dry_run, ..Default::default() };
        if let Err(e) = api.create(&pp, &pod).await {
            // The server may have stored it before the answer was lost (a timeout, a dropped
            // connection, a 504 from a load balancer): the name is ours alone, so delete it.
            if !dry_run && may_have_stored(&e) {
                remove_node_shell(&api, &name).await;
            }
            return Err(e.into());
        }
        if dry_run {
            return Ok(format!("[dry run] node shell pod {name} accepted on {NODE_SHELL_NS}"));
        }
        // Delete the pod on every way out but a running shell: it is privileged.
        let started = wait_node_shell(&api, &name).await;
        if started.is_err() {
            remove_node_shell(&api, &name).await;
        }
        started.map(|()| name)
    })
    .await
}

/// A create that failed with this error may still have stored the object: only a refusal
/// (a 4xx other than a conflict) says for sure it did not.
pub(super) fn may_have_stored(e: &kube::Error) -> bool {
    !matches!(e, kube::Error::Api(s) if (400..500).contains(&s.code) && s.code != 409)
}

/// Wait for a node shell pod to run, or say why it will not.
async fn wait_node_shell(api: &Api<Pod>, name: &str) -> Result<()> {
    for _ in 0..120 {
        let p = api.get(name).await?;
        let phase = p.status.as_ref().and_then(|s| s.phase.clone()).unwrap_or_default();
        if phase == "Running" {
            return Ok(());
        }
        if phase == "Failed" || phase == "Succeeded" {
            anyhow::bail!("node shell pod ended ({phase})");
        }
        let waiting = p
            .status
            .and_then(|s| s.container_statuses)
            .unwrap_or_default()
            .into_iter()
            .find_map(|c| c.state.and_then(|s| s.waiting));
        if let Some(w) = waiting.filter(|w| {
            matches!(w.reason.as_deref(), Some("ErrImagePull" | "ImagePullBackOff" | "CreateContainerConfigError"))
        }) {
            anyhow::bail!("{}: {}", w.reason.unwrap_or_default(), w.message.unwrap_or_default());
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    anyhow::bail!("node shell pod did not start within 60s")
}

/// Delete a node shell pod in the background (when its page goes away).
pub fn delete_node_shell(client: Client, name: String) {
    spawn_detached(async move {
        remove_node_shell(&Api::namespaced(client, NODE_SHELL_NS), &name).await;
    });
}

/// Delete a node shell pod now, trying again a few times: the error that made us give up on
/// it (a 429, a 5xx, a network blip) often fails the first delete too.
async fn remove_node_shell(api: &Api<Pod>, name: &str) {
    let dp = kube::api::DeleteParams { grace_period_seconds: Some(0), ..Default::default() };
    for _ in 0..5 {
        match api.delete(name, &dp).await {
            Ok(_) => return,
            // Gone already, or refused: trying again won't help.
            Err(kube::Error::Api(e)) if e.code != 429 && e.code < 500 => return,
            Err(_) => tokio::time::sleep(RETRY_AFTER).await,
        }
    }
}

/// How long a delete that failed waits before it is tried again (a moment in tests).
pub(super) const RETRY_AFTER: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 10 } else { 2000 });

/// Ask Flux to reconcile now (what `flux reconcile` does).
pub async fn flux_reconcile(client: Client, kind: Kind, ns: Option<String>, name: String) -> Result<String> {
    let now = jiff::Timestamp::now().to_string();
    merge_patch(
        client,
        kind,
        ns,
        name,
        serde_json::json!({"metadata": {"annotations": {"reconcile.fluxcd.io/requestedAt": now}}}),
        false,
    )
    .await
}

/// Replace an object with an edited version (what `kubectl edit` does).
/// The resourceVersion in `obj` guards against overwriting newer changes.
pub async fn replace(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    obj: serde_json::Value,
    dry_run: bool,
) -> Result<String> {
    run(async move {
        let name = obj.pointer("/metadata/name").and_then(|v| v.as_str()).context("no metadata.name")?.to_string();
        let dynobj: DynamicObject = serde_json::from_value(obj)?;
        let api = dyn_api(client, &kind, ns.as_deref());
        let pp = kube::api::PostParams { dry_run, field_manager: Some("recouvrance".into()) };
        api.replace(&name, &pp, &dynobj).await?;
        Ok(format!("{}{} {name} updated", if dry_run { "[dry run] " } else { "" }, kind.ar.kind))
    })
    .await
}

/// What `kubectl create job --from=cronjob/X` does.
pub async fn trigger_cronjob(client: Client, ns: String, name: String) -> Result<String> {
    trigger_cronjob_opts(client, ns, name, false).await
}

/// The start of a manual Job's name; a number from the clock follows.
pub fn manual_job_prefix(cronjob: &str) -> String {
    format!("{}-manual-", cronjob.chars().take(40).collect::<String>())
}

/// A manual Job's name: the prefix and a number from the clock.
pub fn manual_job_name(cronjob: &str) -> String {
    format!("{}{}", manual_job_prefix(cronjob), jiff::Timestamp::now().as_second() % 100_000)
}

pub async fn trigger_cronjob_opts(client: Client, ns: String, name: String, dry_run: bool) -> Result<String> {
    let job_name = manual_job_name(&name);
    trigger_cronjob_named(client, ns, name, job_name, dry_run).await
}

/// [`trigger_cronjob_opts`] with the Job's name chosen by the caller.
pub async fn trigger_cronjob_named(
    client: Client,
    ns: String,
    name: String,
    job_name: String,
    dry_run: bool,
) -> Result<String> {
    use k8s_openapi::api::batch::v1::{CronJob, Job};
    run(async move {
        let cronjobs: Api<CronJob> = Api::namespaced(client.clone(), &ns);
        let cj = cronjobs.get(&name).await?;
        let template = cj.spec.context("cronjob has no spec")?.job_template;
        let mut annotations = template.metadata.as_ref().and_then(|m| m.annotations.clone()).unwrap_or_default();
        annotations.insert("cronjob.kubernetes.io/instantiate".into(), "manual".into());
        let job = Job {
            metadata: ObjectMeta {
                name: Some(job_name.clone()),
                namespace: Some(ns.clone()),
                labels: template.metadata.as_ref().and_then(|m| m.labels.clone()),
                annotations: Some(annotations),
                owner_references: Some(vec![k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference {
                    api_version: "batch/v1".into(),
                    kind: "CronJob".into(),
                    name: name.clone(),
                    uid: cj.metadata.uid.clone().unwrap_or_default(),
                    controller: Some(true),
                    block_owner_deletion: None,
                }]),
                ..Default::default()
            },
            spec: template.spec,
            ..Default::default()
        };
        let jobs: Api<Job> = Api::namespaced(client, &ns);
        jobs.create(&kube::api::PostParams { dry_run, field_manager: Some("recouvrance".into()) }, &job).await?;
        Ok(format!("{}Job {job_name} created from CronJob {name}", if dry_run { "[dry run] " } else { "" }))
    })
    .await
}

/// What a drain did.
pub struct Drained {
    pub node: String,
    pub evicted: usize,
    /// DaemonSet, static and finished pods.
    pub skipped: usize,
    /// Pods whose eviction was refused: namespace, name and the API error.
    pub refused: Vec<(String, String, String)>,
    /// Pods no controller manages, left in place: namespace and name.
    pub unmanaged: Vec<(String, String)>,
    /// Pods left in place on request (an agent's rules deny deleting them): namespace,
    /// name and why.
    pub kept: Vec<(String, String, String)>,
}

impl Drained {
    /// What to tell the user. Every pod is counted, but only those `show` accepts are named.
    pub fn summary(&self, show: impl Fn(&str, &str) -> bool) -> String {
        let listed = |names: Vec<String>, sep: &str| {
            if names.is_empty() {
                String::new()
            } else {
                format!(": {}", names.into_iter().take(5).collect::<Vec<_>>().join(sep))
            }
        };
        let mut msg = format!(
            "Node {} cordoned; {} evicted, {} skipped (DaemonSet/static/finished)",
            self.node,
            crate::plural::count(self.evicted, "pod"),
            self.skipped
        );
        if !self.refused.is_empty() {
            let names = self
                .refused
                .iter()
                .filter(|(ns, n, _)| show(ns, n))
                .map(|(ns, n, e)| format!("{ns}/{n}: {e}"))
                .collect();
            msg.push_str(&format!(
                "; {} refused (likely a PodDisruptionBudget, retry later){}",
                self.refused.len(),
                listed(names, "; ")
            ));
        }
        if !self.unmanaged.is_empty() {
            let names =
                self.unmanaged.iter().filter(|(ns, n)| show(ns, n)).map(|(ns, n)| format!("{ns}/{n}")).collect();
            msg.push_str(&format!(
                "; {} not evicted, no controller would recreate them (delete them yourself, or `kubectl drain --force`){}",
                self.unmanaged.len(),
                listed(names, ", ")
            ));
        }
        if !self.kept.is_empty() {
            let names = self
                .kept
                .iter()
                .filter(|(ns, n, _)| show(ns, n))
                .map(|(ns, n, why)| format!("{ns}/{n}: {why}"))
                .collect();
            msg.push_str(&format!("; {} not evicted{}", self.kept.len(), listed(names, "; ")));
        }
        msg
    }
}

/// What `kubectl drain --ignore-daemonsets --delete-emptydir-data` does:
/// cordon, then evict every pod except DaemonSet and static pods. Evictions
/// respect PodDisruptionBudgets; refused ones are reported, not forced. Pods no
/// controller manages would be gone for good, so (like kubectl without
/// `--force`) they are left in place and reported. `stop` is asked before each eviction
/// and ends the drain when it gives a reason (write mode or agent access turned off, or
/// the agent's rules changed, while the drain ran); the node stays cordoned.
pub async fn drain(client: Client, node: String, stop: impl Fn() -> Option<String> + Send + 'static) -> Result<String> {
    Ok(drain_report(client, node, stop, |_, _| None).await?.summary(|_, _| true))
}

/// [`drain`], returning what it did. `keep(namespace, name)` is asked about each pod right
/// before its eviction, after `stop`, and leaves it in place when it gives a reason.
pub async fn drain_report(
    client: Client,
    node: String,
    stop: impl Fn() -> Option<String> + Send + 'static,
    keep: impl Fn(&str, &str) -> Option<String> + Send + 'static,
) -> Result<Drained> {
    run(async move {
        let nodes: Api<k8s_openapi::api::core::v1::Node> = Api::all(client.clone());
        nodes
            .patch(
                &node,
                &patch_params(false),
                &kube::api::Patch::Merge(serde_json::json!({"spec": {"unschedulable": true}})),
            )
            .await?;
        let pods: Api<Pod> = Api::all(client.clone());
        let on_node = pods.list(&ListParams::default().fields(&format!("spec.nodeName={node}"))).await?;
        let mut out =
            Drained { node, evicted: 0, skipped: 0, refused: Vec::new(), unmanaged: Vec::new(), kept: Vec::new() };
        for p in on_node.items {
            let owners = p.metadata.owner_references.clone().unwrap_or_default();
            let daemon = owners.iter().any(|o| o.kind == "DaemonSet");
            let mirror = p.metadata.annotations.as_ref().is_some_and(|a| a.contains_key("kubernetes.io/config.mirror"));
            let done = matches!(p.status.as_ref().and_then(|s| s.phase.as_deref()), Some("Succeeded" | "Failed"));
            if daemon || mirror || done {
                out.skipped += 1;
                continue;
            }
            let (Some(ns), Some(name)) = (p.metadata.namespace.clone(), p.metadata.name.clone()) else { continue };
            if !owners.iter().any(|o| o.controller == Some(true)) {
                out.unmanaged.push((ns, name));
                continue;
            }
            if let Some(reason) = stop() {
                anyhow::bail!(
                    "drain of {} stopped after {}: {reason}; the node stays cordoned",
                    out.node,
                    crate::plural::count(out.evicted, "eviction")
                );
            }
            if let Some(reason) = keep(&ns, &name) {
                out.kept.push((ns, name, reason));
                continue;
            }
            let api: Api<Pod> = Api::namespaced(client.clone(), &ns);
            match api.evict(&name, &Default::default()).await {
                Ok(_) => out.evicted += 1,
                Err(e) => out.refused.push((ns, name, eviction_error(&e))),
            }
        }
        Ok(out)
    })
    .await
}

/// Roll a Deployment, StatefulSet or DaemonSet back to an older pod template, like
/// `kubectl rollout undo --to-revision`. `template` is the revision's pod template
/// (from a ReplicaSet or a ControllerRevision); it replaces the current one.
pub async fn rollback(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    name: String,
    template: serde_json::Value,
    dry_run: bool,
) -> Result<String> {
    run(async move {
        let mut template = template;
        if let Some(labels) = template.pointer_mut("/metadata/labels").and_then(|l| l.as_object_mut()) {
            labels.remove("pod-template-hash");
        }
        if let Some(t) = template.as_object_mut() {
            t.insert("$patch".into(), "replace".into());
        }
        let api = dyn_api(client, &kind, ns.as_deref());
        let patch = kube::api::Patch::Strategic(serde_json::json!({ "spec": { "template": template } }));
        api.patch(&name, &patch_params(dry_run), &patch).await?;
        Ok(format!("{}{} {name} rolled back", if dry_run { "[dry run] " } else { "" }, kind.ar.kind))
    })
    .await
}

/// A StatefulSet's or DaemonSet's ControllerRevisions, shaped like ReplicaSets
/// (revision annotation, spec.template) so the Revisions tab treats them alike. A list
/// that fails is an error, not "no revisions".
pub async fn controller_revisions(client: Client, ns: String, owner_uid: String) -> Result<Vec<serde_json::Value>> {
    let ar = ar_of::<k8s_openapi::api::apps::v1::ControllerRevision>();
    Ok(owned_revisions(list_values(client, ar, Some(ns), None).await?, &owner_uid))
}

/// The revisions `owner_uid` owns, shaped like ReplicaSets.
fn owned_revisions(items: Vec<serde_json::Value>, owner_uid: &str) -> Vec<serde_json::Value> {
    items
        .into_iter()
        .filter(|r| {
            r.pointer("/metadata/ownerReferences")
                .and_then(|o| o.as_array())
                .is_some_and(|o| o.iter().any(|x| x["uid"].as_str() == Some(owner_uid)))
        })
        .map(|r| {
            serde_json::json!({
                "kind": "ControllerRevision",
                "metadata": {
                    "name": r.pointer("/metadata/name"),
                    "creationTimestamp": r.pointer("/metadata/creationTimestamp"),
                    "annotations": { "deployment.kubernetes.io/revision": r["revision"].as_i64().unwrap_or(0).to_string() },
                },
                "spec": { "template": r.pointer("/data/spec/template").cloned().unwrap_or_default() },
            })
        })
        .collect()
}

/// Create one object (fails if it exists, like `kubectl create`).
pub async fn create(
    client: Client,
    kind: Kind,
    ns: Option<String>,
    obj: serde_json::Value,
    dry_run: bool,
) -> Result<String> {
    run(async move {
        let name = obj.pointer("/metadata/name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let dynobj: DynamicObject = serde_json::from_value(obj)?;
        let api = dyn_api(client, &kind, ns.as_deref());
        let pp = kube::api::PostParams { dry_run, field_manager: Some("recouvrance".into()) };
        api.create(&pp, &dynobj).await?;
        Ok(format!("{}{} {name} created", if dry_run { "[dry run] " } else { "" }, kind.ar.kind))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An object whose namespace an earlier document creates is not checked by a dry run; any
    /// other refusal still fails it.
    #[test]
    fn a_namespace_the_manifest_creates_first_leaves_its_objects_unchecked() {
        let details = |kind: &str, name: &str| -> kube::core::response::StatusDetails {
            serde_json::from_value(serde_json::json!({"kind": kind, "name": name})).unwrap()
        };
        let refused = |code: u16, msg: &str, d: Option<kube::core::response::StatusDetails>| -> anyhow::Error {
            let mut s = kube::core::Status::failure(msg, "NotFound").with_code(code);
            if let Some(d) = d {
                s = s.with_details(d);
            }
            anyhow::Error::new(kube::Error::Api(s.boxed())).context("apply Deployment web")
        };
        let missing = |ns: &str, with_details: bool| {
            refused(404, &format!("namespaces \"{ns}\" not found"), with_details.then(|| details("namespaces", ns)))
        };
        let ns = |name: &str| serde_json::json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}});
        let cm =
            serde_json::json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "a", "namespace": "new"}});
        let docs = [ns("new"), cm, ns("later")];
        let before = |i| NewNamespaces::of(&docs, i);
        for with_details in [true, false] {
            let said = before(1).not_checked(&missing("new", with_details), Some("new"));
            assert!(said.as_deref().is_some_and(|s| s.contains("namespace new")), "{said:?}");
            // Not a namespace the manifest creates, or not before this object.
            assert_eq!(before(0).not_checked(&missing("new", with_details), Some("new")), None);
            assert_eq!(before(3).not_checked(&missing("other", with_details), Some("other")), None);
            assert_eq!(before(2).not_checked(&missing("later", with_details), Some("later")), None);
            // Another namespace missing than the object's own.
            assert_eq!(before(3).not_checked(&missing("later", with_details), Some("new")), None);
            // A cluster-scoped object has no namespace.
            assert_eq!(before(1).not_checked(&missing("new", with_details), None), None);
        }
        // Any other error of an object in a new namespace still fails it.
        assert_eq!(before(1).not_checked(&refused(404, "configmaps \"a\" not found", None), Some("new")), None);
        assert_eq!(before(1).not_checked(&refused(422, "namespaces \"new\" not found", None), Some("new")), None);
        let other = refused(404, "namespaces \"new\" not found", Some(details("configmaps", "new")));
        assert_eq!(before(1).not_checked(&other, Some("new")), None);
        assert_eq!(before(1).not_checked(&anyhow::anyhow!("namespaces \"new\" not found"), Some("new")), None);
        // A Namespace of another apiVersion isn't one.
        let odd = serde_json::json!({"apiVersion": "example.io/v1", "kind": "Namespace", "metadata": {"name": "new"}});
        assert_eq!(NewNamespaces::of([&odd], 1).not_checked(&missing("new", true), Some("new")), None);
    }

    #[test]
    fn pod_security_refusals_name_their_level() {
        let refused = |level: &str| {
            format!(
                "ApiError: pods \"web\" is forbidden: violates PodSecurity \"{level}\": allowPrivilegeEscalation != false"
            )
        };
        assert_eq!(pod_security_level(&refused("restricted:latest")).as_deref(), Some("restricted"));
        assert_eq!(pod_security_level(&refused("baseline:v1.33")).as_deref(), Some("baseline"));
        // Said without a level: the strictest.
        assert_eq!(pod_security_level("violates PodSecurity").as_deref(), Some("restricted"));
        assert_eq!(pod_security_level("pods \"web\" not found"), None);
    }

    #[test]
    fn a_node_shell_is_cleaned_up_unless_the_create_was_refused() {
        let api = |code| kube::Error::Api(kube::core::Status::failure("x", "x").with_code(code).boxed());
        for refused in [400, 403, 404, 422, 429] {
            assert!(!may_have_stored(&api(refused)), "{refused}");
        }
        for unsure in [409, 500, 504] {
            assert!(may_have_stored(&api(unsure)), "{unsure}");
        }
        // No answer at all (a timeout, a dropped connection).
        assert!(may_have_stored(&kube::Error::Service("timed out".into())));
    }

    #[test]
    fn drain_summary_names_only_the_pods_shown() {
        let d = Drained {
            node: "n1".into(),
            evicted: 3,
            skipped: 1,
            refused: vec![("a".into(), "web-1".into(), "pdb".into()), ("b".into(), "db-0".into(), "pdb".into())],
            unmanaged: vec![("b".into(), "bare".into())],
            kept: vec![("b".into(), "cache-0".into(), "denied".into())],
        };
        let all = d.summary(|_, _| true);
        assert!(
            all.contains("a/web-1: pdb; b/db-0: pdb")
                && all.contains("them yourself, or `kubectl drain --force`): b/bare"),
            "{all}"
        );
        let some = d.summary(|ns, _| ns == "a");
        assert!(some.contains("2 refused") && some.contains("a/web-1") && some.contains("1 not evicted"), "{some}");
        assert!(!some.contains("db-0") && !some.contains("bare") && !some.contains("--force`):"), "{some}");
        assert!(all.contains("1 not evicted: b/cache-0: denied") && !some.contains("cache-0"), "{all}");
    }

    #[test]
    fn controller_revisions_keep_the_owners_shaped_like_replicasets() {
        let rev = |name: &str, owner: &str, n: i64| {
            serde_json::json!({
                "metadata": {"name": name, "ownerReferences": [{"uid": owner}]},
                "revision": n,
                "data": {"spec": {"template": {"spec": {"containers": []}}}},
            })
        };
        let shaped = owned_revisions(vec![rev("db-1", "a", 1), rev("other-1", "b", 1), rev("db-2", "a", 2)], "a");
        assert_eq!(shaped.len(), 2);
        assert_eq!(shaped[1].pointer("/metadata/annotations/deployment.kubernetes.io~1revision"), Some(&"2".into()));
        assert!(shaped[1].pointer("/spec/template/spec").is_some());
    }

    #[test]
    fn deletes_are_pinned_to_the_object_picked() {
        assert_eq!(preconditions(Some("0b3c-uid".into())).and_then(|p| p.uid).as_deref(), Some("0b3c-uid"));
        // A stand-in uid (namespace/name) or none: nothing to pin to.
        assert!(preconditions(Some("shop/web-1".into())).is_none());
        assert!(preconditions(Some(String::new())).is_none());
        assert!(preconditions(None).is_none());
    }

    #[test]
    fn stuck_only_when_finalizers_hold_a_deleted_object() {
        let obj = |deleted: bool, finalizers: Option<Vec<String>>| -> DynamicObject {
            let mut meta = serde_json::json!({"name": "x", "finalizers": finalizers});
            if deleted {
                meta["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
            }
            serde_json::from_value(
                serde_json::json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": meta}),
            )
            .unwrap()
        };
        let held = Some(vec!["kubernetes.io/pvc-protection".to_string()]);
        assert!(stuck_terminating(Some(&obj(true, held.clone()))));
        assert!(!stuck_terminating(Some(&obj(false, held))));
        assert!(!stuck_terminating(Some(&obj(true, Some(vec![])))));
        assert!(!stuck_terminating(Some(&obj(true, None))));
        assert!(!stuck_terminating(None));
    }

    /// The status the API server sends when a budget refuses an eviction.
    fn refused(code: u16, message: &str, causes: &[(&str, &str)]) -> kube::core::Status {
        serde_json::from_value(serde_json::json!({
            "status": "Failure",
            "code": code,
            "reason": "TooManyRequests",
            "message": message,
            "details": {"causes": causes.iter().map(|(r, m)| serde_json::json!({"reason": r, "message": m})).collect::<Vec<_>>()},
        }))
        .unwrap()
    }

    #[test]
    fn an_eviction_refusal_names_its_budget() {
        let generic = "Cannot evict pod as it would violate the pod's disruption budget.";
        let s = refused(
            429,
            generic,
            &[("DisruptionBudget", "The disruption budget web needs 2 healthy pods and has 2 currently")],
        );
        assert_eq!(
            eviction_refusal(&s).as_deref(),
            Some(
                "PodDisruptionBudget web refuses it: The disruption budget web needs 2 healthy pods and has 2 currently"
            )
        );
        // No cause to read: the server's own words, still said as a budget's refusal.
        let s = refused(429, generic, &[]);
        assert_eq!(
            eviction_refusal(&s).as_deref(),
            Some(format!("refused by a PodDisruptionBudget: {generic}").as_str())
        );
        // API throttling is a 429 too, and not a budget's.
        assert_eq!(eviction_refusal(&refused(429, "too many requests, please try again later", &[])), None);
        assert_eq!(eviction_refusal(&refused(404, "pods \"web\" not found", &[])), None);
        let e = kube::Error::Api(
            refused(
                429,
                generic,
                &[("DisruptionBudget", "The disruption budget db needs 1 healthy pods and has 1 currently")],
            )
            .boxed(),
        );
        assert!(eviction_error(&e).starts_with("PodDisruptionBudget db refuses it"), "{}", eviction_error(&e));
    }

    /// A budget's refusal is told by its causes, whatever the message's words; only the
    /// budget's causes are said.
    #[test]
    fn an_eviction_refusal_reads_its_causes() {
        let budget = ("DisruptionBudget", "The disruption budget db needs 1 healthy pods and has 1 currently");
        let said = Some(
            "PodDisruptionBudget db refuses it: The disruption budget db needs 1 healthy pods and has 1 currently",
        );
        assert_eq!(eviction_refusal(&refused(429, "Cannot evict pod.", &[budget])).as_deref(), said);
        let other = ("FieldValueInvalid", "something else");
        assert_eq!(eviction_refusal(&refused(429, "Cannot evict pod.", &[other, budget])).as_deref(), said);
        assert_eq!(eviction_refusal(&refused(429, "Cannot evict pod.", &[other])), None);
    }

    #[test]
    fn removing_finalizers_keeps_the_garbage_collectors_for_a_cascade() {
        let list = |l: &[&str]| l.iter().map(ToString::to_string).collect::<Vec<_>>();
        let had = list(&["example.com/cleanup", "orphan", "foregroundDeletion", "kubernetes"]);
        // An orphan delete keeps `orphan`, or what it owns would be deleted after all.
        assert_eq!(finalizers_kept(&had, Some(Cascade::Orphan)), list(&["orphan", "foregroundDeletion"]));
        assert_eq!(finalizers_kept(&had, Some(Cascade::Foreground)), list(&["orphan", "foregroundDeletion"]));
        assert!(finalizers_kept(&list(&["example.com/cleanup"]), Some(Cascade::Orphan)).is_empty());
        // No cascade asked for: all of them go, as the dialog's kubectl line says.
        assert!(finalizers_kept(&had, None).is_empty());
    }

    #[test]
    fn cascades_read_as_kubectl_writes_them() {
        for c in Cascade::ALL {
            assert_eq!(Cascade::parse(c.as_str()), Some(c));
            assert_eq!(Cascade::parse(&c.as_str().to_uppercase()), Some(c));
        }
        assert_eq!(Cascade::Orphan.flag(), "--cascade=orphan");
        assert_eq!(Cascade::parse("true"), None);
        assert_eq!(Cascade::parse(""), None);
        // Only an orphan delete says what it left.
        assert_eq!(Cascade::Orphan.outcome(), ", what it owns kept");
        assert_eq!(Cascade::Background.outcome(), "");
    }
}

/// What the writes send to the API server, and how they read its answers, against a fake one.
#[cfg(test)]
mod sent {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};

    use super::*;
    use crate::k8s::fake_api::{FakeApi, status, success};

    const WEB: &str = "/apis/apps/v1/namespaces/shop/deployments/web";
    const CFG: &str = "/api/v1/namespaces/shop/configmaps/cfg";

    fn deploy() -> Kind {
        Kind::fake("apps", "Deployment")
    }

    fn config_map() -> Kind {
        Kind::fake("", "ConfigMap")
    }

    fn shop() -> Option<String> {
        Some("shop".into())
    }

    fn web(rv: &str) -> Value {
        json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop", "uid": "u-1", "resourceVersion": rv}})
    }

    /// The ConfigMap `shop/cfg`, deleted (held by `finalizers`) or not.
    fn cfg(deleted: bool, finalizers: &[&str], rv: &str) -> Value {
        let mut meta =
            json!({"name": "cfg", "namespace": "shop", "uid": "u-1", "resourceVersion": rv, "finalizers": finalizers});
        if deleted {
            meta["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
        }
        json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": meta})
    }

    #[tokio::test]
    async fn a_delete_sends_its_dry_run_uid_pin_and_cascade() {
        let api = FakeApi::new(|_, _| (200, success()));
        let said =
            delete(api.client(), deploy(), shop(), "web".into(), Some("u-1".into()), true, Some(Cascade::Orphan))
                .await
                .unwrap();
        assert_eq!(said, "[dry run] Deployment web deleted, what it owns kept");
        let asked = api.asked();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(asked[0].is("DELETE", WEB), "{asked:?}");
        assert_eq!(asked[0].body["dryRun"], json!(["All"]));
        assert_eq!(asked[0].body["preconditions"]["uid"], "u-1");
        assert_eq!(asked[0].body["propagationPolicy"], "Orphan");

        // Not a dry run, nothing to pin to, the kind's own cascade: none of them is sent.
        let api = FakeApi::new(|_, _| (200, success()));
        let said = delete(api.client(), deploy(), shop(), "web".into(), None, false, None).await.unwrap();
        assert_eq!(said, "Deployment web deleted");
        let body = &api.asked()[0].body;
        for unset in ["dryRun", "preconditions", "propagationPolicy", "gracePeriodSeconds"] {
            assert!(body.get(unset).is_none(), "{unset}: {body}");
        }

        // The object was replaced since it was picked: the server's refusal is the answer.
        let api = FakeApi::new(|_, _| (409, status(409, "Precondition failed: UID in precondition: u-1")));
        let refused = delete(api.client(), deploy(), shop(), "web".into(), Some("u-1".into()), false, None).await;
        assert!(format!("{:#}", refused.unwrap_err()).contains("Precondition failed"));
    }

    #[tokio::test]
    async fn a_kind_is_reached_where_it_lives() {
        let api = FakeApi::new(|_, _| (200, success()));
        let mut role = Kind::fake("rbac.authorization.k8s.io", "ClusterRole");
        role.namespaced = false;
        // A namespace given with a cluster-wide kind is not part of its path.
        delete(api.client(), role, shop(), "admin".into(), None, false, None).await.unwrap();
        delete(api.client(), deploy(), shop(), "web".into(), None, false, None).await.unwrap();
        let paths: Vec<String> = api.asked().into_iter().map(|a| a.path).collect();
        assert_eq!(paths, ["/apis/rbac.authorization.k8s.io/v1/clusterroles/admin", WEB]);
    }

    #[tokio::test]
    async fn patches_name_their_field_manager_and_their_dry_run() {
        let scale_of = |n: i32| {
            json!({"apiVersion": "autoscaling/v1", "kind": "Scale", "metadata": {"name": "web", "namespace": "shop"},
                "spec": {"replicas": n}})
        };
        let api = FakeApi::new(move |a, _| match a.method.as_str() {
            "PATCH" if a.path.ends_with("/scale") => (200, scale_of(3)),
            "GET" => (200, scale_of(4)),
            _ => (200, web("8")),
        });
        let c = || api.client();
        let labels = json!({"metadata": {"labels": {"tier": "front"}}});
        let said = merge_patch(c(), deploy(), shop(), "web".into(), labels.clone(), true).await.unwrap();
        assert_eq!(said, "[dry run] Deployment web patched (resourceVersion 8)");
        let paused = json!({"spec": {"paused": true}});
        let said = strategic_patch(c(), deploy(), shop(), "web".into(), paused.clone(), false).await.unwrap();
        assert_eq!(said, "Deployment web patched");
        assert_eq!(
            rollout_restart(c(), deploy(), shop(), "web".into(), false).await.unwrap(),
            "Deployment web restarted"
        );
        let said = scale(c(), deploy(), shop(), "web".into(), 3, true).await.unwrap();
        assert_eq!(said, "[dry run] Deployment web scaled to 3 replicas");
        assert_eq!(replicas(c(), deploy(), shop(), "web".into()).await.unwrap(), Some(4));

        let asked = api.asked();
        let [merged, strategic, restarted, scaled, read] = asked.as_slice() else { panic!("{asked:?}") };
        for (a, dry) in [(merged, true), (strategic, false), (restarted, false), (scaled, true)] {
            assert_eq!(a.method, "PATCH", "{a:?}");
            assert!(a.has("fieldManager=recouvrance-agent"), "{a:?}");
            assert_eq!(a.has("dryRun=All"), dry, "{a:?}");
        }
        assert_eq!((merged.path.as_str(), merged.content_type.as_str()), (WEB, "application/merge-patch+json"));
        assert_eq!(merged.body, labels);
        assert_eq!(strategic.content_type, "application/strategic-merge-patch+json");
        assert_eq!(strategic.body, paused);
        let at = restarted.body.pointer("/spec/template/metadata/annotations/kubectl.kubernetes.io~1restartedAt");
        assert!(at.and_then(Value::as_str).is_some_and(|t| t.parse::<jiff::Timestamp>().is_ok()), "{restarted:?}");
        assert_eq!(scaled.path, format!("{WEB}/scale"));
        assert_eq!(scaled.body, json!({"spec": {"replicas": 3}}));
        assert!(read.is("GET", &format!("{WEB}/scale")), "{read:?}");
    }

    #[tokio::test]
    async fn applies_creates_and_replaces_say_who_wrote_them() {
        let api = FakeApi::new(|_, _| (200, web("9")));
        let c = || api.client();
        let obj = web("3");
        assert_eq!(apply(c(), deploy(), shop(), obj.clone(), true).await.unwrap(), "[dry run] Deployment web applied");
        let back = apply_value(c(), deploy(), shop(), obj.clone(), false, true).await.unwrap();
        assert_eq!(back["metadata"]["resourceVersion"], "9");
        assert_eq!(create(c(), deploy(), shop(), obj.clone(), true).await.unwrap(), "[dry run] Deployment web created");
        assert_eq!(replace(c(), deploy(), shop(), obj.clone(), false).await.unwrap(), "Deployment web updated");
        // An object without a name is refused before anything is sent.
        assert!(apply_value(c(), deploy(), shop(), json!({"kind": "Deployment"}), false, false).await.is_err());

        let asked = api.asked();
        let [dry_apply, forced, created, replaced] = asked.as_slice() else { panic!("{asked:?}") };
        assert!(dry_apply.is("PATCH", WEB) && dry_apply.content_type == "application/apply-patch+yaml");
        assert!(
            dry_apply.has("dryRun=All")
                && dry_apply.has("fieldManager=recouvrance-agent")
                && dry_apply.has("fieldValidation=Strict")
                && !dry_apply.has("force=true"),
            "{dry_apply:?}"
        );
        assert_eq!(dry_apply.body, obj);
        assert!(forced.has("force=true") && !forced.has("dryRun=All"), "{forced:?}");
        assert!(created.is("POST", "/apis/apps/v1/namespaces/shop/deployments"), "{created:?}");
        assert!(created.has("dryRun=All") && created.has("fieldManager=recouvrance"), "{created:?}");
        assert!(replaced.is("PUT", WEB) && !replaced.has("dryRun=All") && replaced.has("fieldManager=recouvrance"));
        // The version read guards against overwriting newer changes.
        assert_eq!(replaced.body["metadata"]["resourceVersion"], "3");
    }

    #[tokio::test]
    async fn rollbacks_and_refreshes_patch_what_they_say() {
        let api = FakeApi::new(|_, _| (200, web("9")));
        let c = || api.client();
        let template = json!({"metadata": {"labels": {"app": "web", "pod-template-hash": "7d9f"}},
            "spec": {"containers": [{"name": "app", "image": "web:1"}]}});
        let said = rollback(c(), deploy(), shop(), "web".into(), template, true).await.unwrap();
        assert_eq!(said, "[dry run] Deployment web rolled back");
        let es = Kind::fake("external-secrets.io", "ExternalSecret");
        let said = force_sync_external_secret(c(), es, shop(), "db".into(), false).await.unwrap();
        assert_eq!(said, "ExternalSecret db: refresh asked; the operator fetches it from its store now");
        let ks = Kind::fake("kustomize.toolkit.fluxcd.io", "Kustomization");
        let said = flux_reconcile(c(), ks, shop(), "apps".into()).await.unwrap();
        assert_eq!(said, "Kustomization apps patched (resourceVersion 9)");

        let asked = api.asked();
        let [rolled, refreshed, reconciled] = asked.as_slice() else { panic!("{asked:?}") };
        assert!(rolled.is("PATCH", WEB) && rolled.has("dryRun=All") && rolled.has("fieldManager=recouvrance-agent"));
        assert_eq!(rolled.content_type, "application/strategic-merge-patch+json");
        // The whole template replaced, without the hash of the ReplicaSet it came from.
        assert_eq!(
            rolled.body,
            json!({"spec": {"template": {"$patch": "replace", "metadata": {"labels": {"app": "web"}},
                "spec": {"containers": [{"name": "app", "image": "web:1"}]}}}})
        );
        assert_eq!(refreshed.path, "/apis/external-secrets.io/v1/namespaces/shop/externalsecrets/db");
        let at = refreshed.body["metadata"]["annotations"][FORCE_SYNC].as_str().unwrap();
        assert!(at.parse::<i64>().is_ok() && !refreshed.has("dryRun=All"), "{refreshed:?}");
        assert!(reconciled.body.pointer("/metadata/annotations/reconcile.fluxcd.io~1requestedAt").is_some());
        assert!(!reconciled.has("dryRun=All") && reconciled.has("fieldManager=recouvrance-agent"));
    }

    fn budget_refusal() -> Value {
        json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure", "code": 429,
            "reason": "TooManyRequests", "message": "Cannot evict pod as it would violate the pod's disruption budget.",
            "details": {"causes": [{"reason": "DisruptionBudget",
                "message": "The disruption budget web needs 2 healthy pods and has 2 currently"}]}})
    }

    fn evicted() -> Value {
        json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success", "code": 201})
    }

    #[tokio::test]
    async fn an_eviction_sends_its_pin_and_dry_run_and_names_the_budget_that_refuses_it() {
        let api = FakeApi::new(|a, _| match a.path.as_str() {
            "/api/v1/namespaces/shop/pods/web-1/eviction" => (201, evicted()),
            _ => (429, budget_refusal()),
        });
        let said = evict(api.client(), "shop".into(), "web-1".into(), Some("u-1".into()), true).await.unwrap();
        assert_eq!(said, "[dry run] Pod web-1 evicted");
        let refused = evict(api.client(), "shop".into(), "web-2".into(), None, false).await.unwrap_err();
        assert!(refused.to_string().starts_with("PodDisruptionBudget web refuses it"), "{refused}");
        let asked = api.asked();
        assert!(asked[0].is("POST", "/api/v1/namespaces/shop/pods/web-1/eviction") && asked[0].has("dryRun=All"));
        assert_eq!(asked[0].body["deleteOptions"]["preconditions"]["uid"], "u-1");
        assert!(!asked[1].has("dryRun=All") && asked[1].body["deleteOptions"].get("preconditions").is_none());
    }

    fn row(uid: &str, created: Option<jiff::Timestamp>) -> Arc<crate::k8s::Row> {
        Arc::new(crate::k8s::Row {
            uid: uid.into(),
            name: "web".into(),
            namespace: shop(),
            created,
            cells: Vec::new(),
            labels: "".into(),
            deleting: false,
            deleted_at: None,
        })
    }

    fn metadata(created: jiff::Timestamp) -> Value {
        json!({"apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata",
            "metadata": {"name": "web", "namespace": "shop", "uid": "u-real", "creationTimestamp": created.to_string()}})
    }

    #[tokio::test]
    async fn a_row_is_deleted_only_while_it_is_the_object_listed() {
        let listed = jiff::Timestamp::from_second(1_800_000_000).unwrap();
        let hour = jiff::SignedDuration::from_hours(1);
        let reading = |created: jiff::Timestamp| {
            FakeApi::new(move |a, _| if a.method == "GET" { (200, metadata(created)) } else { (200, success()) })
        };
        // A row listed from its cells: the object's uid is read, and pins the delete.
        let api = reading(listed - hour);
        let said = delete_row(api.client(), deploy(), row("shop/web", Some(listed))).await.unwrap();
        assert_eq!(said, "Deployment web deleted");
        let asked = api.asked();
        assert!(asked.len() == 2 && asked[0].is("GET", WEB) && asked[1].is("DELETE", WEB), "{asked:?}");
        assert_eq!(asked[1].body["preconditions"]["uid"], "u-real");
        // Re-created since the list: left alone.
        let api = reading(listed + hour);
        let refused = delete_row(api.client(), deploy(), row("shop/web", Some(listed))).await.unwrap_err();
        assert!(refused.to_string().contains("re-created"), "{refused}");
        assert!(api.asked_by("DELETE").is_empty());
        // A row with its object's uid: pinned to it, nothing read first.
        let api = reading(listed);
        delete_row(api.client(), deploy(), row("u-9", Some(listed))).await.unwrap();
        let asked = api.asked();
        assert!(asked.len() == 1 && asked[0].is("DELETE", WEB), "{asked:?}");
        assert_eq!(asked[0].body["preconditions"]["uid"], "u-9");
    }

    /// The ConfigMap `shop/cfg` read as `reads` say, one after the other and the last one
    /// again after them (None is a 404); its patches answered with `patches`' codes the same
    /// way; its delete accepted.
    fn cfg_api(reads: Vec<Option<Value>>, patches: Vec<u16>) -> FakeApi {
        FakeApi::new(move |a, n| match a.method.as_str() {
            "GET" => match reads.get(n - 1).or(reads.last()).cloned().flatten() {
                Some(v) => (200, v),
                None => (404, status(404, "not found")),
            },
            "PATCH" => match patches.get(n - 1).or(patches.last()).copied().unwrap_or(200) {
                200 => (200, cfg(true, &[], "9")),
                code => (code, status(code, "no")),
            },
            _ => (200, success()),
        })
    }

    fn strip(cascade: Option<Cascade>) -> DeleteOptions {
        DeleteOptions { strip_finalizers: true, cascade, ..DeleteOptions::default() }
    }

    async fn delete_cfg(api: &FakeApi, uid: Option<&str>, opts: DeleteOptions) -> Result<String> {
        let deleting = delete_with(api.client(), config_map(), shop(), "cfg".into(), uid.map(Into::into), opts);
        tokio::time::timeout(Duration::from_secs(30), deleting).await.expect("the delete ended")
    }

    #[tokio::test]
    async fn a_forced_delete_skips_the_grace_period_and_reads_nothing() {
        let api = cfg_api(vec![], vec![]);
        let forced = DeleteOptions { force: true, ..DeleteOptions::default() };
        assert_eq!(delete_cfg(&api, Some("u-1"), forced).await.unwrap(), "ConfigMap cfg deleted (forced)");
        let asked = api.asked();
        assert!(asked.len() == 1 && asked[0].is("DELETE", CFG), "{asked:?}");
        assert_eq!(asked[0].body["gracePeriodSeconds"], 0);
        assert_eq!(asked[0].body["propagationPolicy"], "Background");
        assert_eq!(asked[0].body["preconditions"]["uid"], "u-1");

        // A cascade asked for wins over the forced delete's own.
        let api = cfg_api(vec![], vec![]);
        let orphan = DeleteOptions { force: true, cascade: Some(Cascade::Orphan), ..DeleteOptions::default() };
        assert_eq!(delete_cfg(&api, None, orphan).await.unwrap(), "ConfigMap cfg deleted (forced), what it owns kept");
        let body = &api.asked()[0].body;
        assert_eq!(body["propagationPolicy"], "Orphan");
        assert!(body.get("preconditions").is_none(), "{body}");

        // Not forced: the object's own grace period and cascade.
        let api = cfg_api(vec![], vec![]);
        assert_eq!(delete_cfg(&api, None, DeleteOptions::default()).await.unwrap(), "ConfigMap cfg deleted");
        let body = &api.asked()[0].body;
        assert!(body.get("gracePeriodSeconds").is_none() && body.get("propagationPolicy").is_none(), "{body}");
    }

    /// Stuck before the delete: its finalizers go at once, without waiting for controllers
    /// that already had their chance.
    #[tokio::test]
    async fn finalizers_holding_an_object_already_stuck_go_at_once() {
        let api = cfg_api(vec![Some(cfg(true, &["example.com/cleanup"], "5"))], vec![200]);
        let start = Instant::now();
        assert_eq!(delete_cfg(&api, None, strip(None)).await.unwrap(), "ConfigMap cfg deleted, finalizers removed");
        assert!(start.elapsed() < Duration::from_secs(FINALIZER_GRACE_SECS / 2), "{:?}", start.elapsed());
        let patches = api.asked_by("PATCH");
        assert_eq!(patches.len(), 1, "{patches:?}");
        assert!(patches[0].is("PATCH", CFG) && patches[0].has("fieldManager=recouvrance-agent"));
        assert!(!patches[0].has("dryRun=All"));
        assert_eq!(patches[0].body, json!({"metadata": {"finalizers": null}}));
    }

    /// Not stuck before the delete: its controllers get time to finish, and finalizers they
    /// take off themselves are left to them.
    #[tokio::test]
    async fn finalizers_are_left_to_controllers_that_finish_in_time() {
        let held = |deleted| Some(cfg(deleted, &["example.com/cleanup"], "5"));
        let api = cfg_api(vec![held(false), held(true), None], vec![]);
        assert_eq!(delete_cfg(&api, None, strip(None)).await.unwrap(), "ConfigMap cfg deleted");
        assert!(api.asked_by("PATCH").is_empty(), "{:?}", api.asked());
        assert_eq!(api.asked_by("GET").len(), 3, "{:?}", api.asked());
    }

    /// With a cascade, the garbage collector's own finalizers stay: written back onto the
    /// version read, and nothing is written when they are all that is left.
    #[tokio::test]
    async fn the_garbage_collectors_finalizers_stay_with_a_cascade() {
        let api = cfg_api(vec![Some(cfg(true, &["orphan"], "5"))], vec![]);
        let said = delete_cfg(&api, None, strip(Some(Cascade::Orphan))).await.unwrap();
        assert_eq!(said, "ConfigMap cfg deleted, what it owns kept");
        assert!(api.asked_by("PATCH").is_empty(), "{:?}", api.asked());

        let api = cfg_api(vec![Some(cfg(true, &["orphan", "example.com/cleanup"], "5"))], vec![200]);
        let said = delete_cfg(&api, None, strip(Some(Cascade::Orphan))).await.unwrap();
        assert_eq!(said, "ConfigMap cfg deleted, what it owns kept, finalizers removed");
        let patches = api.asked_by("PATCH");
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].body, json!({"metadata": {"finalizers": ["orphan"], "resourceVersion": "5"}}));
    }

    /// A conflict (the list changed under it) is tried again on the object read again, twice
    /// at most; an object gone in between is done; any other error is said.
    #[tokio::test]
    async fn removing_finalizers_tries_again_after_a_conflict_only() {
        let held = |rv| Some(cfg(true, &["orphan", "example.com/cleanup"], rv));
        let stripped = "ConfigMap cfg deleted, what it owns kept, finalizers removed";
        let cases: [(Vec<u16>, usize, Option<&str>); 5] = [
            (vec![409, 200], 2, Some(stripped)),
            (vec![409, 409, 200], 3, Some(stripped)),
            (vec![409], 3, None),
            (vec![404], 1, Some("ConfigMap cfg deleted, what it owns kept")),
            (vec![500], 1, None),
        ];
        for (codes, tries, said) in cases {
            let api = cfg_api(vec![held("5"), held("5"), held("6"), held("7")], codes.clone());
            let result = delete_cfg(&api, None, strip(Some(Cascade::Orphan))).await;
            assert_eq!(result.as_deref().ok(), said, "{codes:?}: {result:?}");
            // Each try writes onto the version it read last.
            let versions: Vec<String> = api
                .asked_by("PATCH")
                .iter()
                .map(|p| p.body["metadata"]["resourceVersion"].as_str().unwrap_or_default().to_string())
                .collect();
            assert_eq!(versions, ["5", "6", "7"][..tries], "{codes:?}");
        }
    }

    fn node_shell(name: &str, phase: &str) -> Value {
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": NODE_SHELL_NS},
            "status": {"phase": phase}})
    }

    fn shells() -> String {
        format!("/api/v1/namespaces/{NODE_SHELL_NS}/pods")
    }

    /// A node shell's API server: the create answered `create`, the pod then read in the
    /// `phases` given (the last one again after them), its deletes answered with `deletes`'
    /// codes the same way.
    fn shell_api(create: u16, phases: &'static [&'static str], deletes: Vec<u16>) -> FakeApi {
        FakeApi::new(move |a, n| match a.method.as_str() {
            "POST" if create < 300 => (create, node_shell(a.body["metadata"]["name"].as_str().unwrap(), "Pending")),
            "POST" => (create, status(create, "no")),
            "GET" => (200, node_shell("x", phases.get(n - 1).or(phases.last()).unwrap())),
            _ => match deletes.get(n - 1).or(deletes.last()).copied().unwrap_or(200) {
                200 => (200, success()),
                code => (code, status(code, "no")),
            },
        })
    }

    async fn start_shell(api: &FakeApi, dry_run: bool) -> Result<String> {
        let creating = create_node_shell(api.client(), "node-1".into(), "busybox".into(), dry_run);
        tokio::time::timeout(Duration::from_secs(20), creating).await.expect("the node shell started or failed")
    }

    #[tokio::test]
    async fn a_node_shell_runs_on_its_node_and_a_dry_run_leaves_nothing() {
        let api = shell_api(201, &["Pending"], vec![]);
        let said = start_shell(&api, true).await.unwrap();
        assert!(said.starts_with("[dry run] node shell pod recouvrance-node-shell-"), "{said}");
        assert!(said.ends_with(&format!(" accepted on {NODE_SHELL_NS}")), "{said}");
        let asked = api.asked();
        assert!(asked.len() == 1 && asked[0].is("POST", &shells()) && asked[0].has("dryRun=All"), "{asked:?}");
        assert_eq!(asked[0].body["spec"]["nodeName"], "node-1");

        // Started: its name once it runs, and nothing deleted.
        let api = shell_api(201, &["Pending", "Running"], vec![]);
        let name = start_shell(&api, false).await.unwrap();
        let asked = api.asked();
        assert!(!asked[0].has("dryRun=All"));
        assert_eq!(asked[0].body["metadata"]["name"], name.as_str());
        assert!(name.starts_with("recouvrance-node-shell-"), "{name}");
        assert_eq!(api.asked_by("GET").len(), 2, "{asked:?}");
        assert!(api.asked_by("DELETE").is_empty(), "{asked:?}");
    }

    #[tokio::test]
    async fn a_node_shell_that_ends_is_deleted() {
        let ended: [&'static [&'static str]; 2] = [&["Failed"], &["Succeeded"]];
        for phases in ended {
            let api = shell_api(201, phases, vec![]);
            let failed = start_shell(&api, false).await.unwrap_err();
            assert!(failed.to_string().contains(&format!("node shell pod ended ({})", phases[0])), "{failed}");
            let deletes = api.asked_by("DELETE");
            assert_eq!(deletes.len(), 1, "{:?}", api.asked());
            let name = api.asked()[0].body["metadata"]["name"].as_str().unwrap().to_string();
            assert_eq!(deletes[0].path, format!("{}/{name}", shells()));
            assert_eq!(deletes[0].body["gracePeriodSeconds"], 0);
        }
    }

    /// A create that failed may have stored the pod all the same: it is deleted unless the
    /// server refused it (or it was a dry run), trying again while the delete fails for a
    /// reason that may pass.
    #[tokio::test]
    async fn a_node_shell_whose_create_failed_is_deleted_unless_refused() {
        let cases: [(u16, Vec<u16>, bool, usize); 6] = [
            (403, vec![], false, 0),
            (500, vec![200], true, 0),
            (500, vec![500, 200], false, 2),
            (504, vec![429, 200], false, 2),
            (504, vec![404], false, 1),
            (500, vec![403], false, 1),
        ];
        for (create, deletes, dry_run, expected) in cases {
            let api = shell_api(create, &["Pending"], deletes.clone());
            assert!(start_shell(&api, dry_run).await.is_err());
            let asked = api.asked_by("DELETE");
            assert_eq!(asked.len(), expected, "{create} {deletes:?} dry_run={dry_run}: {asked:?}");
        }
    }

    /// Its page closed while it started: the pod is deleted once it exists.
    #[tokio::test]
    async fn a_node_shell_nobody_waits_for_is_deleted() {
        let api = shell_api(201, &["Pending", "Pending", "Running"], vec![]);
        let creating = create_node_shell(api.client(), "node-1".into(), "busybox".into(), false);
        assert!(tokio::time::timeout(Duration::from_millis(100), creating).await.is_err());
        for _ in 0..100 {
            if !api.asked_by("DELETE").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let deletes = api.asked_by("DELETE");
        assert_eq!(deletes.len(), 1, "{:?}", api.asked());
        let name = api.asked()[0].body["metadata"]["name"].as_str().unwrap().to_string();
        assert_eq!(deletes[0].path, format!("{}/{name}", shells()));
    }

    fn pod_of(name: &str, ephemeral: Value) -> Value {
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": "shop"},
            "status": {"phase": "Running", "ephemeralContainerStatuses": ephemeral}})
    }

    fn container_status(name: &str, state: Value) -> Value {
        json!({"name": name, "image": "busybox", "imageID": "", "ready": false, "restartCount": 0, "state": state})
    }

    const EPHEMERAL: &str = "/api/v1/namespaces/shop/pods/web/ephemeralcontainers";

    #[tokio::test]
    async fn a_debug_container_targets_the_container_asked() {
        let api = FakeApi::new(|_, _| (200, pod_of("web", json!([]))));
        for (target, sent) in [(Some("app"), Some("app")), (Some(""), None), (None, None)] {
            let said = add_debug_container(
                api.client(),
                "shop".into(),
                "web".into(),
                "busybox:1.37".into(),
                target.map(Into::into),
                true,
            )
            .await
            .unwrap();
            assert!(said.starts_with("[dry run] debug container debugger-") && said.ends_with(" accepted"), "{said}");
            let asked = api.asked();
            let patch = asked.last().unwrap();
            assert!(patch.is("PATCH", EPHEMERAL) && patch.has("dryRun=All"), "{patch:?}");
            assert_eq!(patch.content_type, "application/strategic-merge-patch+json");
            let container = &patch.body["spec"]["ephemeralContainers"][0];
            assert_eq!(container["image"], "busybox:1.37");
            assert_eq!(container.get("targetContainerName").and_then(Value::as_str), sent, "{target:?}");
        }
        // A dry run waits for nothing.
        assert!(api.asked_by("GET").is_empty());
    }

    /// Refused by Pod Security, the container is sent again with what the level that refused
    /// asks for, then waited for until it, not another one, runs.
    #[tokio::test]
    async fn a_debug_container_refused_by_pod_security_is_secured_and_waited_for() {
        let api = FakeApi::new(|a, n| match a.method.as_str() {
            "PATCH" if n == 1 => {
                (403, status(403, "pods \"web\" is forbidden: violates PodSecurity \"baseline:latest\": privileged"))
            }
            "PATCH" => (200, pod_of("web", json!([]))),
            _ => {
                let other = container_status("debugger-old", json!({"terminated": {"exitCode": 1, "reason": "Error"}}));
                let ours = container_status("debugger-abc", json!({"running": {}}));
                (200, pod_of("web", json!([other, ours])))
            }
        });
        let container = json!({"name": "debugger-abc", "image": "busybox"});
        let adding =
            add_ephemeral(api.client(), "shop".into(), "web".into(), container, |level| json!({"level": level}), false);
        let added = tokio::time::timeout(Duration::from_secs(10), adding).await.unwrap().unwrap();
        assert_eq!(added, "debugger-abc");
        let patches = api.asked_by("PATCH");
        assert_eq!(patches.len(), 2, "{patches:?}");
        assert!(patches[0].body["spec"]["ephemeralContainers"][0].get("securityContext").is_none());
        assert_eq!(patches[1].body["spec"]["ephemeralContainers"][0]["securityContext"], json!({"level": "baseline"}));
        assert!(patches.iter().all(|p| !p.has("dryRun=All")));
    }

    #[tokio::test]
    async fn a_manual_job_is_its_cronjob_s_template_owned_by_it() {
        let cronjob = json!({"apiVersion": "batch/v1", "kind": "CronJob",
            "metadata": {"name": "backup", "namespace": "shop", "uid": "cj-1"},
            "spec": {"schedule": "0 * * * *", "jobTemplate": {
                "metadata": {"labels": {"app": "backup"}, "annotations": {"team": "data"}},
                "spec": {"template": {"spec": {"containers": [{"name": "b", "image": "backup:1"}], "restartPolicy": "Never"}}}}}});
        let api = FakeApi::new(move |a, _| match a.method.as_str() {
            "GET" => (200, cronjob.clone()),
            _ => (
                201,
                json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": a.body["metadata"]["name"]}}),
            ),
        });
        let said = trigger_cronjob_named(api.client(), "shop".into(), "backup".into(), "backup-manual-1".into(), true)
            .await
            .unwrap();
        assert_eq!(said, "[dry run] Job backup-manual-1 created from CronJob backup");
        let said = trigger_cronjob(api.client(), "shop".into(), "backup".into()).await.unwrap();
        assert!(said.starts_with("Job backup-manual-") && said.ends_with(" created from CronJob backup"), "{said}");

        assert!(api.asked()[0].is("GET", "/apis/batch/v1/namespaces/shop/cronjobs/backup"));
        let posts = api.asked_by("POST");
        let job = &posts[0];
        assert!(job.is("POST", "/apis/batch/v1/namespaces/shop/jobs"), "{job:?}");
        assert!(job.has("dryRun=All") && job.has("fieldManager=recouvrance") && !posts[1].has("dryRun=All"));
        let meta = &job.body["metadata"];
        assert_eq!(meta["name"], "backup-manual-1");
        assert_eq!(meta["namespace"], "shop");
        assert_eq!(meta["labels"], json!({"app": "backup"}));
        assert_eq!(meta["annotations"], json!({"team": "data", "cronjob.kubernetes.io/instantiate": "manual"}));
        assert_eq!(
            meta["ownerReferences"],
            json!([{"apiVersion": "batch/v1", "kind": "CronJob", "name": "backup", "uid": "cj-1", "controller": true}])
        );
        assert_eq!(job.body["spec"]["template"]["spec"]["containers"][0]["image"], "backup:1");
    }

    #[test]
    fn a_manual_job_is_named_after_its_cronjob() {
        assert_eq!(manual_job_prefix("backup"), "backup-manual-");
        assert_eq!(manual_job_prefix(&"a".repeat(60)), format!("{}-manual-", "a".repeat(40)));
        let name = manual_job_name("backup");
        let number = name.strip_prefix("backup-manual-").unwrap();
        assert!(number.parse::<u32>().is_ok_and(|n| n < 100_000), "{name}");
    }

    fn pod_on_node(name: &str, owner: Option<(&str, Option<bool>)>, extra: &Value) -> Value {
        let mut pod = json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop"}, "spec": {"nodeName": "node-1", "containers": []},
            "status": {"phase": "Running"}});
        if let Some((kind, controller)) = owner {
            pod["metadata"]["ownerReferences"] =
                json!([{"apiVersion": "apps/v1", "kind": kind, "name": "owner", "uid": "o", "controller": controller}]);
        }
        if let Some(a) = extra.get("annotations") {
            pod["metadata"]["annotations"] = a.clone();
        }
        if let Some(p) = extra.get("phase") {
            pod["status"]["phase"] = p.clone();
        }
        pod
    }

    /// Node `node-1`, running a DaemonSet's pod, a static pod, a finished one, two no
    /// controller manages, and three a ReplicaSet does (`web-2`'s eviction refused).
    fn node_api() -> FakeApi {
        FakeApi::new(|a, _| match (a.method.as_str(), a.path.as_str()) {
            ("PATCH", _) => (200, json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": "node-1"}})),
            ("GET", _) => {
                let rs = Some(("ReplicaSet", Some(true)));
                let none = json!({});
                let items = [
                    pod_on_node("agent", Some(("DaemonSet", Some(true))), &none),
                    pod_on_node(
                        "static",
                        Some(("Node", Some(true))),
                        &json!({"annotations": {"kubernetes.io/config.mirror": "x"}}),
                    ),
                    pod_on_node("done", rs, &json!({"phase": "Succeeded"})),
                    pod_on_node("bare", None, &none),
                    pod_on_node("loose", Some(("ReplicaSet", None)), &none),
                    pod_on_node("web-1", rs, &none),
                    pod_on_node("web-2", rs, &none),
                    pod_on_node("cache-0", rs, &none),
                ];
                (200, json!({"apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": items}))
            }
            (_, "/api/v1/namespaces/shop/pods/web-2/eviction") => (429, budget_refusal()),
            _ => (201, evicted()),
        })
    }

    #[tokio::test]
    async fn a_drain_cordons_then_evicts_only_what_a_controller_brings_back() {
        let api = node_api();
        let keep = |_: &str, name: &str| (name == "cache-0").then(|| "denied".to_string());
        let d = drain_report(api.client(), "node-1".into(), || None, keep).await.unwrap();
        assert_eq!((d.evicted, d.skipped), (1, 3));
        let unmanaged: Vec<&str> = d.unmanaged.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(unmanaged, ["bare", "loose"]);
        assert_eq!(d.refused.len(), 1);
        assert_eq!(d.refused[0].1, "web-2");
        assert!(d.refused[0].2.starts_with("PodDisruptionBudget web refuses it"), "{:?}", d.refused);
        assert_eq!(d.kept, [("shop".to_string(), "cache-0".to_string(), "denied".to_string())]);
        let asked = api.asked();
        assert!(asked[0].is("PATCH", "/api/v1/nodes/node-1") && asked[0].has("fieldManager=recouvrance-agent"));
        assert_eq!(asked[0].body, json!({"spec": {"unschedulable": true}}));
        assert!(asked[1].is("GET", "/api/v1/pods") && asked[1].has("fieldSelector=spec.nodeName%3Dnode-1"));
        let posts = api.asked_by("POST");
        let evicted: Vec<&str> = posts.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(
            evicted,
            ["/api/v1/namespaces/shop/pods/web-1/eviction", "/api/v1/namespaces/shop/pods/web-2/eviction"]
        );

        let api = node_api();
        let said = drain(api.client(), "node-1".into(), || None).await.unwrap();
        assert!(said.starts_with("Node node-1 cordoned; 2 pods evicted, 3 skipped"), "{said}");
        // Stopped: the node stays cordoned, nothing is evicted.
        let api = node_api();
        let stopped = drain(api.client(), "node-1".into(), || Some("write mode is off".into())).await.unwrap_err();
        assert_eq!(
            stopped.to_string(),
            "drain of node-1 stopped after 0 evictions: write mode is off; the node stays cordoned"
        );
        assert!(api.asked_by("POST").is_empty() && api.asked_by("PATCH").len() == 1);
    }

    #[tokio::test]
    async fn controller_revisions_are_read_from_the_cluster() {
        let revision = |name: &str, owner: &str| {
            json!({"apiVersion": "apps/v1", "kind": "ControllerRevision", "revision": 3,
                "metadata": {"name": name, "namespace": "shop", "ownerReferences": [
                    {"apiVersion": "apps/v1", "kind": "StatefulSet", "name": "db", "uid": owner}]},
                "data": {"spec": {"template": {"spec": {"containers": []}}}}})
        };
        let list = json!({"apiVersion": "v1", "kind": "List", "metadata": {},
            "items": [revision("db-1", "a"), revision("other-1", "b")]});
        let api = FakeApi::new(move |_, _| (200, list.clone()));
        let revisions = controller_revisions(api.client(), "shop".into(), "a".into()).await.unwrap();
        let names: Vec<&str> = revisions.iter().filter_map(|r| r["metadata"]["name"].as_str()).collect();
        assert_eq!(names, ["db-1"]);
        assert!(api.asked()[0].is("GET", "/apis/apps/v1/namespaces/shop/controllerrevisions"));
        // A list that fails is an error, not "no revisions".
        let api = FakeApi::new(|_, _| (403, status(403, "forbidden")));
        assert!(controller_revisions(api.client(), "shop".into(), "a".into()).await.is_err());
    }
}

#[cfg(test)]
mod listed_properties {
    use proptest::prelude::*;

    use super::{CLOCK_SKEW, listed_as};

    /// kubectl's Age, rounded down the way it says it: seconds up to 2 minutes, then
    /// minutes, hours and days.
    fn shown_age(secs: i64) -> i64 {
        let unit = if secs < 120 {
            1
        } else if secs < 10_800 {
            60
        } else if secs < 172_800 {
            3600
        } else {
            86_400
        };
        secs - secs.rem_euclid(unit)
    }

    proptest! {
        /// For every age, clock skew within `CLOCK_SKEW` and re-creation after the list: the
        /// object listed is taken as itself, and one re-created under its name at least a
        /// minute after its creation is not.
        #[test]
        fn a_delete_finds_the_object_listed_and_no_other(
            age in 0i64..5 * 365 * 86_400,
            skew in -CLOCK_SKEW.as_secs()..=CLOCK_SKEW.as_secs(),
            later in 1i64..30 * 86_400,
        ) {
            let server_now = jiff::Timestamp::from_second(1_800_000_000).unwrap();
            let created = server_now - jiff::SignedDuration::from_secs(age);
            // This machine's now, less the Age the server counted (see `cells_row`).
            let listed = server_now + jiff::SignedDuration::from_secs(skew - shown_age(age));
            prop_assert!(listed_as(Some(created), Some(listed)));
            let recreated = server_now + jiff::SignedDuration::from_secs(later);
            if age >= 60 {
                prop_assert!(!listed_as(Some(recreated), Some(listed)));
            }
            // Without a time to compare, as before rows had a uid.
            prop_assert!(listed_as(Some(recreated), None));
            prop_assert!(listed_as(None, Some(listed)));
        }
    }
}
