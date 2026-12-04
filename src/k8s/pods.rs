//! Pod logs, events and containers.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, anyhow};
use futures::channel::mpsc;
use futures::{AsyncBufReadExt as _, StreamExt as _};
use k8s_openapi::api::core::v1::{Event, EventSeries, EventSource, Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{MicroTime, Time};
use kube::api::{Api, ListParams, LogParams};
use kube::{Client, Resource as _};
use serde::Deserialize;

use super::{ObjectRef, TaskGuard, age, api_status, lists, names, run, short_error, spawn_guarded};

pub async fn logs_text(
    client: Client,
    ns: String,
    pod: String,
    container: Option<String>,
    tail_lines: i64,
    since_seconds: Option<i64>,
    previous: bool,
) -> Result<String> {
    run(async move {
        let api: Api<Pod> = Api::namespaced(client, &ns);
        let lp = LogParams {
            container,
            tail_lines: Some(tail_lines),
            since_seconds,
            previous,
            // A few lines of a chatty container can still be huge: never read more than this.
            limit_bytes: Some(LOGS_TEXT_LIMIT),
            ..Default::default()
        };
        Ok(api.logs(&pod, &lp).await?)
    })
    .await
}

/// The most one `logs_text` call reads (8 MiB).
const LOGS_TEXT_LIMIT: i64 = 8 << 20;

/// The longest log line kept; the rest of a longer one is cut (64 KiB).
const MAX_LINE_BYTES: usize = 64 << 10;

/// Marks a line that was cut at `MAX_LINE_BYTES`.
const CUT_MARK: &str = " …[line cut]";

#[derive(Clone)]
pub struct EventLine {
    /// The Event object's own namespace and name.
    pub namespace: Option<String>,
    pub name: String,
    pub age: String,
    /// When it first and last happened.
    pub first: Option<jiff::Timestamp>,
    pub last: Option<jiff::Timestamp>,
    pub kind: String,
    pub reason: String,
    pub message: String,
    pub count: i32,
    /// What reported it (`kubelet`, `deployment-controller`, an operator), when it says.
    pub source: String,
}

impl EventLine {
    /// How often and over how long it happened, when more than once: "×10 over 11m".
    pub fn repeats(&self) -> Option<String> {
        if self.count <= 1 {
            return None;
        }
        let span = self.first.zip(self.last).map(|(f, l)| l.as_second() - f.as_second()).filter(|s| *s > 0);
        Some(match span {
            Some(s) => format!("×{} over {}", self.count, super::duration_text(s)),
            None => format!("×{}", self.count),
        })
    }
}

pub async fn events_for(client: Client, obj: ObjectRef) -> Result<Vec<EventLine>> {
    let fields = events_selector(&obj.kind.ar.kind, &obj.name, &obj.uid)?;
    let ns = obj.namespace.clone();
    run(async move {
        let url = Event::url_path(&(), ns.as_deref());
        let mut items = Vec::new();
        let lp = ListParams::default().fields(&fields);
        lists::each_lean_page(&client, &url, lp, |page: Vec<LeanEvent>| items.extend(page)).await?;
        items.sort_by_key(|e| std::cmp::Reverse(event_last(e)));
        Ok(items.into_iter().map(event_line).collect())
    })
    .await
}

/// An Event with only the fields the event views show: its managedFields and the rest are
/// skipped while parsing, never held. A cluster can keep tens of thousands of events.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct LeanEvent {
    pub(super) metadata: LeanEventMeta,
    involved_object: EventObject,
    #[serde(rename = "type")]
    type_: Option<String>,
    reason: Option<String>,
    message: Option<String>,
    count: Option<i32>,
    first_timestamp: Option<Time>,
    last_timestamp: Option<Time>,
    event_time: Option<MicroTime>,
    series: Option<EventSeries>,
    reporting_component: Option<String>,
    source: Option<EventSource>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct LeanEventMeta {
    name: Option<String>,
    namespace: Option<String>,
    creation_timestamp: Option<Time>,
    /// Where a watch goes on from (a bookmark has nothing else).
    pub(super) resource_version: Option<String>,
}

/// The object an event is about.
#[derive(Default, Deserialize)]
#[serde(default)]
struct EventObject {
    kind: Option<String>,
    namespace: Option<String>,
    name: Option<String>,
}

fn event_line(e: LeanEvent) -> EventLine {
    let (first, last, count, source) = (event_first(&e), event_last(&e), event_count(&e), event_source(&e));
    EventLine {
        namespace: e.metadata.namespace,
        name: e.metadata.name.unwrap_or_default(),
        age: last.map_or_default(age),
        first,
        last,
        kind: e.type_.unwrap_or_default(),
        reason: e.reason.unwrap_or_default(),
        message: e.message.unwrap_or_default(),
        count,
        source,
    }
}

/// When an event first happened.
fn event_first(e: &LeanEvent) -> Option<jiff::Timestamp> {
    e.first_timestamp
        .as_ref()
        .and_then(|t| super::timestamp(t.0))
        .or_else(|| e.event_time.as_ref().and_then(|t| super::timestamp(t.0)))
        .or_else(|| e.metadata.creation_timestamp.as_ref().and_then(|t| super::timestamp(t.0)))
}

/// The component that reported an event: the new field, else the old one.
fn event_source(e: &LeanEvent) -> String {
    [e.reporting_component.as_deref(), e.source.as_ref().and_then(|s| s.component.as_deref())]
        .into_iter()
        .flatten()
        .find(|c| !c.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// An event of a cluster, with the object it is about: the events of one object with the
/// same type and reason as one (see `grouped`).
#[derive(Clone)]
pub struct ClusterEvent {
    /// The latest of them, its count their counts added up.
    pub line: EventLine,
    /// The object's kind (`Pod`), namespace and name.
    pub object_kind: String,
    pub object_namespace: Option<String>,
    pub object_name: String,
    /// How many Event objects it stands for.
    pub events: usize,
}

impl ClusterEvent {
    /// What the Timeline says of it (the page and the agents' `recent_changes`):
    /// `Warning BackOff: restarting (×3)`, and how many events it stands for when several.
    pub fn summary(&self) -> String {
        let l = &self.line;
        let count = match (l.count, self.events) {
            (_, n) if n > 1 => format!(" (×{}, {n} events)", l.count),
            (c, _) if c > 1 => format!(" (×{c})"),
            _ => String::new(),
        };
        format!("{} {}: {}{count}", l.kind, l.reason, l.message)
    }
}

/// The events of one object with the same type and reason as one: the latest one's message
/// and time (of two at the same second, the one named last: the same one whatever the order
/// they come in), their counts added up, in the order each was first met. A pod that can't be
/// scheduled gets a new Event each time the message changes (`0/12 nodes are available…`),
/// and dozens of them would bury everything else.
pub fn grouped(events: impl IntoIterator<Item = ClusterEvent>) -> Vec<ClusterEvent> {
    type Key = (String, Option<String>, String, String, String);
    let mut out: Vec<ClusterEvent> = Vec::new();
    let mut at: HashMap<Key, usize> = HashMap::new();
    for e in events {
        let key = (
            e.object_kind.clone(),
            e.object_namespace.clone(),
            e.object_name.clone(),
            e.line.kind.clone(),
            e.line.reason.clone(),
        );
        match at.entry(key) {
            std::collections::hash_map::Entry::Occupied(o) => {
                let g = &mut out[*o.get()];
                let count = g.line.count.saturating_add(e.line.count);
                let first = match (g.line.first, e.line.first) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                if (e.line.last, &e.line.name) > (g.line.last, &g.line.name) {
                    g.line = e.line;
                }
                g.line.count = count;
                g.line.first = first;
                g.events += e.events;
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(out.len());
                out.push(e);
            }
        }
    }
    out
}

/// An event with the object it is about, as one of a cluster's.
pub(super) fn cluster_event(mut e: LeanEvent) -> ClusterEvent {
    let object = std::mem::take(&mut e.involved_object);
    ClusterEvent {
        line: event_line(e),
        object_kind: object.kind.unwrap_or_default(),
        object_namespace: object.namespace,
        object_name: object.name.unwrap_or_default(),
        events: 1,
    }
}

/// When an event last happened. Events recorded through events.k8s.io (kube-scheduler,
/// for example) keep their repeats in `series`.
fn event_last(e: &LeanEvent) -> Option<jiff::Timestamp> {
    e.series
        .as_ref()
        .and_then(|s| s.last_observed_time.as_ref())
        .and_then(|t| super::timestamp(t.0))
        .or_else(|| e.last_timestamp.as_ref().and_then(|t| super::timestamp(t.0)))
        .or_else(|| e.event_time.as_ref().and_then(|t| super::timestamp(t.0)))
        .or_else(|| e.metadata.creation_timestamp.as_ref().and_then(|t| super::timestamp(t.0)))
}

/// How many times an event happened, its `series` included.
fn event_count(e: &LeanEvent) -> i32 {
    e.series.as_ref().and_then(|s| s.count).unwrap_or(0).max(e.count.unwrap_or(0)).max(1)
}

/// Warning events of one reason, added up.
pub struct WarningReason {
    pub reason: String,
    /// Their counts added up: each event counts its repeats since it was first seen.
    pub count: i64,
    /// When the latest of them last happened.
    pub last: jiff::Timestamp,
}

/// The Warning events of a cluster (or of one namespace) that last happened at `since` or
/// later, added up by reason, the most frequent first. The API server can't pick events by
/// time, so every Warning is read, `events::EVENTS_PAGE` at a time like the Timeline's: kube-apiserver
/// keeps no cache of events by default, so each page is a read of etcd, smaller than the whole
/// list. Each page is added up as it streams in: only the reasons are ever held, however many
/// events the cluster keeps. A `continue` token that expired midway (410 Gone, etcd compacted
/// meanwhile) starts the read over once, from a fresh list.
pub async fn warning_reasons(
    client: Client,
    namespace: Option<String>,
    since: jiff::Timestamp,
) -> Result<Vec<WarningReason>> {
    let url = Event::url_path(&(), namespace.as_deref());
    let lp = ListParams::default().fields("type=Warning").limit(super::events::EVENTS_PAGE);
    let read =
        || lists::fold_lean_pages(client.clone(), url.clone(), lp.clone(), ByReason::since(since), ByReason::add);
    let tally = match read().await {
        Err(e) if api_status(&e) == Some(410) => read().await?,
        tally => tally?,
    };
    Ok(tally.sorted())
}

/// Warning events added up by reason as they are read, those last seen before `since` left out.
struct ByReason {
    since: jiff::Timestamp,
    /// Per reason: their counts added up, and when the latest last happened.
    reasons: BTreeMap<String, (i64, jiff::Timestamp)>,
}

impl ByReason {
    fn since(since: jiff::Timestamp) -> Self {
        Self { since, reasons: BTreeMap::new() }
    }

    fn add(&mut self, e: LeanEvent) {
        let Some(last) = event_last(&e).filter(|t| *t >= self.since) else { return };
        let count = i64::from(event_count(&e));
        let (sum, latest) = self.reasons.entry(e.reason.unwrap_or_default()).or_insert((0, last));
        *sum += count;
        *latest = (*latest).max(last);
    }

    /// The most frequent first; of as frequent ones, by reason.
    fn sorted(self) -> Vec<WarningReason> {
        let mut out: Vec<WarningReason> =
            self.reasons.into_iter().map(|(reason, (count, last))| WarningReason { reason, count, last }).collect();
        out.sort_by_key(|w| std::cmp::Reverse(w.count));
        out
    }
}

/// The field selector for an object's events: by uid when it is known, else by kind
/// and name (pages opened by name have no uid, rows of a fast first load a stand-in).
fn events_selector(kind: &str, name: &str, uid: &str) -> Result<String> {
    if !uid.is_empty() && !uid.contains('/') {
        return Ok(format!("involvedObject.uid={uid}"));
    }
    names::validate_kind_name(kind).map_err(anyhow::Error::msg)?;
    names::validate_name(name).map_err(anyhow::Error::msg)?;
    Ok(format!("involvedObject.kind={kind},involvedObject.name={name}"))
}

/// The pod's containers, its default one (`kubectl.kubernetes.io/default-container`) first.
pub async fn containers(client: Client, ns: String, pod: String) -> Result<Vec<String>> {
    run(async move {
        let api: Api<Pod> = Api::namespaced(client, &ns);
        Ok(typed_pod_containers(&api.get(&pod).await?))
    })
    .await
}

/// A read pod's containers, as `pod_containers` lists them.
pub fn typed_pod_containers(pod: &Pod) -> Vec<String> {
    serde_json::to_value(pod).map_or_default(|v| pod_containers(&v))
}

/// The annotation naming the container kubectl uses when none is given.
const DEFAULT_CONTAINER: &str = "kubectl.kubernetes.io/default-container";

/// Whether a pod's Ready condition is True.
pub fn pod_ready(pod: &serde_json::Value) -> bool {
    pod.pointer("/status/conditions")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|cs| cs.iter().any(|c| c["type"] == "Ready" && c["status"] == "True"))
}

/// A pod's READY and RESTARTS columns as kubectl counts them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PodCounts {
    pub ready: usize,
    pub total: usize,
    pub restarts: i64,
}

/// READY counts its containers and its sidecars (init containers with `restartPolicy:
/// Always`, which keep running); RESTARTS adds up every container's restarts, init ones
/// included, as kubectl does.
pub fn pod_counts(pod: &serde_json::Value) -> PodCounts {
    use serde_json::Value;
    let list = |p: &str| pod.pointer(p).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let (statuses, init_statuses) = (list("/status/containerStatuses"), list("/status/initContainerStatuses"));
    let sidecars: Vec<&str> = list("/spec/initContainers")
        .iter()
        .filter(|c| c["restartPolicy"] == "Always")
        .filter_map(|c| c["name"].as_str())
        .collect();
    let is_ready = |c: &&Value| c["ready"] == true;
    let sidecar_ready =
        init_statuses.iter().filter(|c| c["name"].as_str().is_some_and(|n| sidecars.contains(&n))).filter(is_ready);
    PodCounts {
        ready: statuses.iter().filter(is_ready).count() + sidecar_ready.count(),
        total: list("/spec/containers").len() + sidecars.len(),
        restarts: statuses.iter().chain(init_statuses).filter_map(|c| c["restartCount"].as_i64()).sum(),
    }
}

/// The container kubectl execs into (or reads the logs of) when none is named: the one the
/// `kubectl.kubernetes.io/default-container` annotation names when the pod has it, else the
/// first of `spec.containers`. The API server refuses an exec or a logs call with no container
/// in a pod that has several.
pub fn default_container(pod: &serde_json::Value) -> Option<String> {
    pod_containers(pod).into_iter().next()
}

/// What a container of a pod is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerKind {
    /// One of `spec.containers`.
    Main,
    /// A native sidecar: an init container with `restartPolicy: Always`, which starts
    /// before the others and keeps running beside them.
    Sidecar,
    /// An init container that runs to its end before the others start.
    Init,
    /// An ephemeral (debug) container.
    Ephemeral,
}

