//! The waves of a sync, as the Sync card and dialog follow it. Argo CD runs a sync phase by
//! phase (`PreSync`, `Sync`, `PostSync`), and each phase wave by wave, the lowest first
//! (`argocd.argoproj.io/sync-wave`, 0 when not said): it applies a wave's resources and starts
//! its hooks, waits until all of them are healthy (or completed), then goes on to the next. A
//! sync that stops stops in a wave, and the waves after it don't run.
//!
//! - which resources each wave holds: the Application's status (`status.resources[].syncWave`)
//!   with what the manifests say over it, so the waves not reached yet are known too;
//! - where each step of the operation is (`syncResult.resources`): applied and waiting for its
//!   health (`hookPhase: Running`), healthy (`Succeeded`), failed;
//! - its hooks: those the sync started, in their wave while their Job is there (Argo CD forgets
//!   a hook's wave once the Job is deleted: it is then placed by when the journal saw it
//!   start); the one Argo CD's message says it waits for before it lists it (`waiting for
//!   deletion of hook`: its Job of the last run being deleted before it runs again); for the
//!   waves not reached yet, those the last sync that went through ran;
//! - when each wave started and ended: when the journal saw it (the app was open then), else
//!   from Argo CD's own data whenever the dialog opens: the operation's `startedAt` and
//!   `finishedAt`, a step's own times when its result has them, the hook Jobs' `startTime` and
//!   `completionTime`, and when the resource tree's objects were created during the sync; a
//!   time worked out (from when an object was created, or from the waves around) is marked
//!   approximate.
//!
//! Worked out once per read of the dashboard, off the UI thread. It reads nothing itself.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use super::dashboard::{ResKey, res_key, step_key};
use super::diagnosis::Res;
use super::journal::{OpTimes, Seen, Step};
use super::steps::State;
use super::sync_phases::{Outcome, waiting};
use crate::json::{arr_at as arr, nonempty_at as s, time_at as time};

/// How long after a sync's start the journal may first see it and still have seen it start:
/// the app reads a running sync every few seconds, a hub's list less often.
const SEEN_FROM_START: i64 = 60;

/// The workloads whose rollout a wave waits for.
pub const WORKLOAD_KINDS: [&str; 4] = ["Deployment", "StatefulSet", "DaemonSet", "Rollout"];

/// A sync phase, in the order they run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    PreSync,
    Sync,
    PostSync,
    /// Hooks run only when the sync failed.
    SyncFail,
}

impl Stage {
    pub fn title(self) -> &'static str {
        match self {
            Self::PreSync => "PreSync",
            Self::Sync => "Sync",
            Self::PostSync => "PostSync",
            Self::SyncFail => "SyncFail",
        }
    }

    /// The phase a step runs in: a hook's, as Argo CD says it; a resource's is Sync.
    fn of(st: &Step) -> Self {
        if !st.is_hook() {
            return Self::Sync;
        }
        match st.phase() {
            "PreSync" => Self::PreSync,
            "PostSync" => Self::PostSync,
            "SyncFail" => Self::SyncFail,
            _ => Self::Sync,
        }
    }
}

/// Where a wave is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaveState {
    /// Healthy (its hooks completed): the next one started.
    Done,
    /// Applied: Argo CD waits for it to be healthy.
    Running,
    /// Something in it failed, or the sync stopped in it.
    Failed,
    /// The sync runs and hasn't reached it yet.
    ToCome,
    /// The sync ended before it.
    NotRun,
}

impl WaveState {
    /// Not reached.
    pub fn idle(self) -> bool {
        matches!(self, Self::ToCome | Self::NotRun)
    }
}

/// What Argo CD waits for of a hook its result doesn't list yet, as its message says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookWait {
    /// Its Job of an earlier run being deleted before Argo CD creates it again (`waiting for
    /// deletion of hook`: the `BeforeHookCreation` policy). Argo CD lists a hook only once it
    /// created it.
    Deletion,
    /// Its Job running (`waiting for completion of hook`).
    Completion,
}

/// When something ran, in seconds from the sync's start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// Worked out (from when an object was created, or from the waves around it), not said.
    pub approx: bool,
}

/// When a hook's Job ran, as its live state says (`status.startTime`, `completionTime`, or when
/// it failed), in seconds since the epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobTimes {
    pub start: Option<i64>,
    pub end: Option<i64>,
}

