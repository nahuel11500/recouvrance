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
//!   start); for the waves not reached yet, those the last sync that went through ran;
//! - when each wave started and ended, when the journal saw it (the app was open then).
//!
//! Worked out once per read of the dashboard, off the UI thread. It reads nothing itself.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use super::diagnosis::Res;
use super::journal::{OpTimes, Seen, Step};
use super::steps::State;
use super::sync_phases::Outcome;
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

/// A resource or a hook of a wave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub res: Res,
    pub hook: bool,
    /// Its step in this sync; None while it isn't applied (or this sync doesn't apply it).
    pub step: Option<Step>,
    /// A hook the last sync that went through ran, which this one hasn't started.
    pub past: bool,
}

impl Member {
    pub fn state(&self) -> State {
        self.step.as_ref().map_or(State::Other, State::of)
    }

    /// Applied, and Argo CD waits for it to be healthy (or to complete).
    pub fn waiting(&self) -> bool {
        self.step.is_some() && matches!(self.state(), State::Running | State::Waiting)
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
    /// When it started and ended, in seconds from the sync's start, when the journal saw it
    /// start; a wave running has no end yet.
    pub start: Option<i64>,
    pub end: Option<i64>,
}

impl Wave {
    fn new(stage: Stage, number: Option<i64>, members: Vec<Member>) -> Self {
        Self { stage, number, name: String::new(), state: WaveState::ToCome, members, start: None, end: None }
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

/// The waves of the last operation of `app`, from its steps (`syncResult.resources`, as the
/// dashboard keeps them), the wave of each resource (`views::all_waves`: by kind, namespace and
/// name), and what the journal saw of it. None when it has never synced.
pub fn of(
    app: &Value,
    steps: &[Step],
    waves: &HashMap<(String, String, String), i64>,
    journal: Option<&OpTimes>,
) -> Option<SyncWaves> {
    let op = app.pointer("/status/operationState")?;
    let outcome = Outcome::of(s(op, "/phase")?);
    let started = time(op, "/startedAt").map(jiff::Timestamp::as_second);
    let finished = time(op, "/finishedAt").map(jiff::Timestamp::as_second);
    let key = |kind: &str, ns: &str, name: &str| (kind.to_string(), ns.to_string(), name.to_string());
    let mut known: BTreeMap<(Stage, i64), Vec<Member>> = BTreeMap::new();
    let mut unknown: Vec<(Stage, Member)> = Vec::new();
    let mut listed: HashSet<(String, String, String)> = HashSet::new();
    for st in steps {
        let k = key(&st.kind, &st.namespace, &st.name);
        let m = Member { res: res_of_step(st), hook: st.is_hook(), step: Some(st.clone()), past: false };
        let stage = Stage::of(st);
        match waves.get(&k) {
            Some(n) => known.entry((stage, *n)).or_default().push(m),
            None if m.hook => unknown.push((stage, m)),
            // A resource pruned since: wave 0, as the Sync status view puts it.
            None => known.entry((stage, 0)).or_default().push(m),
        }
        listed.insert(k);
    }
    // The resources this sync hasn't applied (yet): the waves to come.
    for r in arr(app, "/status/resources") {
        if r["hook"] == true || r["requiresPruning"] == true {
            continue;
        }
        let Some(res) = Res::of(r) else { continue };
        if !listed.insert(key(&res.kind, &res.namespace, &res.name)) {
            continue;
        }
        let n = r.get("syncWave").and_then(Value::as_i64).unwrap_or(0);
        known.entry((Stage::Sync, n)).or_default().push(Member { res, hook: false, step: None, past: false });
    }
    // The hooks of the last sync that went through which this one hasn't started.
    for h in journal.map_or(&[][..], |j| j.past_hooks.as_slice()) {
        let stage = Stage::of(h);
        if stage == Stage::SyncFail || !listed.insert(key(&h.kind, &h.namespace, &h.name)) {
            continue;
        }
        let m = Member { res: res_of_step(h), hook: true, step: None, past: true };
        match waves.get(&key(&h.kind, &h.namespace, &h.name)) {
            Some(n) => known.entry((stage, *n)).or_default().push(m),
            None => unknown.push((stage, m)),
        }
    }
    let from_start = journal.zip(started).is_some_and(|(j, s)| j.first_seen - s <= SEEN_FROM_START);
    let mut list: Vec<Wave> = known.into_iter().map(|((stage, n), m)| Wave::new(stage, Some(n), m)).collect();
    place(&mut list, unknown, journal, from_start);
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
    Some(SyncWaves { outcome, waves: list, current, seen_from_start: from_start })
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

/// Each wave's state, by where the sync is: the waves before the one it runs (or stopped) in
/// are done, those after are to come (or not run). The hooks of the last sync left in a wave
/// reached go (they didn't run again), with the waves they leave empty. Returns the current wave.
fn states(list: &mut Vec<Wave>, outcome: Outcome) -> Option<usize> {
    let reached = |w: &Wave| w.stage != Stage::SyncFail && w.members.iter().any(|m| m.step.is_some());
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