impl ContainerKind {
    /// What it is said to be next to its name; nothing for a pod's own containers.
    pub fn tag(self) -> Option<&'static str> {
        match self {
            Self::Main => None,
            Self::Sidecar => Some("sidecar"),
            Self::Init => Some("init"),
            Self::Ephemeral => Some("debug"),
        }
    }

    /// Where a pod's status keeps the state of such containers.
    fn statuses(self) -> &'static str {
        match self {
            Self::Main => "/status/containerStatuses",
            Self::Sidecar | Self::Init => "/status/initContainerStatuses",
            Self::Ephemeral => "/status/ephemeralContainerStatuses",
        }
    }
}

/// One container of a pod spec.
pub struct SpecContainer<'a> {
    pub name: &'a str,
    pub kind: ContainerKind,
    pub spec: &'a serde_json::Value,
}

impl SpecContainer<'_> {
    /// Its status in `pod` (as listed or read), when the kubelet reported one.
    pub fn status<'p>(&self, pod: &'p serde_json::Value) -> Option<&'p serde_json::Value> {
        let list = pod.pointer(self.kind.statuses())?.as_array()?;
        list.iter().find(|s| s["name"].as_str() == Some(self.name))
    }
}

/// Every container of pod spec `spec` (a pod's `spec`, or a template's): its containers,
/// then its init containers in their order (native sidecars among them), then its ephemeral
/// ones. The pod and workload pages, the container pickers and the agents' tools all list
/// them this way.
pub fn spec_containers(spec: &serde_json::Value) -> Vec<SpecContainer<'_>> {
    use serde_json::Value;
    let list = |key: &str| spec.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let init_kind =
        |c: &Value| if c["restartPolicy"] == "Always" { ContainerKind::Sidecar } else { ContainerKind::Init };
    let main = list("containers").iter().map(|c| (c, ContainerKind::Main));
    let init = list("initContainers").iter().map(|c| (c, init_kind(c)));
    let ephemeral = list("ephemeralContainers").iter().map(|c| (c, ContainerKind::Ephemeral));
    main.chain(init)
        .chain(ephemeral)
        .filter_map(|(spec, kind)| Some(SpecContainer { name: spec["name"].as_str()?, kind, spec }))
        .collect()
}