impl JobTimes {
    /// The times of the Job `job` (its manifest, live).
    pub fn of(job: &Value) -> Self {
        let failed = arr(job, "/status/conditions")
            .iter()
            .find(|c| s(c, "/type") == Some("Failed") && s(c, "/status") == Some("True"))
            .and_then(|c| time(c, "/lastTransitionTime"));
        Self {
            start: time(job, "/status/startTime").map(jiff::Timestamp::as_second),
            end: time(job, "/status/completionTime").or(failed).map(jiff::Timestamp::as_second),
        }
    }

    /// It ended: its times won't change.
    pub fn ended(&self) -> bool {
        self.end.is_some()
    }
}

/// A resource or a hook of a wave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub res: Res,
    pub hook: bool,
    /// Its step in this sync; None while it isn't applied (or this sync doesn't apply it).
    pub step: Option<Step>,
    /// A hook the last sync that went through ran, which this one hasn't started.
    pub past: bool,
    /// A hook Argo CD's message says it waits for, which its result doesn't list yet.
    pub wait: Option<HookWait>,
    /// When it ran, from Argo CD's own data (not the journal's).
    pub clock: Clock,
}

impl Member {
    fn new(res: Res, hook: bool, step: Option<Step>, past: bool) -> Self {
        Self { res, hook, step, past, wait: None, clock: Clock::default() }
    }

    pub fn state(&self) -> State {
        if self.wait.is_some() {
            return State::Running;
        }
        self.step.as_ref().map_or(State::Other, State::of)
    }

    /// This sync reached it: applied, or a hook Argo CD waits for.
    pub fn reached(&self) -> bool {
        self.step.is_some() || self.wait.is_some()
    }

    /// Applied, and Argo CD waits for it to be healthy (or to complete, or to be deleted).
    pub fn waiting(&self) -> bool {
        self.reached() && matches!(self.state(), State::Running | State::Waiting)
    }

    pub fn failed(&self) -> bool {
        self.step.is_some() && self.state() == State::Failed
    }

    /// A workload whose rollout the wave waits for.
    pub fn is_workload(&self) -> bool {
        !self.hook && WORKLOAD_KINDS.contains(&self.res.kind.as_str())
    }
}

/// One wave of a sync phase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wave {
    pub stage: Stage,
    /// Its number; None for hooks whose wave isn't known (their Job is gone).
    pub number: Option<i64>,
    /// `wave -85`, `PreSync`, `Sync hooks`: as the card and the dialog name it.
    pub name: String,
    pub state: WaveState,
    /// Its hooks first, then its resources, each by kind and name.
    pub members: Vec<Member>,
    /// When it started and ended, in seconds from the sync's start: when the journal saw it
    /// start, else from Argo CD's data; a wave running has no end yet.
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// Its start or its end is worked out, not said (`~`).
    pub approx: bool,
}

impl Wave {
    fn new(stage: Stage, number: Option<i64>, members: Vec<Member>) -> Self {
        Self {
            stage,
            number,
            name: String::new(),
            state: WaveState::ToCome,
            members,
            start: None,
            end: None,
            approx: false,
        }
    }

    /// `-85`, `0`, `+10`; empty when not known.
    pub fn number_text(&self) -> String {
        match self.number {
            Some(n) if n > 0 => format!("+{n}"),
            Some(n) => n.to_string(),
            None => String::new(),
        }
    }

    pub fn hooks(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|m| m.hook)
    }

    pub fn resources(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|m| !m.hook)
    }

    /// Its members applied and not healthy yet.
    pub fn waiting(&self) -> usize {
        self.members.iter().filter(|m| m.waiting()).count()
    }

    /// Hooks only: the card marks it round.
    pub fn hooks_only(&self) -> bool {
        self.members.iter().all(|m| m.hook)
    }

    /// Only hooks of the last sync that this one hasn't started: shown dashed.
    pub fn past_only(&self) -> bool {
        self.members.iter().all(|m| m.past)
    }

    /// How long it took, or has taken so far when the sync is `elapsed` seconds in.
    pub fn took(&self, elapsed: i64) -> Option<i64> {
        let start = self.start?;
        let end = match self.state {
            WaveState::Running => elapsed,
            _ => self.end?,
        };
        Some((end - start).max(0))
    }

    /// Its resources by kind, the most first: `[("Deployment", 57), ("ConfigMap", 34)]`.
    pub fn kinds(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        for m in self.resources() {
            match out.iter_mut().find(|(k, _)| *k == m.res.kind) {
                Some((_, n)) => *n += 1,
                None => out.push((m.res.kind.clone(), 1)),
            }
        }
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }
}

