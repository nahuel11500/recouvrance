//! Reading a dashboard: the Application, then its tree, its diff and its commits.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{LazyLock, Mutex, PoisonError};

use serde_json::Value;

use super::super::server::{GitDiff, encode};
use super::super::sync_waves::JobTimes;
use super::{
    Commit, Deployed, MAX_COMMITS, Read, ResKey, commit_of, deployed, managed_path, res_key, revision_path, tree_path,
};
use crate::json::{arr_at as arr, nonempty_at as s, time_at as time};

/// Commits read, by server, Application, source and revision: a revision's never changes.
type Commits = HashMap<(String, String, String, Option<usize>, String), Commit>;
static COMMITS: LazyLock<Mutex<Commits>> = LazyLock::new(Default::default);

/// The tree, the diff and the commits of `app` (named `namespace/name`), with `get` (a GET of
/// a path of Argo CD's API); `diff_of` turns the managed resources into Argo CD's diff.
/// `server` names the Argo CD for the commits kept.
pub(in crate::k8s::argo) async fn extras<F, Fut>(
    server: &str,
    namespace: &str,
    name: &str,
    app: Value,
    get: F,
    diff_of: impl Fn(&Value) -> GitDiff,
) -> Read
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let (tree, managed) = futures::join!(get(tree_path(namespace, name)), get(managed_path(namespace, name)));
    let (deployed, version) = deployed(&app);
    let mut commits = Vec::with_capacity(deployed.len());
    for d in &deployed {
        commits.push(commit(server, namespace, name, d, version, &get).await);
    }
    let diff = Some(managed.as_ref().map(&diff_of).map_err(Clone::clone));
    let hook_jobs = match &tree {
        Ok(t) => hook_jobs(namespace, name, &app, t, &get).await,
        Err(_) => HashMap::new(),
    };
    Read { app, tree: Some(tree), diff, managed: managed.ok(), commits, note: None, journal: None, hook_jobs }
}

/// Hook Jobs read live in one read of a dashboard, at most.
const HOOK_READS: usize = 6;
/// Jobs whose times are kept, at most.
const MAX_JOBS: usize = 2000;

/// The live times of the hook Jobs read, by uid: kept once ended; one running keeps its start.
static JOB_TIMES: LazyLock<Mutex<HashMap<String, JobTimes>>> = LazyLock::new(Default::default);

/// The live manifest of the resource `r` (group, kind, namespace, name) of the Application
/// `namespace/name`, at `version`.
pub(in crate::k8s::argo) fn resource_path(namespace: &str, name: &str, r: &ResKey, version: &str) -> String {
    format!(
        "/api/v1/applications/{}/resource?appNamespace={}&namespace={}&resourceName={}&version={}&group={}&kind={}",
        encode(name),
        encode(namespace),
        encode(&r.2),
        encode(&r.3),
        encode(version),
        encode(&r.0),
        encode(&r.1),
    )
}

/// The live times (`status.startTime`, `completionTime`) of the hook Jobs of `app`'s last
/// operation still in its `tree`: those its result lists or its message waits for, whose Job
/// was created since the sync started (not the last run's, being deleted). A Job is read once
/// it is seen running, and once more when the tree says it ended (no longer `Progressing`).
async fn hook_jobs<F, Fut>(namespace: &str, name: &str, app: &Value, tree: &Value, get: &F) -> HashMap<ResKey, JobTimes>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let mut out = HashMap::new();
    let Some(op) = app.pointer("/status/operationState") else { return out };
    let Some(t0) = time(op, "/startedAt").map(jiff::Timestamp::as_second) else { return out };
    let mut hooks: Vec<(String, String)> = arr(op, "/syncResult/resources")
        .iter()
        .filter(|r| s(r, "/hookType").is_some() && s(r, "/kind") == Some("Job"))
        .map(|r| (s(r, "/namespace").unwrap_or_default().to_string(), s(r, "/name").unwrap_or_default().to_string()))
        .collect();
    let waited = s(op, "/message").and_then(super::super::sync_phases::waiting).filter(|w| w.what.ends_with("of hook"));
    let waited = waited.filter(|w| w.res.kind == "Job").map(|w| w.res.name);
    let mut reads = 0;
    for n in arr(tree, "/nodes") {
        if s(n, "/kind") != Some("Job") || s(n, "/group") != Some("batch") {
            continue;
        }
        let k = res_key(n);
        let ours = hooks.iter().any(|(ns, nm)| *ns == k.2 && *nm == k.3) || waited.as_deref() == Some(k.3.as_str());
        let this_run = time(n, "/createdAt").is_some_and(|c| c.as_second() >= t0);
        let Some(uid) = s(n, "/uid").filter(|_| ours && this_run) else { continue };
        let kept = JOB_TIMES.lock().unwrap_or_else(PoisonError::into_inner).get(uid).copied();
        let running = s(n, "/health/status") == Some("Progressing");
        let times = match kept {
            Some(t) if t.ended() || (running && t.start.is_some()) => t,
            _ if reads >= HOOK_READS => continue,
            _ => {
                reads += 1;
                let version = s(n, "/version").unwrap_or("v1");
                let Ok(v) = get(resource_path(namespace, name, &k, version)).await else { continue };
                let Some(job) = s(&v, "/manifest").and_then(|m| serde_json::from_str::<Value>(m).ok()) else {
                    continue;
                };
                let t = JobTimes::of(&job);
                let mut all = JOB_TIMES.lock().unwrap_or_else(PoisonError::into_inner);
                if all.len() >= MAX_JOBS {
                    all.clear();
                }
                all.insert(uid.to_string(), t);
                t
            }
        };
        hooks.retain(|(ns, nm)| !(*ns == k.2 && *nm == k.3));
        out.insert(k, times);
    }
    out
}

/// The commit `d` deploys, kept once read; None for a chart's version (no commit).
async fn commit<F, Fut>(
    server: &str,
    namespace: &str,
    name: &str,
    d: &Deployed,
    version: Option<i64>,
    get: &F,
) -> Option<Result<Commit, String>>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    if d.chart.is_some() || d.revision.is_empty() {
        return None;
    }
    let key = (server.to_string(), namespace.to_string(), name.to_string(), d.index, d.revision.clone());
    let kept = COMMITS.lock().unwrap_or_else(PoisonError::into_inner).get(&key).cloned();
    if let Some(c) = kept {
        return Some(Ok(c));
    }
    let read = get(revision_path(namespace, name, &d.revision, d.index, version)).await.map(|v| commit_of(&v));
    if let Ok(c) = &read {
        let mut all = COMMITS.lock().unwrap_or_else(PoisonError::into_inner);
        if all.len() >= MAX_COMMITS {
            all.clear();
        }
        all.insert(key, c.clone());
    }
    Some(read)
}