/// The ports a Service can send to on a pod: those its containers and its native sidecars
/// declare, in that order, as Kubernetes' `FindPort` looks them up. Plain init containers
/// have finished and ephemeral ones declare none.
pub fn serving_ports(pod: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    spec_containers(&pod["spec"])
        .into_iter()
        .filter(|c| matches!(c.kind, ContainerKind::Main | ContainerKind::Sidecar))
        .flat_map(|c| c.spec["ports"].as_array().map_or(&[][..], Vec::as_slice))
}

/// The port number a Service port's named `targetPort` reaches on a pod, as Kubernetes
/// resolves it: the first container (then native sidecar) port with that name and the Service
/// port's protocol (TCP when unset, on either side).
pub fn named_target_port(pod: &serde_json::Value, name: &str, service_port: &serde_json::Value) -> Option<i64> {
    let protocol = |v: &serde_json::Value| v["protocol"].as_str().unwrap_or("TCP").to_string();
    let wanted = protocol(service_port);
    serving_ports(pod)
        .find(|p| p["name"].as_str() == Some(name) && protocol(p) == wanted)
        .and_then(|p| p["containerPort"].as_i64())
}

/// A listed pod's containers to pick from (logs, shell, files): all of `spec_containers`,
/// the default one first. The annotation picks among the pod's own containers only.
pub fn pod_containers(pod: &serde_json::Value) -> Vec<String> {
    let all = spec_containers(&pod["spec"]);
    let annotation =
        pod.pointer("/metadata/annotations").and_then(|a| a.get(DEFAULT_CONTAINER)).and_then(|v| v.as_str());
    let default = annotation.filter(|d| all.iter().any(|c| c.kind == ContainerKind::Main && c.name == *d));
    default_first(all.iter().map(|c| c.name.to_string()).collect(), default)
}

/// `names` with `default` moved to the front, when it is one of them.
fn default_first(mut names: Vec<String>, default: Option<&str>) -> Vec<String> {
    if let Some(i) = default.and_then(|d| names.iter().position(|n| n == d)) {
        let name = names.remove(i);
        names.insert(0, name);
    }
    names
}

pub enum LogMsg {
    Lines(Vec<String>),
    /// A followed stream was cut (why); it resumes where it stopped after a pause.
    Reconnecting(String),
    End,
    Error(String),
}

/// The request for a stream: from `resume` (the last line's time, after a reconnect),
/// else the chosen window or the last lines.
fn stream_params(
    container: Option<String>,
    previous: bool,
    since_seconds: Option<i64>,
    resume: Option<jiff::Timestamp>,
) -> LogParams {
    let (tail_lines, since_seconds) = match resume {
        Some(_) => (None, None),
        // A time window replaces the tail limit.
        None => (since_seconds.is_none().then_some(crate::settings::get().log_tail_lines), since_seconds),
    };
    LogParams {
        container,
        follow: !previous,
        previous,
        tail_lines,
        since_seconds,
        // Whole seconds (the server's precision): lines of that second come again and are skipped.
        since_time: resume.and_then(|t| k8s_openapi::jiff::Timestamp::from_second(t.as_second()).ok()),
        // RFC3339 prefix on every line, for the time column and histogram.
        timestamps: true,
        ..Default::default()
    }
}

/// The time a `timestamps=true` line starts with.
fn line_time(line: &str) -> Option<jiff::Timestamp> {
    line.split_once(' ')?.0.parse().ok()
}

/// A followed stream that sends nothing for this long is asked again from its last line.
const LOG_IDLE: std::time::Duration = std::time::Duration::from_secs(120);

/// Wait before reconnecting: 1s, 2s, 4s… up to 30s.
fn reconnect_delay(failures: u32) -> std::time::Duration {
    std::time::Duration::from_secs((1u64 << failures.saturating_sub(1).min(5)).min(30))
}

/// Errors worth retrying: the network, the server, or a container not started yet.
fn retryable(e: &anyhow::Error) -> bool {
    match api_status(e) {
        None | Some(429 | 500..) => true,
        Some(400) => {
            let msg = short_error(e);
            ["waiting to start", "ContainerCreating", "PodInitializing", "not available", "try again"]
                .iter()
                .any(|m| msg.contains(m))
        }
        _ => false,
    }
}

/// After a followed stream ends: whether the container may still log (its logs may go on).
async fn still_running(api: &Api<Pod>, pod: &str, container: Option<&str>) -> bool {
    match api.get_opt(pod).await {
        Ok(Some(p)) => may_log_more(&p, container),
        Ok(None) => false,
        // Can't tell (network): try the stream again.
        Err(_) => true,
    }
}

/// Whether a container may write to its log again: its pod is not finished, and it has not
/// ended for good (an init container that succeeded, an ephemeral container, one its restart
/// policy won't start again). When that can't be told, it may.
fn may_log_more(pod: &Pod, container: Option<&str>) -> bool {
    let status = pod.status.as_ref();
    if matches!(status.and_then(|s| s.phase.as_deref()), Some("Succeeded" | "Failed")) {
        return false;
    }
    let (Some(name), Some(status)) = (container, status) else { return true };
    // 0: an app container, 1: an init container, 2: an ephemeral one.
    let lists = [&status.container_statuses, &status.init_container_statuses, &status.ephemeral_container_statuses];
    let Some((kind, ended)) = lists.iter().enumerate().find_map(|(kind, list)| {
        let found = list.as_ref()?.iter().find(|c| c.name == name)?;
        Some((kind, found.state.as_ref()?.terminated.as_ref()?))
    }) else {
        return true;
    };
    let spec = pod.spec.as_ref();
    let own = spec
        .and_then(|s| match kind {
            0 => s.containers.iter().find(|c| c.name == name),
            1 => s.init_containers.as_ref()?.iter().find(|c| c.name == name),
            _ => None,
        })
        .and_then(|c| c.restart_policy.as_deref());
    let pod_policy = spec.and_then(|s| s.restart_policy.as_deref()).unwrap_or("Always");
    match kind {
        0 => match own.unwrap_or(pod_policy) {
            "Always" => true,
            "OnFailure" => ended.exit_code != 0,
            _ => false,
        },
        // A sidecar starts again; another init container only after it failed.
        1 => own == Some("Always") || (ended.exit_code != 0 && pod_policy != "Never"),
        _ => false,
    }
}

/// Stream a container's log. When following, a cut stream (API server restart, a
/// connection timeout, a container restarting) reconnects with backoff from the last
/// line seen, until the pod is gone or finished or the container has ended for good.
pub fn stream_logs(
    client: Client,
    ns: String,
    pod: String,
    container: Option<String>,
    previous: bool,
    since_seconds: Option<i64>,
) -> (TaskGuard, mpsc::UnboundedReceiver<LogMsg>) {
    let (tx, rx) = mpsc::unbounded();
    let guard = spawn_guarded(async move {
        let api: Api<Pod> = Api::namespaced(client, &ns);
        let mut shown = Shown::default();
        let mut failures = 0u32;
        loop {
            let lp = stream_params(container.clone(), previous, since_seconds, shown.newest);
            // A reconnect asks from the second of the newest line shown: those lines come again.
            let mut repeats = shown.repeats();
            // Ok(true): the stream went quiet for `LOG_IDLE`.
            let outcome: Result<bool> = async {
                let reader = tokio::time::timeout(LOG_IDLE, api.log_stream(&pod, &lp))
                    .await
                    .map_err(|_| anyhow!("no answer from the API server"))??;
                let mut lines = std::pin::pin!(lossy_lines(reader, MAX_LINE_BYTES).ready_chunks(500));
                loop {
                    let next = if previous {
                        lines.next().await
                    } else {
                        match tokio::time::timeout(LOG_IDLE, lines.next()).await {
                            Ok(next) => next,
                            Err(_) => return Ok(true),
                        }
                    };
                    let Some(chunk) = next else { break };
                    let mut out = Vec::with_capacity(chunk.len());
                    let mut cut = None;
                    for line in chunk {
                        match line {
                            Ok(l) => out.push(l),
                            Err(e) => {
                                cut = Some(e);
                                break;
                            }
                        }
                    }
                    let out = drop_repeats(out, &mut repeats);
                    shown.note(&out);
                    if !out.is_empty() {
                        failures = 0;
                        tx.unbounded_send(LogMsg::Lines(out))?;
                    }
                    if let Some(e) = cut {
                        return Err(e.into());
                    }
                }
                Ok(false)
            }
            .await;
            if tx.is_closed() {
                return;
            }
            // `previous` logs are complete; a stream that cannot come back is over.
            let why = match &outcome {
                // The container may just be quiet, or the connection died without closing
                // (sleep, VPN, a load balancer's idle timeout): ask again from the last line.
                Ok(true) => continue,
                Ok(false) if previous || !still_running(&api, &pod, container.as_deref()).await => {
                    let _ = tx.unbounded_send(LogMsg::End);
                    return;
                }
                Err(e) if previous || !retryable(e) => {
                    let _ = tx.unbounded_send(LogMsg::Error(short_error(e)));
                    return;
                }
                Ok(false) => "stream closed".to_string(),
                Err(e) => short_error(e),
            };
            failures = failures.saturating_add(1);
            if tx.unbounded_send(LogMsg::Reconnecting(why)).is_err() {
                return;
            }
            tokio::time::sleep(reconnect_delay(failures)).await;
        }
    });
    (guard, rx)
}