/// `34 CronJobs`, `1 Ingress`, `3 Policies`; a kind in lower case (a CRD's `postgresql`) as it is.
pub fn kind_count(kind: &str, n: usize) -> String {
    format!("{n} {}", kind_plural(kind, n))
}

/// A kind's plural: `CronJobs`, `Ingresses`, `NetworkPolicies`, `postgresql`.
pub fn kind_plural(kind: &str, n: usize) -> String {
    if n == 1 || kind.chars().all(|c| !c.is_uppercase()) {
        return kind.to_string();
    }
    if kind.ends_with('s') || kind.ends_with('x') {
        return format!("{kind}es");
    }
    if let Some(stem) = kind.strip_suffix('y')
        && !stem.ends_with(['a', 'e', 'i', 'o', 'u'])
    {
        return format!("{stem}ies");
    }
    format!("{kind}s")
}

/// The waves of a sync.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncWaves {
    pub outcome: Outcome,
    /// In the order Argo CD runs them.
    pub waves: Vec<Wave>,
    /// The wave running now, or the one the sync stopped in.
    pub current: Option<usize>,
    /// The journal saw the sync from its start: each wave it ran has its time.
    pub seen_from_start: bool,
}

impl SyncWaves {
    pub fn current(&self) -> Option<&Wave> {
        self.waves.get(self.current?)
    }

    /// Some wave has its time.
    pub fn timed(&self) -> bool {
        self.waves.iter().any(|w| w.start.is_some())
    }

    /// Some wave's time is worked out, not said.
    pub fn approx(&self) -> bool {
        self.waves.iter().any(|w| w.approx)
    }

    /// The waves of `stage`, with their index.
    pub fn of_stage(&self, stage: Stage) -> impl Iterator<Item = (usize, &Wave)> {
        self.waves.iter().enumerate().filter(move |(_, w)| w.stage == stage)
    }

    /// Where the current wave is among those of its phase: `(15, 16)` for the 15th of 16.
    pub fn place(&self) -> Option<(usize, usize)> {
        let c = self.current()?;
        let all: Vec<usize> = self.of_stage(c.stage).map(|(i, _)| i).collect();
        Some((all.iter().position(|i| Some(*i) == self.current)? + 1, all.len()))
    }

    /// The resources the waves done and the current one applied.
    pub fn applied(&self) -> usize {
        self.waves.iter().filter(|w| !w.state.idle()).flat_map(Wave::resources).filter(|m| m.step.is_some()).count()
    }

    /// The waves not reached, in their order.
    pub fn idle(&self) -> impl Iterator<Item = &Wave> {
        self.waves.iter().filter(|w| w.state.idle() && w.stage != Stage::SyncFail)
    }
}

/// What Argo CD says, besides the Application, of when a sync's steps ran: its resource tree
/// (when each object was created) and the hook Jobs' live times, by group, kind, namespace
/// and name.
#[derive(Clone, Copy, Debug, Default)]
pub struct Live<'a> {
    pub tree: Option<&'a Value>,
    pub jobs: Option<&'a HashMap<ResKey, JobTimes>>,
}

/// The waves of the last operation of `app`, from its steps (`syncResult.resources`, as the
/// dashboard keeps them), the wave of each resource (`views::all_waves`: by group, kind,
/// namespace and name), what the journal saw of it, and what Argo CD says of its times
/// (`live`). None when it has never synced.
pub fn of(
    app: &Value,
    steps: &[Step],
    waves: &HashMap<ResKey, i64>,
    journal: Option<&OpTimes>,
    live: Live,
) -> Option<SyncWaves> {
    let op = app.pointer("/status/operationState")?;
    let outcome = Outcome::of(s(op, "/phase")?);
    let started = time(op, "/startedAt").map(jiff::Timestamp::as_second);
    let finished = time(op, "/finishedAt").map(jiff::Timestamp::as_second);
    let mut known: BTreeMap<(Stage, i64), Vec<Member>> = BTreeMap::new();
    let mut unknown: Vec<(Stage, Member)> = Vec::new();
    let mut listed: HashSet<ResKey> = HashSet::new();
    for st in steps {
        let k = step_key(st);
        let m = Member::new(res_of_step(st), st.is_hook(), Some(st.clone()), false);
        let stage = Stage::of(st);
        match waves.get(&k) {
            Some(n) => known.entry((stage, *n)).or_default().push(m),
            None if m.hook => unknown.push((stage, m)),
            // A resource pruned since: wave 0, as the Sync status view puts it.
            None => known.entry((stage, 0)).or_default().push(m),
        }
        listed.insert(k);
    }
    // The hook Argo CD's message says it waits for, before its result lists it.
    let mut waited = None;
    if outcome != Outcome::Succeeded
        && let Some((stage, m)) = waited_hook(app, op, steps, journal, live.tree)
    {
        let k = (m.res.group.clone(), m.res.kind.clone(), m.res.namespace.clone(), m.res.name.clone());
        match waves.get(&k) {
            Some(n) => known.entry((stage, *n)).or_default().push(m),
            None => waited = Some((stage, m)),
        }
        listed.insert(k);
    }
    // The resources this sync hasn't applied (yet): the waves to come.
    for r in arr(app, "/status/resources") {
        if r["hook"] == true || r["requiresPruning"] == true {
            continue;
        }
        let Some(res) = Res::of(r) else { continue };
        if !listed.insert(res_key(r)) {
            continue;
        }
        let n = r.get("syncWave").and_then(Value::as_i64).unwrap_or(0);
        known.entry((Stage::Sync, n)).or_default().push(Member::new(res, false, None, false));
    }
    // The hooks of the last sync that went through which this one hasn't started.
    for h in journal.map_or(&[][..], |j| j.past_hooks.as_slice()) {
        let stage = Stage::of(h);
        if stage == Stage::SyncFail || !listed.insert(step_key(h)) {
            continue;
        }
        let m = Member::new(res_of_step(h), true, None, true);
        match waves.get(&step_key(h)) {
            Some(n) => known.entry((stage, *n)).or_default().push(m),
            None => unknown.push((stage, m)),
        }
    }
    let from_start = journal.zip(started).is_some_and(|(j, s)| j.first_seen - s <= SEEN_FROM_START);
    let mut list: Vec<Wave> = known.into_iter().map(|((stage, n), m)| Wave::new(stage, Some(n), m)).collect();
    place(&mut list, unknown, journal, from_start);
    if let Some((stage, m)) = waited {
        place_waited(&mut list, stage, m);
    }
    let current = states(&mut list, outcome);
    for w in &mut list {
        w.members.sort_by(|a, b| (!a.hook, &a.res.kind, &a.res.name).cmp(&(!b.hook, &b.res.kind, &b.res.name)));
    }
    name(&mut list);
    if let (Some(j), Some(t0)) = (journal, started) {
        for w in &mut list {
            times(w, j, t0, from_start, outcome, finished);
        }
    }
    if let Some(t0) = started {
        let clocks = clocks(op, t0, live);
        argo_times(&mut list, &clocks, t0, outcome, finished);
    }
    Some(SyncWaves { outcome, waves: list, current, seen_from_start: from_start })
}