/// What a followed stream has shown: its newest line's time, and the lines (hashed) since
/// the start of that second, which a reconnect from that second sends again.
#[derive(Default)]
struct Shown {
    newest: Option<jiff::Timestamp>,
    lines: Vec<(jiff::Timestamp, u64)>,
}

impl Shown {
    /// Note lines just shown.
    fn note(&mut self, lines: &[String]) {
        for line in lines {
            let Some(t) = line_time(line) else { continue };
            let second = self.newest.map(jiff::Timestamp::as_second);
            if self.newest.is_none_or(|n| t > n) {
                self.newest = Some(t);
                if second != Some(t.as_second()) {
                    self.lines.retain(|(l, _)| l.as_second() >= t.as_second());
                }
            }
            if self.newest.is_some_and(|n| t.as_second() >= n.as_second()) {
                self.lines.push((t, line_hash(line)));
            }
        }
    }

    /// How many times each line shown comes again after a reconnect.
    fn repeats(&self) -> HashMap<u64, usize> {
        let mut out = HashMap::new();
        for (_, h) in &self.lines {
            *out.entry(*h).or_insert(0) += 1;
        }
        out
    }
}

/// A line's hash, to recognize it when it comes again.
fn line_hash(line: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    line.hash(&mut h);
    h.finish()
}

/// `lines` without the ones already shown before a reconnect. Lines are matched whole
/// (time included), so lines sharing a time, or out of time order (stdout and stderr),
/// are neither lost nor shown twice.
fn drop_repeats(lines: Vec<String>, repeats: &mut HashMap<u64, usize>) -> Vec<String> {
    if repeats.is_empty() {
        return lines;
    }
    lines
        .into_iter()
        .filter(|l| {
            let h = line_hash(l);
            let Some(n) = repeats.get_mut(&h) else { return true };
            *n -= 1;
            if *n == 0 {
                repeats.remove(&h);
            }
            false
        })
        .collect()
}

/// Lines split on `\n`, decoded leniently: a log line with invalid UTF-8 shows
/// replacement characters instead of ending the stream (`lines()` would error).
/// A line longer than `max` bytes is cut there (and marked), not held whole.
fn lossy_lines<R: futures::AsyncBufRead + Unpin>(
    reader: R,
    max: usize,
) -> impl futures::Stream<Item = std::io::Result<String>> {
    futures::stream::unfold(Some((reader, Vec::new())), move |state| async move {
        let (mut reader, mut buf) = state?;
        buf.clear();
        match read_line_capped(&mut reader, &mut buf, max).await {
            Ok(None) => None,
            Ok(Some(cut)) => {
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
                // A copy, not `from_utf8_lossy_owned`: `buf` is reused for the next line, and
                // the copy is sized to the line where `buf` keeps the room it grew to (the
                // log view holds thousands of lines).
                let mut line = String::from_utf8_lossy(&buf).into_owned();
                if cut {
                    line.push_str(CUT_MARK);
                }
                Some((Ok(line), Some((reader, buf))))
            }
            // The stream ends after an error.
            Err(e) => Some((Err(e), None)),
        }
    })
}

/// Read one line into `buf` (without its `\n`), keeping at most `max` bytes of it.
/// None at the end of the stream; else whether the line was cut.
async fn read_line_capped<R: futures::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Option<bool>> {
    let (mut read_any, mut cut) = (false, false);
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(read_any.then_some(cut));
        }
        read_any = true;
        let newline = available.iter().position(|b| *b == b'\n');
        let content = &available[..newline.unwrap_or(available.len())];
        let room = max.saturating_sub(buf.len());
        cut |= content.len() > room;
        buf.extend_from_slice(&content[..content.len().min(room)]);
        let used = newline.map_or(available.len(), |i| i + 1);
        reader.consume_unpin(used);
        if newline.is_some() {
            return Ok(Some(cut));
        }
    }
}

#[cfg(test)]
mod port_tests {
    use serde_json::json;

    #[test]
    fn named_ports_resolve_like_kubernetes() {
        let pod = json!({"spec": {
            "initContainers": [
                {"name": "migrate", "ports": [{"name": "admin", "containerPort": 1}]},
                {"name": "proxy", "restartPolicy": "Always", "ports": [
                    {"name": "https", "containerPort": 8443},
                    {"name": "dns", "containerPort": 53, "protocol": "UDP"},
                    {"name": "web", "containerPort": 9999}
                ]}
            ],
            "containers": [{"name": "app", "ports": [{"name": "web", "containerPort": 8080}]}],
            "ephemeralContainers": [{"name": "debug", "ports": [{"name": "debug", "containerPort": 2}]}]
        }});
        let tcp = json!({"port": 80});
        let port = |name: &str, sp: &serde_json::Value| super::named_target_port(&pod, name, sp);
        // A native sidecar's port is found; the main containers come first.
        assert_eq!(port("https", &tcp), Some(8443));
        assert_eq!(port("web", &tcp), Some(8080));
        // A plain init container and an ephemeral one serve nothing.
        assert_eq!(port("admin", &tcp), None);
        assert_eq!(port("debug", &tcp), None);
        // The protocol must match the Service port's.
        assert_eq!(port("dns", &tcp), None);
        assert_eq!(port("dns", &json!({"port": 53, "protocol": "UDP"})), Some(53));
        assert_eq!(super::serving_ports(&pod).count(), 4);
    }
}

#[cfg(test)]
mod counts_tests {
    use serde_json::json;