/// The hook Argo CD's message says it waits for (`waiting for deletion of hook
/// batch/Job/migrate`), when its result doesn't list it yet, with the phase it runs in: the
/// last sync's when it ran it, else where this one got to (`PreSync` when nothing ran yet).
fn waited_hook(
    app: &Value,
    op: &Value,
    steps: &[Step],
    journal: Option<&OpTimes>,
    tree: Option<&Value>,
) -> Option<(Stage, Member)> {
    let w = waiting(s(op, "/message")?)?;
    let wait = match w.what.as_str() {
        "deletion of hook" => HookWait::Deletion,
        "completion of hook" => HookWait::Completion,
        _ => return None,
    };
    let same = |group: &str, kind: &str, name: &str| group == w.res.group && kind == w.res.kind && name == w.res.name;
    if steps.iter().any(|st| st.is_hook() && same(&st.group, &st.kind, &st.name)) {
        return None;
    }
    let past = journal.and_then(|j| j.past_hooks.iter().find(|h| same(&h.group, &h.kind, &h.name)));
    let stage = past
        .map(Stage::of)
        .filter(|st| *st != Stage::SyncFail)
        .or_else(|| steps.iter().map(Stage::of).filter(|st| *st != Stage::SyncFail).max())
        .unwrap_or(Stage::PreSync);
    // Its namespace, which the message doesn't say: the last run's, its entry's in the
    // Application's status, its Job's in the tree, else where the Application deploys.
    let in_tree = tree
        .into_iter()
        .flat_map(|t| arr(t, "/nodes"))
        .find(|n| same(s(n, "/group").unwrap_or(""), s(n, "/kind").unwrap_or(""), s(n, "/name").unwrap_or("")));
    let in_status = arr(app, "/status/resources")
        .iter()
        .find(|r| same(s(r, "/group").unwrap_or(""), s(r, "/kind").unwrap_or(""), s(r, "/name").unwrap_or("")));
    let namespace = past
        .map(|h| h.namespace.clone())
        .or_else(|| in_status.and_then(|r| s(r, "/namespace")).map(String::from))
        .or_else(|| in_tree.and_then(|n| s(n, "/namespace")).map(String::from))
        .or_else(|| s(app, "/spec/destination/namespace").map(String::from))
        .unwrap_or_default();
    let res = Res { namespace, ..w.res };
    Some((stage, Member { wait: Some(wait), ..Member::new(res, true, None, false) }))
}

/// When each object of the sync ran, as Argo CD says, in seconds since the epoch: a step's own
/// times when its result has them, its hook Job's live times, else when the tree saw it (or a
/// ReplicaSet of it) created since the sync started, approximate.
fn clocks(op: &Value, t0: i64, live: Live) -> HashMap<ResKey, Clock> {
    let mut out: HashMap<ResKey, Clock> = HashMap::new();
    if let Some(tree) = live.tree {
        let nodes = arr(tree, "/nodes");
        for n in nodes {
            let Some(created) = time(n, "/createdAt").map(jiff::Timestamp::as_second).filter(|c| *c >= t0) else {
                continue;
            };
            // The object itself, or the workload a new ReplicaSet rolls out.
            let mut keys = vec![res_key(n)];
            if s(n, "/kind") == Some("ReplicaSet") {
                keys.extend(
                    arr(n, "/parentRefs")
                        .iter()
                        .filter(|p| matches!(s(p, "/kind"), Some("Deployment" | "Rollout")))
                        .map(res_key),
                );
            }
            for k in keys {
                let c = out.entry(k).or_insert(Clock { approx: true, ..Clock::default() });
                c.start = Some(c.start.map_or(created, |s| s.min(created)));
            }
        }
    }
    for (k, j) in live.jobs.into_iter().flatten() {
        let c = out.entry(k.clone()).or_default();
        if let Some(st) = j.start.filter(|st| *st >= t0) {
            *c = Clock { start: Some(st), end: j.end, approx: false };
        }
    }
    for r in arr(op, "/syncResult/resources") {
        let at = |p: &str| time(r, p).map(jiff::Timestamp::as_second).filter(|t| *t >= t0);
        if let Some(st) = at("/startedAt") {
            out.insert(res_key(r), Clock { start: Some(st), end: at("/finishedAt"), approx: false });
        }
    }
    out
}

/// Give each wave reached without a time from the journal one from Argo CD's data (`clocks`):
/// its members' times; the first wave starts with the sync; a wave without a time of its own
/// starts when the one before it ended and ends when the next one started, approximate; the
/// last ends with the sync. Starts never go back from one wave to the next.
fn argo_times(list: &mut [Wave], clocks: &HashMap<ResKey, Clock>, t0: i64, outcome: Outcome, finished: Option<i64>) {
    let rel = |t: i64| (t - t0).max(0);
    let finished = finished.map(rel);
    for w in list.iter_mut() {
        for m in &mut w.members {
            let k = (m.res.group.clone(), m.res.kind.clone(), m.res.namespace.clone(), m.res.name.clone());
            if let Some(c) = clocks.get(&k).filter(|_| m.reached()) {
                m.clock = Clock { start: c.start.map(rel), end: c.end.map(rel), approx: c.approx };
            }
        }
        if w.state.idle() {
            continue;
        }
        let reached: Vec<&Member> = w.members.iter().filter(|m| m.reached()).collect();
        if w.start.is_none() {
            let exact = reached.iter().filter(|m| !m.clock.approx).filter_map(|m| m.clock.start).min();
            let about = reached.iter().filter(|m| m.clock.approx).filter_map(|m| m.clock.start).min();
            w.start = exact.or(about);
            w.approx |= exact.is_none() && about.is_some();
            if w.state != WaveState::Running && w.end.is_none() {
                let ends: Option<Vec<i64>> = reached.iter().map(|m| m.clock.end.filter(|_| !m.clock.approx)).collect();
                w.end = ends.and_then(|e| e.into_iter().max());
            }
        }
        if w.state == WaveState::Failed && outcome == Outcome::Failed && w.end.is_none() {
            w.end = finished;
        }
    }
    let order: Vec<usize> =
        (0..list.len()).filter(|&i| !list[i].state.idle() && list[i].stage != Stage::SyncFail).collect();
    // The sync starts with its first wave: Argo CD's own time.
    if let Some(&first) = order.first() {
        list[first].start = Some(0);
    }
    for _ in 0..2 {
        // The latest start so far: none goes back from it.
        let mut floor = 0;
        for (k, &i) in order.iter().enumerate() {
            let prev_end = k.checked_sub(1).and_then(|p| list[order[p]].end);
            let next = order.get(k + 1).and_then(|&n| list[n].start);
            let w = &mut list[i];
            if w.start.is_none()
                && let Some(e) = prev_end
            {
                w.start = Some(e);
                w.approx = true;
            }
            if let Some(s) = w.start {
                if s < floor {
                    w.start = Some(floor);
                    w.approx = true;
                }
                floor = floor.max(s);
            }
            if w.end.is_none() && w.state == WaveState::Done {
                match next {
                    Some(n) => {
                        w.end = Some(n);
                        w.approx = true;
                    }
                    None if outcome == Outcome::Succeeded => w.end = finished,
                    None => {}
                }
            }
            if let (Some(s), Some(e)) = (w.start, w.end)
                && e < s
            {
                w.end = Some(s);
            }
        }
    }
}

/// When the journal first saw `m` applied.
fn first_seen(m: &Member, journal: Option<&OpTimes>) -> Option<i64> {
    Some(journal?.of_step(m.step.as_ref()?)?.first)
}

/// When the journal first saw something of `w` applied.
fn wave_first(w: &Wave, journal: Option<&OpTimes>) -> Option<i64> {
    w.members.iter().filter_map(|m| first_seen(m, journal)).min()
}

/// Put the hooks whose wave isn't known in `list`: with the wave of their phase the journal saw
/// start with them, else in a wave of their own after the last one seen starting before them;
/// when the journal can't tell (it didn't see them start), at their phase's start.
fn place(list: &mut Vec<Wave>, unknown: Vec<(Stage, Member)>, journal: Option<&OpTimes>, from_start: bool) {
    for (stage, m) in unknown {
        let first = first_seen(&m, journal).filter(|f| from_start || journal.is_some_and(|j| *f > j.first_seen));
        let spot = first.and_then(|f| {
            let i = list.iter().rposition(|w| w.stage == stage && wave_first(w, journal).is_some_and(|wf| wf <= f))?;
            Some((i, wave_first(&list[i], journal) == Some(f)))
        });
        match spot {
            Some((i, true)) => list[i].members.push(m),
            Some((i, false)) => list.insert(i + 1, Wave::new(stage, None, vec![m])),
            None => {
                let at = list.iter().position(|w| w.stage >= stage).unwrap_or(list.len());
                if list.get(at).is_some_and(|w| w.stage == stage && w.number.is_none()) {
                    list[at].members.push(m);
                } else {
                    list.insert(at, Wave::new(stage, None, vec![m]));
                }
            }
        }
    }
}

/// Put the hook Argo CD waits for, whose wave isn't known, where the sync is: in a wave of its
/// own after the last one of its phase reached (Argo CD deletes and creates a wave's hooks
/// before it applies the rest of it), else at its phase's start.
fn place_waited(list: &mut Vec<Wave>, stage: Stage, m: Member) {
    let last = list.iter().rposition(|w| w.stage == stage && w.members.iter().any(Member::reached));
    let at = last.map_or_else(|| list.iter().position(|w| w.stage >= stage).unwrap_or(list.len()), |i| i + 1);
    match list.get_mut(at) {
        Some(w) if last.is_none() && w.stage == stage && w.number.is_none() => w.members.push(m),
        _ => list.insert(at, Wave::new(stage, None, vec![m])),
    }
}