    #[test]
    fn ready_and_restarts_as_kubectl_counts_them() {
        let pod = json!({
            "spec": {
                "initContainers": [{"name": "migrate"}, {"name": "proxy", "restartPolicy": "Always"}],
                "containers": [{"name": "web"}, {"name": "worker"}]
            },
            "status": {
                "conditions": [{"type": "Ready", "status": "False"}],
                "initContainerStatuses": [
                    {"name": "migrate", "ready": false, "restartCount": 2},
                    {"name": "proxy", "ready": true, "restartCount": 1}
                ],
                "containerStatuses": [
                    {"name": "web", "ready": true, "restartCount": 3},
                    {"name": "worker", "ready": false, "restartCount": 0}
                ]
            }
        });
        // web and the proxy sidecar are ready, of web, worker and the sidecar.
        assert_eq!(super::pod_counts(&pod), super::PodCounts { ready: 2, total: 3, restarts: 6 });
        assert!(!super::pod_ready(&pod));
        let ready = json!({"status": {"conditions": [{"type": "Ready", "status": "True"}]}});
        assert!(super::pod_ready(&ready));
        assert_eq!(super::pod_counts(&json!({})), super::PodCounts::default());
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use futures::StreamExt as _;
    use proptest::prelude::*;

    use super::{ClusterEvent, EventLine, grouped};

    fn event(pod: u8, reason: u8, warning: bool, secs: Option<i64>, count: i32) -> ClusterEvent {
        ClusterEvent {
            line: EventLine {
                namespace: Some("shop".into()),
                name: format!("e{pod}-{reason}-{secs:?}"),
                age: String::new(),
                first: None,
                last: secs.map(|s| jiff::Timestamp::from_second(1_700_000_000 + s).unwrap()),
                kind: if warning { "Warning" } else { "Normal" }.into(),
                reason: format!("R{reason}"),
                message: format!("at {secs:?}"),
                count,
                source: String::new(),
            },
            object_kind: "Pod".into(),
            object_namespace: Some("shop".into()),
            object_name: format!("web-{pod}"),
            events: 1,
        }
    }

    /// An event said once has no repeat; one said again says how often, and over how long
    /// when its first and last times are known.
    #[test]
    fn repeats() {
        let at = |s: i64| Some(jiff::Timestamp::from_second(1_700_000_000 + s).unwrap());
        let line = |count, first, last| EventLine { first, last, count, ..event(0, 0, true, None, 1).line };
        assert_eq!(line(1, at(0), at(600)).repeats(), None);
        assert_eq!(line(10, at(0), at(660)).repeats().as_deref(), Some("×10 over 11m"));
        assert_eq!(line(3, None, at(60)).repeats().as_deref(), Some("×3"));
        assert_eq!(line(3, at(60), at(60)).repeats().as_deref(), Some("×3"));
    }

    /// The first time, and who reported it, from the new fields or the old ones.
    #[test]
    fn first_time_and_source() {
        let e: super::LeanEvent = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "e", "namespace": "shop", "creationTimestamp": "2026-01-01T00:00:00Z"},
            "involvedObject": {},
            "firstTimestamp": "2026-01-01T00:00:05Z",
            "lastTimestamp": "2026-01-01T00:11:05Z",
            "count": 10,
            "source": {"component": "external-secrets"},
            "type": "Warning", "reason": "UpdateFailed", "message": "could not get secret data from provider"
        }))
        .unwrap();
        let l = super::event_line(e);
        assert_eq!(l.source, "external-secrets");
        assert_eq!(l.repeats().as_deref(), Some("×10 over 11m"));
        let e: super::LeanEvent = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "e", "creationTimestamp": "2026-01-01T00:00:00Z"},
            "involvedObject": {},
            "reportingComponent": "kubelet",
            "source": {"component": "old"},
        }))
        .unwrap();
        let l = super::event_line(e);
        assert_eq!((l.source.as_str(), l.first), ("kubelet", Some("2026-01-01T00:00:00Z".parse().unwrap())));
    }

    proptest! {
        /// One row per object, type and reason; its count is theirs added up, its message and
        /// time the latest one's, and no event is lost.
        #[test]
        fn events_of_one_object_and_reason_are_one(
            raw in prop::collection::vec((0u8..4, 0u8..3, any::<bool>(), prop::option::of(0i64..100), 1i32..50), 0..60)
        ) {
            let groups = grouped(raw.iter().map(|&(p, r, w, s, c)| event(p, r, w, s, c)));
            let mut seen = HashMap::new();
            for g in &groups {
                let key = (g.object_name.clone(), g.line.kind.clone(), g.line.reason.clone());
                prop_assert!(seen.insert(key, ()).is_none(), "one row per object, type and reason");
                let of: Vec<_> = raw
                    .iter()
                    .filter(|&&(p, r, w, _, _)| {
                        format!("web-{p}") == g.object_name
                            && format!("R{r}") == g.line.reason
                            && (if w { "Warning" } else { "Normal" }) == g.line.kind
                    })
                    .collect();
                prop_assert_eq!(g.events, of.len());
                prop_assert_eq!(g.line.count, of.iter().map(|e| e.4).sum::<i32>());
                let latest = of.iter().map(|e| e.3).max().flatten();
                prop_assert_eq!(g.line.last, latest.map(|s| jiff::Timestamp::from_second(1_700_000_000 + s).unwrap()));
                prop_assert_eq!(&g.line.message, &format!("at {:?}", g.line.last.map(|t| t.as_second() - 1_700_000_000)));
            }
            prop_assert_eq!(groups.iter().map(|g| g.events).sum::<usize>(), raw.len());
        }
    }

    /// An API server keeping `per_namespace` Warning events and as many Normal ones in each
    /// namespace from a to z, each about its own pod. It lists them as a real one does: by
    /// namespace and name, never by time, `limit` at a time (at most `page`: a server may send
    /// fewer), with a `continue` token while more follow. Records the requests it was sent.
    #[derive(Clone)]
    struct Events {
        per_namespace: usize,
        page: usize,
        asked: Arc<Mutex<Vec<String>>>,
        /// How many of the next requests with a `continue` token find it expired (410 Gone).
        expire: Arc<Mutex<usize>>,
    }

    impl Events {
        fn new(per_namespace: usize, page: usize) -> Self {
            Self { per_namespace, page, asked: Arc::default(), expire: Arc::default() }
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl tower::Service<http::Request<kube::client::Body>> for Events {
        type Response = http::Response<http_body_util::Full<bytes::Bytes>>;
        type Error = std::convert::Infallible;
        type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

        fn poll_ready(&mut self, _: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: http::Request<kube::client::Body>) -> Self::Future {
            let (path, query) = (req.uri().path(), req.uri().query().unwrap_or_default());
            self.asked.lock().unwrap().push(format!("{path}?{query}"));
            let param = |key: &str| query.split('&').find_map(|p| p.strip_prefix(key)?.strip_prefix('='));
            let selector = param("fieldSelector").unwrap_or_default();
            let warnings_only = selector == "type%3DWarning";
            let uid = selector.strip_prefix("involvedObject.uid%3D");
            let limit = param("limit").and_then(|l| l.parse().ok()).unwrap_or(usize::MAX).min(self.page);
            let from: usize = param("continue").and_then(|c| c.parse().ok()).unwrap_or(0);
            if param("continue").is_some() {
                let mut expire = self.expire.lock().unwrap();
                if *expire > 0 {
                    *expire -= 1;
                    let gone = serde_json::json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
                        "message": "The provided continue parameter is too old", "reason": "Expired", "code": 410});
                    let response =
                        http::Response::builder().status(410).body(gone.to_string().into_bytes().into()).unwrap();
                    return std::future::ready(Ok(response));
                }
            }
            let one = path.strip_prefix("/api/v1/namespaces/").and_then(|p| p.strip_suffix("/events"));
            // In key order: by namespace, then by name.
            let stored: Vec<(String, usize, bool)> = ('a'..='z')
                .map(String::from)
                .filter(|ns| one.is_none_or(|o| o == ns.as_str()))
                .flat_map(|ns| (0..self.per_namespace).flat_map(move |i| [false, true].map(|w| (ns.clone(), i, w))))
                .filter(|(_, _, warning)| *warning || !warnings_only)
                .filter(|(ns, i, _)| uid.is_none_or(|u| u == format!("{ns}-{i}")))
                .collect();
            let event = |(ns, i, warning): &(String, usize, bool)| {
                let (kind, reason) = if *warning { ("Warning", "BackOff") } else { ("Normal", "Pulled") };
                // A pod's Warning a second after its Normal event.
                let at = 1_767_225_600 + 2 * i64::try_from(*i).unwrap() + i64::from(*warning);
                serde_json::json!({
                    "metadata": {
                        "name": format!("web-{i:05}.{kind}"), "namespace": ns, "creationTimestamp": "2026-01-01T00:00:00Z",
                        // Most of a stored event's bytes, which the views never read.
                        "managedFields": [{"manager": "kubelet", "operation": "Update", "apiVersion": "v1",
                            "fieldsType": "FieldsV1", "fieldsV1": {"f:count": {}, "f:lastTimestamp": {}, "f:message": {}}}],
                    },
                    "involvedObject": {"kind": "Pod", "namespace": ns, "name": format!("web-{i}"), "uid": format!("{ns}-{i}")},
                    "type": kind, "reason": reason, "message": "something happened", "count": 1,
                    "lastTimestamp": jiff::Timestamp::from_second(at).unwrap().to_string(),
                    "source": {"component": "kubelet", "host": "node-1"},
                })
            };
            let items: Vec<serde_json::Value> = stored.iter().skip(from).take(limit).map(event).collect();
            let next = from + items.len();
            let mut metadata = serde_json::json!({"resourceVersion": "7"});
            if next < stored.len() {
                metadata["continue"] = next.to_string().into();
            }
            let body =
                serde_json::json!({"kind": "EventList", "apiVersion": "v1", "metadata": metadata, "items": items});
            let response = http::Response::builder().status(200).body(body.to_string().into_bytes().into()).unwrap();
            std::future::ready(Ok(response))
        }
    }

    /// When the `Events` server's first event happened: its Warnings come a second after each
    /// pod's Normal event, two seconds apart.
    fn first_event() -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_767_225_600).unwrap()
    }

    /// The overview's warnings: every Warning of every namespace added up by reason, a page of
    /// 5,000 at a time, Warnings only; those last seen before the time asked are left out.
    #[tokio::test(flavor = "multi_thread")]
    async fn warnings_are_added_up_by_reason_page_by_page() {
        let cluster = Events::new(200, usize::MAX);
        let client = kube::Client::new(cluster.clone(), "default");
        let all = super::warning_reasons(client.clone(), None, first_event()).await.unwrap();
        let read: Vec<(&str, i64)> = all.iter().map(|w| (w.reason.as_str(), w.count)).collect();
        assert_eq!(read, [("BackOff", 26 * 200)]);
        assert_eq!(all[0].last, first_event() + jiff::SignedDuration::from_secs(2 * 199 + 1));
        // 5,200 Warnings: two pages.
        let asked = cluster.asked();
        assert_eq!(asked.len(), 2, "{asked:?}");
        let warnings_page = |q: &String| {
            q.starts_with("/api/v1/events?") && q.contains("fieldSelector=type%3DWarning") && q.contains("limit=5000")
        };
        assert!(asked.iter().all(warnings_page), "{asked:?}");
        // The first 100 pods of each namespace last warned less than 200 s after the first event:
        // left out.
        let since = first_event() + jiff::SignedDuration::from_secs(200);
        let recent = super::warning_reasons(client, Some("z".into()), since).await.unwrap();
        assert_eq!(recent.iter().map(|w| w.count).collect::<Vec<_>>(), [100]);
        assert!(cluster.asked().last().unwrap().starts_with("/api/v1/namespaces/z/events?"));
    }

    /// A `continue` token that expired midway starts the read over once, from a fresh list:
    /// the Warnings are counted once, not the first pages twice. Expired again, it fails.
    #[tokio::test(flavor = "multi_thread")]
    async fn warnings_read_again_once_when_a_page_expired() {
        let cluster = Events::new(200, usize::MAX);
        *cluster.expire.lock().unwrap() = 1;
        let client = kube::Client::new(cluster.clone(), "default");
        let all = super::warning_reasons(client.clone(), None, first_event()).await.unwrap();
        assert_eq!(all.iter().map(|w| w.count).collect::<Vec<_>>(), [26 * 200]);
        // The first page, its expired next one, then both pages again.
        let asked = cluster.asked();
        assert_eq!(asked.len(), 4, "{asked:?}");
        assert!(!asked[2].contains("continue="), "{asked:?}");
        *cluster.expire.lock().unwrap() = 2;
        let failed = super::warning_reasons(client, None, first_event()).await;
        assert_eq!(failed.err().and_then(|e| crate::k8s::api_status(&e)), Some(410));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        /// Every Warning is counted once, however few events the API server sends a page: none
        /// left out, none twice, and no request more than its pages.
        #[test]
        fn every_warning_is_counted_once(per_namespace in 0usize..8, page in 1usize..60) {
            let cluster = Events::new(per_namespace, page);
            let client = cluster.clone();
            let reasons = futures::executor::block_on(crate::k8s::run(async move {
                super::warning_reasons(kube::Client::new(client, "default"), None, first_event()).await
            }))
            .unwrap();
            let stored = 26 * per_namespace;
            let counts: Vec<i64> = reasons.iter().map(|w| w.count).collect();
            prop_assert_eq!(counts, if stored == 0 { vec![] } else { vec![i64::try_from(stored).unwrap()] });
            prop_assert_eq!(cluster.asked().len(), stored.div_ceil(page).max(1));
        }
    }

    /// Events recorded through events.k8s.io keep their repeats in `series`, their own time
    /// being the first: they count as the series says, as of when it last happened.
    #[test]
    fn warnings_count_event_series() {
        let now = jiff::Timestamp::now();
        let two_hours_ago = (now - jiff::SignedDuration::from_secs(7200)).to_string();
        let e = serde_json::json!({
            "reason": "FailedScheduling",
            "eventTime": two_hours_ago,
            "lastTimestamp": null,
            "metadata": {"creationTimestamp": two_hours_ago},
            "series": {"count": 120, "lastObservedTime": now.to_string()},
        });
        let mut tally = super::ByReason::since(now - jiff::SignedDuration::from_secs(3600));
        tally.add(serde_json::from_value(e).unwrap());
        let read: Vec<(String, i64)> = tally.sorted().into_iter().map(|w| (w.reason, w.count)).collect();
        assert_eq!(read, [("FailedScheduling".to_string(), 120)]);
    }

    /// 2026-01-01T03:00:00Z: the events of `whole_event` happen in the three hours before.
    fn base() -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_767_236_400).unwrap()
    }

    /// A Warning as the API server sends it: a reason (or none), counts and times (minutes
    /// before `base`), each maybe missing or null, and fields the overview never reads.
    fn whole_event() -> impl Strategy<Value = serde_json::Value> {
        // None: missing; Some(None): null; Some(Some(m)): m minutes before `base`.
        let time = || prop::option::of(prop::option::of(0i64..180));
        let series = prop::option::of((prop::option::of(0i32..200), prop::option::of(0i64..180)));
        (prop::option::of(0u8..3), prop::option::of(0i32..50), series, time(), time(), prop::option::of(0i64..180))
            .prop_map(|(reason, count, series, last, event_time, created)| {
                let at = |m: i64| base() - jiff::SignedDuration::from_mins(m);
                // `eventTime` and `series.lastObservedTime` are MicroTimes.
                let micro = |m: i64| format!("{}.000000Z", at(m).to_string().trim_end_matches('Z'));
                let mut e = serde_json::json!({
                    "metadata": {"name": "e", "namespace": "shop", "managedFields": [{"manager": "kubelet"}]},
                    "involvedObject": {"kind": "Pod", "name": "web"},
                    "type": "Warning",
                    "message": "something happened",
                });
                if let Some(r) = reason {
                    e["reason"] = format!("R{r}").into();
                }
                if let Some(c) = count {
                    e["count"] = c.into();
                }
                if let Some((count, observed)) = series {
                    e["series"] = serde_json::json!({});
                    if let Some(c) = count {
                        e["series"]["count"] = c.into();
                    }
                    if let Some(m) = observed {
                        e["series"]["lastObservedTime"] = micro(m).into();
                    }
                }
                if let Some(t) = last {
                    e["lastTimestamp"] = t.map(|m| at(m).to_string()).into();
                }
                if let Some(t) = event_time {
                    e["eventTime"] = t.map(micro).into();
                }
                if let Some(m) = created {
                    e["metadata"]["creationTimestamp"] = at(m).to_string().into();
                }
                e
            })
    }

    /// How the overview added up warnings before it read them lean: from whole events as JSON.
    fn warnings_of_values(events: &[serde_json::Value], since: jiff::Timestamp) -> Vec<(String, i64, jiff::Timestamp)> {
        use crate::json::{i64_at, str_or_empty as st, time_at as ts};
        let n = |e: &serde_json::Value, p: &str| i64_at(e, p).unwrap_or(0);
        let mut by_reason: std::collections::BTreeMap<String, (i64, jiff::Timestamp)> = Default::default();
        for e in events {
            let Some(last) = ts(e, "/series/lastObservedTime")
                .or_else(|| ts(e, "/lastTimestamp"))
                .or_else(|| ts(e, "/eventTime"))
                .or_else(|| ts(e, "/metadata/creationTimestamp"))
            else {
                continue;
            };
            if last < since {
                continue;
            }
            let w = by_reason.entry(st(e, "/reason").to_string()).or_insert((0, last));
            w.0 += n(e, "/series/count").max(n(e, "/count")).max(1);
            w.1 = w.1.max(last);
        }
        let mut out: Vec<(String, i64, jiff::Timestamp)> = by_reason.into_iter().map(|(r, (c, l))| (r, c, l)).collect();
        out.sort_by_key(|w| std::cmp::Reverse(w.1));
        out
    }

    proptest! {
        /// Read lean, warnings add up as they did from whole events: the same reasons, counts
        /// and last times, in the same order, whichever of their fields are there.
        #[test]
        fn warnings_add_up_as_whole_events_did(events in prop::collection::vec(whole_event(), 0..40)) {
            let since = base() - jiff::SignedDuration::from_mins(60);
            let mut tally = super::ByReason::since(since);
            for e in &events {
                tally.add(serde_json::from_value(e.clone()).unwrap());
            }
            let read: Vec<(String, i64, jiff::Timestamp)> =
                tally.sorted().into_iter().map(|w| (w.reason, w.count, w.last)).collect();
            prop_assert_eq!(read, warnings_of_values(&events, since));
        }
    }

    #[test]
    fn a_container_that_ended_for_good_logs_no_more() {
        let pod = |policy: &str, statuses: serde_json::Value| -> super::Pod {
            let mut pod = serde_json::json!({
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": {"name": "web-1"},
                "spec": {
                    "restartPolicy": policy,
                    "initContainers": [{"name": "migrate"}, {"name": "proxy", "restartPolicy": "Always"}],
                    "containers": [{"name": "app"}],
                },
                "status": {"phase": "Running"},
            });
            pod["status"].as_object_mut().unwrap().extend(statuses.as_object().unwrap().clone());
            serde_json::from_value(pod).unwrap()
        };
        let ended = |name: &str, code: i32| serde_json::json!({"name": name, "image": "", "imageID": "", "ready": false, "restartCount": 0, "state": {"terminated": {"exitCode": code}}});
        let running = |name: &str| serde_json::json!({"name": name, "image": "", "imageID": "", "ready": true, "restartCount": 0, "state": {"running": {}}});
        let init = |s| serde_json::json!({"initContainerStatuses": [s]});
        let app = |s| serde_json::json!({"containerStatuses": [s]});
        // An init container that succeeded is done; one that failed runs again unless Never.
        assert!(!super::may_log_more(&pod("Always", init(ended("migrate", 0))), Some("migrate")));
        assert!(super::may_log_more(&pod("Always", init(ended("migrate", 1))), Some("migrate")));
        assert!(!super::may_log_more(&pod("Never", init(ended("migrate", 1))), Some("migrate")));
        // A sidecar starts again.
        assert!(super::may_log_more(&pod("Never", init(ended("proxy", 0))), Some("proxy")));
        // App containers follow the pod's restart policy.
        assert!(super::may_log_more(&pod("Always", app(ended("app", 0))), Some("app")));
        assert!(!super::may_log_more(&pod("OnFailure", app(ended("app", 0))), Some("app")));
        assert!(super::may_log_more(&pod("OnFailure", app(ended("app", 2))), Some("app")));
        assert!(!super::may_log_more(&pod("Never", app(ended("app", 2))), Some("app")));
        // An ephemeral container never starts again.
        let debug = serde_json::json!({"ephemeralContainerStatuses": [ended("debugger-x", 0)]});
        assert!(!super::may_log_more(&pod("Always", debug), Some("debugger-x")));
        // Running, unknown or not chosen: it may.
        assert!(super::may_log_more(&pod("Never", app(running("app"))), Some("app")));
        assert!(super::may_log_more(&pod("Never", app(running("app"))), Some("other")));
        assert!(super::may_log_more(&pod("Never", app(ended("app", 0))), None));
        // A finished pod logs no more.
        let mut done = pod("Always", app(running("app")));
        done.status.as_mut().unwrap().phase = Some("Succeeded".into());
        assert!(!super::may_log_more(&done, Some("app")));
    }

    fn lines(data: &[u8], max: usize) -> Vec<String> {
        futures::executor::block_on(super::lossy_lines(data, max).map(|l| l.unwrap()).collect::<Vec<_>>())
    }

    #[test]
    fn default_container_first() {
        let names = || vec!["linkerd-proxy".to_string(), "app".to_string()];
        assert_eq!(super::default_first(names(), Some("app")), ["app", "linkerd-proxy"]);
        assert_eq!(super::default_first(names(), None), ["linkerd-proxy", "app"]);
        assert_eq!(super::default_first(names(), Some("gone")), ["linkerd-proxy", "app"]);
        let pod = serde_json::json!({
            "metadata": {"annotations": {"kubectl.kubernetes.io/default-container": "app"}},
            "spec": {"containers": [{"name": "linkerd-proxy"}, {"name": "app"}]},
        });
        assert_eq!(super::pod_containers(&pod), ["app", "linkerd-proxy"]);
        assert!(super::pod_containers(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn shell_container_like_kubectl() {
        let pod = |annotation: Option<&str>| {
            let mut pod = serde_json::json!({
                "spec": {
                    "containers": [{"name": "nginx"}, {"name": "uwsgi"}, {"name": "uwsgi-exporter"}],
                    "ephemeralContainers": [{"name": "debugger-x"}],
                },
            });
            if let Some(a) = annotation {
                pod["metadata"] = serde_json::json!({"annotations": {"kubectl.kubernetes.io/default-container": a}});
            }
            pod
        };
        // No annotation: the first container, never none for a pod with several.
        assert_eq!(super::default_container(&pod(None)).as_deref(), Some("nginx"));
        // The annotation, when it names one of the pod's containers.
        assert_eq!(super::default_container(&pod(Some("uwsgi"))).as_deref(), Some("uwsgi"));
        // A name that isn't one (or an ephemeral one) is ignored, as kubectl does.
        assert_eq!(super::default_container(&pod(Some("gone"))).as_deref(), Some("nginx"));
        assert_eq!(super::default_container(&pod(Some("debugger-x"))).as_deref(), Some("nginx"));
        assert_eq!(super::default_container(&serde_json::json!({})), None);
        // The pickers offer every container, default first, then the debug ones.
        assert_eq!(super::pod_containers(&pod(Some("uwsgi"))), ["uwsgi", "nginx", "uwsgi-exporter", "debugger-x"]);
        // The typed read agrees with the listed one.
        let typed: super::Pod = serde_json::from_value(pod(Some("uwsgi"))).unwrap();
        assert_eq!(super::typed_pod_containers(&typed), super::pod_containers(&pod(Some("uwsgi"))));
    }

    /// Native sidecars and init containers are listed and picked like the others, after
    /// them and in their order, then the debug ones; the default stays one of the pod's own.
    #[test]
    fn sidecars_and_init_containers_are_listed_and_picked() {
        use super::ContainerKind::{Ephemeral, Init, Main, Sidecar};
        let pod = serde_json::json!({
            "metadata": {"annotations": {"kubectl.kubernetes.io/default-container": "helper"}},
            "spec": {
                "initContainers": [
                    {"name": "migrate", "image": "m:1"},
                    {"name": "proxy-sidecar", "image": "p:1", "restartPolicy": "Always"},
                ],
                "containers": [{"name": "app", "image": "a:1"}, {"name": "helper", "image": "h:1"}],
                "ephemeralContainers": [{"name": "debugger", "image": "busybox"}],
            },
            "status": {
                "containerStatuses": [{"name": "app", "ready": true}],
                "initContainerStatuses": [{"name": "proxy-sidecar", "ready": true}],
            },
        });
        let all = super::spec_containers(&pod["spec"]);
        let listed: Vec<_> = all.iter().map(|c| (c.name, c.kind)).collect();
        assert_eq!(
            listed,
            [("app", Main), ("helper", Main), ("migrate", Init), ("proxy-sidecar", Sidecar), ("debugger", Ephemeral)]
        );
        // Each one's status is read from its own list.
        let ready =
            |name: &str| all.iter().find(|c| c.name == name).and_then(|c| c.status(&pod)).map(|s| s["ready"].clone());
        assert_eq!(ready("proxy-sidecar"), Some(serde_json::json!(true)));
        assert_eq!(ready("app"), Some(serde_json::json!(true)));
        assert_eq!(ready("migrate"), None);
        assert_eq!(super::pod_containers(&pod), ["helper", "app", "migrate", "proxy-sidecar", "debugger"]);
        let mut bare = pod.clone();
        bare.as_object_mut().unwrap().remove("status");
        let typed: super::Pod = serde_json::from_value(bare).unwrap();
        assert_eq!(super::typed_pod_containers(&typed), super::pod_containers(&pod));
        // The annotation naming a sidecar is ignored: the default is one of the pod's own.
        let mut sidecar_default = pod.clone();
        sidecar_default["metadata"]["annotations"]["kubectl.kubernetes.io/default-container"] = "proxy-sidecar".into();
        assert_eq!(super::default_container(&sidecar_default).as_deref(), Some("app"));
        // A template has the same containers, and a revision's images list them all.
        let rev = serde_json::json!({"spec": {"template": {"spec": pod["spec"].clone()}}});
        assert_eq!(
            super::super::rollouts::images(&rev),
            ["app=a:1", "helper=h:1", "migrate=m:1", "proxy-sidecar=p:1", "debugger=busybox"]
        );
    }

    #[test]
    fn event_series_count_and_time() {
        let event = |v: serde_json::Value| serde_json::from_value::<super::LeanEvent>(v).unwrap();
        let e = event(serde_json::json!({
            "metadata": {"name": "web.1", "creationTimestamp": "2024-01-01T00:00:00Z"},
            "involvedObject": {},
            "eventTime": "2024-01-01T00:00:00.000000Z",
            "series": {"count": 300, "lastObservedTime": "2024-01-01T02:00:00.000000Z"},
        }));
        assert_eq!(super::event_count(&e), 300);
        assert_eq!(super::event_last(&e), "2024-01-01T02:00:00Z".parse().ok());
        let e = event(serde_json::json!({
            "metadata": {"name": "web.2"},
            "involvedObject": {},
            "count": 4,
            "lastTimestamp": "2024-01-01T01:00:00Z",
        }));
        assert_eq!(super::event_count(&e), 4);
        assert_eq!(super::event_last(&e), "2024-01-01T01:00:00Z".parse().ok());
        assert_eq!(super::event_count(&event(serde_json::json!({"metadata": {}, "involvedObject": {}}))), 1);
    }

    #[test]
    fn events_by_uid_else_by_name() {
        let uid = "0b6f3c1e-8f7a-4c2e-9d1b-2a3c4d5e6f70";
        assert_eq!(super::events_selector("Pod", "web-1", uid).unwrap(), format!("involvedObject.uid={uid}"));
        for stand_in in ["", "default/web-1", "/node-1"] {
            assert_eq!(
                super::events_selector("Pod", "web-1", stand_in).unwrap(),
                "involvedObject.kind=Pod,involvedObject.name=web-1"
            );
        }
        assert!(super::events_selector("Pod", "x,involvedObject.namespace=y", "").is_err());
    }

    #[test]
    fn invalid_utf8_lines_survive() {
        assert_eq!(lines(b"ok\nbad \xff byte\r\nlast", 1024), ["ok", "bad \u{fffd} byte", "last"]);
        assert_eq!(lines(b"\n\nx\n", 1024), ["", "", "x"]);
        assert!(lines(b"", 1024).is_empty());
    }

    #[test]
    fn long_lines_are_cut() {
        let cut = |s: &str| format!("{s}{}", super::CUT_MARK);
        assert_eq!(lines(b"0123456789abc\nok\n12345678\n", 8), [cut("01234567"), "ok".into(), "12345678".into()]);
        // A line longer than the reader's buffer, without a final newline.
        let long = vec![b'x'; 100_000];
        let got = lines(&long, 64 << 10);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].len(), (64 << 10) + super::CUT_MARK.len());
    }

    #[test]
    fn reconnects_resume_after_the_last_line() {
        let t = |s: i64| jiff::Timestamp::from_second(1_700_000_000 + s).unwrap();
        let line = |s: i64, text: &str| format!("{} {text}", t(s));
        // CRI-O stamps a whole read with one time; stderr can be stamped before stdout.
        let mut shown = super::Shown::default();
        shown.note(&[line(0, "older second"), line(2, "a"), line(2, "b")]);
        shown.note(&[line(2, "b"), line(3, "stdout"), line(2, "stderr")]);
        assert_eq!(shown.newest, Some(t(3)));
        // The reconnect from second 3 sends that second's lines again, then new ones.
        let mut repeats = shown.repeats();
        let got = super::drop_repeats(vec![line(3, "stdout")], &mut repeats);
        assert!(got.is_empty());
        let got = super::drop_repeats(vec![line(3, "new"), line(3, "stdout"), "no time".into()], &mut repeats);
        assert_eq!(got, [line(3, "new"), line(3, "stdout"), "no time".to_string()]);
        assert_eq!(super::drop_repeats(vec![line(1, "a")], &mut Default::default()).len(), 1);
        // Resuming asks from the whole second of the last line, without a tail.
        let resume: jiff::Timestamp = "2024-01-01T00:00:05.75Z".parse().unwrap();
        let lp = super::stream_params(None, false, Some(60), Some(resume));
        assert_eq!(lp.since_time.map(k8s_openapi::jiff::Timestamp::as_second), Some(resume.as_second()));
        assert_eq!((lp.tail_lines, lp.since_seconds, lp.follow), (None, None, true));
        assert_eq!(super::reconnect_delay(1).as_secs(), 1);
        assert_eq!(super::reconnect_delay(3).as_secs(), 4);
        assert_eq!(super::reconnect_delay(50).as_secs(), 30);
        assert!(super::retryable(&anyhow::anyhow!("connection reset")));
    }

    #[test]
    fn a_summary_says_how_often_and_over_how_many_events() {
        let mut e = event(0, 0, true, None, 1);
        assert_eq!(e.summary(), "Warning R0: at None");
        e.line.count = 3;
        assert_eq!(e.summary(), "Warning R0: at None (×3)");
        e.line.count = 5;
        e.events = 2;
        assert_eq!(e.summary(), "Warning R0: at None (×5, 2 events)");
    }

    #[test]
    fn of_two_events_at_the_same_time_with_the_same_name_the_first_is_kept() {
        let first = event(0, 0, true, Some(5), 1);
        let mut again = event(0, 0, true, Some(5), 1);
        again.line.message = "said again".into();
        let g = grouped([first, again]);
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].line.message.as_str(), g[0].line.count), ("at Some(5)", 2));
    }

    #[test]
    fn the_read_limits() {
        assert_eq!(super::LOGS_TEXT_LIMIT, 8 * 1024 * 1024);
        assert_eq!(super::MAX_LINE_BYTES, 64 * 1024);
    }

    #[test]
    fn a_stream_asks_for_what_was_chosen() {
        let lp = super::stream_params(Some("app".into()), true, Some(60), None);
        assert_eq!(lp.container.as_deref(), Some("app"));
        assert!(lp.previous && !lp.follow && lp.timestamps);
        // A time window replaces the tail.
        assert_eq!((lp.tail_lines, lp.since_seconds), (None, Some(60)));
        let lp = super::stream_params(None, false, None, None);
        assert_eq!((lp.tail_lines, lp.since_seconds), (Some(crate::settings::get().log_tail_lines), None));
        assert!(!lp.previous && lp.follow);
    }

    #[test]
    fn only_a_container_still_starting_is_worth_asking_again() {
        let refused = |code: u16, message: &str| -> anyhow::Error {
            kube::Error::Api(kube::core::Status::failure(message, "BadRequest").with_code(code).boxed()).into()
        };
        assert!(super::retryable(&refused(
            400,
            "container \"app\" in pod \"web-1\" is waiting to start: ContainerCreating"
        )));
        assert!(!super::retryable(&refused(400, "a container name must be specified")));
        assert!(!super::retryable(&refused(404, "pods \"web-1\" not found")));
        assert!(super::retryable(&refused(503, "unavailable")));
    }

    #[test]
    fn a_container_of_its_own_restart_policy() {
        let pod: super::Pod = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "web-1"},
            "spec": {"restartPolicy": "Never", "containers": [{"name": "side"}, {"name": "app", "restartPolicy": "Always"}]},
            "status": {"phase": "Running", "containerStatuses": [{"name": "app", "image": "", "imageID": "", "ready": false,
                "restartCount": 0, "state": {"terminated": {"exitCode": 0}}}]},
        }))
        .unwrap();
        assert!(super::may_log_more(&pod, Some("app")));
    }

    #[test]
    fn lines_of_an_older_second_are_not_kept_for_a_reconnect() {
        let t = |s: i64| jiff::Timestamp::from_second(1_700_000_000 + s).unwrap();
        let line = |s: i64, text: &str| format!("{} {text}", t(s));
        let mut shown = super::Shown::default();
        shown.note(&[line(0, "a"), line(1, "b")]);
        let expected: HashMap<u64, usize> = [(super::line_hash(&line(1, "b")), 1)].into();
        assert_eq!(shown.repeats(), expected);
        assert_ne!(super::line_hash("a"), super::line_hash("b"));
    }

    fn logs_api(pod: (u16, serde_json::Value), log: (u16, serde_json::Value)) -> crate::k8s::fake_api::FakeApi {
        crate::k8s::fake_api::FakeApi::by_path(move |path| match path {
            "/api/v1/namespaces/shop/pods/web-1/log" => log.clone(),
            "/api/v1/namespaces/shop/pods/web-1" => pod.clone(),
            _ => crate::k8s::fake_api::refused(404),
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn logs_text_asks_for_what_was_chosen() {
        let api = logs_api(crate::k8s::fake_api::refused(404), (200, "one\ntwo\n".into()));
        let text =
            super::logs_text(api.client(), "shop".into(), "web-1".into(), Some("app".into()), 50, Some(300), true)
                .await
                .unwrap();
        assert_eq!(text, "one\ntwo\n");
        let asked = api.urls();
        let query = asked[0].split_once('?').unwrap().1;
        for part in ["container=app", "tailLines=50", "sinceSeconds=300", "previous=true", "limitBytes=8388608"] {
            assert!(query.split('&').any(|p| p == part), "{part} in {query}");
        }
    }

    /// The messages of a followed stream of `web-1`, until it ends or reconnects.
    async fn followed(api: &crate::k8s::fake_api::FakeApi) -> Vec<String> {
        let (_guard, mut rx) = super::stream_logs(api.client(), "shop".into(), "web-1".into(), None, false, None);
        let mut out = Vec::new();
        while let Ok(Some(msg)) = tokio::time::timeout(std::time::Duration::from_secs(10), rx.next()).await {
            let (text, last) = match msg {
                super::LogMsg::Lines(l) => (format!("lines {}", l.join("|")), false),
                super::LogMsg::Reconnecting(_) => ("reconnecting".into(), true),
                super::LogMsg::End => ("end".into(), true),
                super::LogMsg::Error(e) => (format!("error {e}"), true),
            };
            out.push(text);
            if last {
                break;
            }
        }
        out
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_followed_stream_ends_with_its_pod_or_container() {
        let log = (200, serde_json::Value::from("2024-01-01T00:00:01Z hello\n"));
        // The pod is gone: the end.
        let api = logs_api(crate::k8s::fake_api::refused(404), log.clone());
        assert_eq!(followed(&api).await, ["lines 2024-01-01T00:00:01Z hello", "end"]);
        // It still runs: the stream is asked again.
        let running = serde_json::json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "web-1"},
            "status": {"phase": "Running"}});
        let api = logs_api((200, running), log);
        assert_eq!(followed(&api).await, ["lines 2024-01-01T00:00:01Z hello", "reconnecting"]);
        // Refused for good, or failing for now.
        let api = logs_api(crate::k8s::fake_api::refused(404), crate::k8s::fake_api::refused(403));
        let got = followed(&api).await;
        assert!(got.len() == 1 && got[0].starts_with("error"), "{got:?}");
        let api = logs_api(crate::k8s::fake_api::refused(404), crate::k8s::fake_api::refused(500));
        assert_eq!(followed(&api).await, ["reconnecting"]);
    }
}