/// Each wave's state, by where the sync is: the waves before the one it runs (or stopped) in
/// are done, those after are to come (or not run). The hooks of the last sync left in a wave
/// reached go (they didn't run again), with the waves they leave empty. Returns the current wave.
fn states(list: &mut Vec<Wave>, outcome: Outcome) -> Option<usize> {
    let reached = |w: &Wave| w.stage != Stage::SyncFail && w.members.iter().any(Member::reached);
    let failed = |w: &Wave| w.members.iter().any(Member::failed);
    let last = list.iter().rposition(reached);
    let current = match outcome {
        Outcome::Succeeded => None,
        Outcome::Syncing => last,
        Outcome::Failed => list.iter().position(|w| w.stage != Stage::SyncFail && failed(w)).or(last),
    };
    for (i, w) in list.iter_mut().enumerate() {
        w.state = if w.stage == Stage::SyncFail {
            if failed(w) {
                WaveState::Failed
            } else if w.waiting() > 0 && outcome == Outcome::Syncing {
                WaveState::Running
            } else {
                WaveState::Done
            }
        } else {
            match (outcome, current) {
                (Outcome::Succeeded, _) => WaveState::Done,
                (_, Some(c)) if i < c && failed(w) => WaveState::Failed,
                (_, Some(c)) if i < c => WaveState::Done,
                (Outcome::Syncing, Some(c)) if i == c && !failed(w) => WaveState::Running,
                (_, Some(c)) if i == c => WaveState::Failed,
                (Outcome::Syncing, _) => WaveState::ToCome,
                (Outcome::Failed, _) => WaveState::NotRun,
            }
        };
    }
    // The hooks of the last sync only stand for the waves not reached.
    let mut removed_before = 0;
    let mut i = 0;
    list.retain_mut(|w| {
        if !w.state.idle() {
            w.members.retain(|m| !m.past);
        }
        let keep = !w.members.is_empty();
        if !keep && current.is_some_and(|c| i < c) {
            removed_before += 1;
        }
        i += 1;
        keep
    });
    current.map(|c| c - removed_before)
}

/// Name each wave: `wave -85` in Sync; a phase with one wave by the phase alone (`PreSync`).
fn name(list: &mut [Wave]) {
    let alone = |list: &[Wave], stage: Stage| list.iter().filter(|w| w.stage == stage).count() == 1;
    let names: Vec<String> = list
        .iter()
        .map(|w| match (w.stage, w.number) {
            (Stage::Sync, Some(_)) => format!("wave {}", w.number_text()),
            (st, _) if alone(list, st) => st.title().to_string(),
            (st, Some(_)) => format!("{} wave {}", st.title(), w.number_text()),
            (st, None) => format!("{} hooks", st.title()),
        })
        .collect();
    for (w, n) in list.iter_mut().zip(names) {
        w.name = n;
    }
}

/// When `w` started and ended, from when the journal saw its steps, in seconds from the sync's
/// start `t0`: only when the journal saw it start (it saw the sync from its start, or the wave
/// started after it first saw the sync). It ended when its last step became healthy, or when
/// the sync stopped in it.
fn times(w: &mut Wave, j: &OpTimes, t0: i64, from_start: bool, outcome: Outcome, finished: Option<i64>) {
    let seen: Vec<Seen> = w.members.iter().filter_map(|m| j.of_step(m.step.as_ref()?)).collect();
    let Some(first) = seen.iter().map(|s| s.first).min() else { return };
    if !from_start && first <= j.first_seen {
        return;
    }
    w.start = Some((first - t0).max(0));
    w.end = match (w.state, outcome) {
        (WaveState::Running, _) => None,
        (WaveState::Failed, Outcome::Failed) => finished.map(|f| (f - t0).max(first - t0)),
        _ => seen.iter().map(|s| s.settled).max().map(|e| (e - t0).max(first - t0)),
    };
}

fn res_of_step(st: &Step) -> Res {
    Res {
        group: st.group.clone(),
        kind: st.kind.clone(),
        namespace: st.namespace.clone(),
        name: st.name.clone(),
        version: String::new(),
    }
}

#[cfg(test)]
mod tests;
