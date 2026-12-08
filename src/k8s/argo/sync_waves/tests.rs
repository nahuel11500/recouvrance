use jiff::Timestamp;
use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;
use crate::k8s::argo::dashboard::all_waves;

const T0: &str = "2026-01-10T12:00:00Z";

fn t0() -> i64 {
    T0.parse::<Timestamp>().unwrap().as_second()
}

fn app(phase: &str, status: Value, steps: Value) -> Value {
    let finished = if phase == "Running" { Value::Null } else { json!("2026-01-10T12:15:00Z") };
    json!({
        "status": {
            "resources": status,
            "operationState": {
                "phase": phase, "message": "", "startedAt": T0, "finishedAt": finished,
                "syncResult": {"resources": steps},
            },
        },
    })
}

/// An entry of `status.resources`: its wave when said.
fn live(kind: &str, name: &str, wave: Option<i64>) -> Value {
    let mut r = json!({"kind": kind, "namespace": "shop", "name": name});
    if let Some(w) = wave {
        r["syncWave"] = json!(w);
    }
    r
}

fn live_hook(name: &str, wave: i64) -> Value {
    json!({"group": "batch", "kind": "Job", "namespace": "shop", "name": name, "syncWave": wave, "hook": true})
}

/// A resource's step: `Running` while Argo CD waits for its health, `Succeeded` once healthy.
fn step(kind: &str, name: &str, phase: &str) -> Value {
    json!({"kind": kind, "namespace": "shop", "name": name, "status": "Synced", "syncPhase": "Sync", "hookPhase": phase})
}

fn hook(name: &str, sync_phase: &str, phase: &str) -> Value {
    json!({"group": "batch", "kind": "Job", "namespace": "shop", "name": name, "hookType": sync_phase,
        "syncPhase": sync_phase, "hookPhase": phase, "status": "Synced"})
}

fn steps_of(app: &Value) -> Vec<Step> {
    app.pointer("/status/operationState/syncResult/resources")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |r| r.iter().map(Step::of).collect())
}

fn waves_of(app: &Value, journal: Option<&OpTimes>) -> SyncWaves {
    of(app, &steps_of(app), &all_waves(app, None), journal, Live::default()).unwrap()
}

fn waves_live(app: &Value, journal: Option<&OpTimes>, tree: &Value, jobs: &HashMap<ResKey, JobTimes>) -> SyncWaves {
    of(app, &steps_of(app), &all_waves(app, None), journal, Live { tree: Some(tree), jobs: Some(jobs) }).unwrap()
}

/// `T0` and `secs` after it, as Argo CD writes a time.
fn at(secs: i64) -> String {
    Timestamp::from_second(t0() + secs).unwrap().to_string()
}

fn job_key(name: &str) -> ResKey {
    ("batch".into(), "Job".into(), "shop".into(), name.into())
}

/// The status of a small track: a wave of hooks only, waves before and after 0.
fn status() -> Value {
    json!([
        live("NetworkPolicy", "np", Some(-120)),
        live("ExternalSecret", "es", Some(-109)),
        live_hook("refresh", -105),
        live("StatefulSet", "etcd", Some(-85)),
        live("Deployment", "web", Some(0)),
        live("Deployment", "worker", None),
        live("ConfigMap", "cfg", None),
        live("CronJob", "daily", Some(10)),
    ])
}

fn summary(w: &SyncWaves) -> Vec<(String, WaveState)> {
    w.waves.iter().map(|x| (x.name.clone(), x.state)).collect()
}

fn named(list: &[(&str, WaveState)]) -> Vec<(String, WaveState)> {
    list.iter().map(|(n, s)| (n.to_string(), *s)).collect()
}

/// A sync running in wave 0: the waves before are done, those after to come, wave +10 known
/// from the status before Argo CD applies it; the hooks of the last sync stand for `PostSync`,
/// which hasn't started; a hook whose Job is gone is in its phase.
#[test]
fn a_sync_running_is_in_one_wave() {
    let a = app(
        "Running",
        status(),
        json!([
            hook("release-info", "PreSync", "Succeeded"),
            step("NetworkPolicy", "np", "Succeeded"),
            step("ExternalSecret", "es", "Succeeded"),
            hook("refresh", "Sync", "Succeeded"),
            step("StatefulSet", "etcd", "Succeeded"),
            step("Deployment", "web", "Running"),
            step("Deployment", "worker", "Succeeded"),
            step("ConfigMap", "cfg", "Succeeded"),
        ]),
    );
    let past = steps_of(&app(
        "Succeeded",
        json!([]),
        json!([hook("release-info", "PreSync", "Succeeded"), hook("restore", "PostSync", "Succeeded")]),
    ));
    let journal = OpTimes::example(t0() + 2, &[], past);
    let w = waves_of(&a, Some(&journal));
    use WaveState::*;
    assert_eq!(
        summary(&w),
        named(&[
            ("PreSync", Done),
            ("wave -120", Done),
            ("wave -109", Done),
            ("wave -105", Done),
            ("wave -85", Done),
            ("wave 0", Running),
            ("wave +10", ToCome),
            ("PostSync", ToCome),
        ])
    );
    let cur = w.current().unwrap();
    assert_eq!((cur.name.as_str(), cur.waiting(), cur.members.len()), ("wave 0", 1, 3));
    assert_eq!(w.place(), Some((5, 6)), "the 5th of 6 Sync waves");
    assert!(w.waves[3].hooks_only());
    let post = w.waves.last().unwrap();
    assert!(post.past_only() && post.members[0].res.name == "restore");
    assert_eq!(w.applied(), 6, "the resources of the waves done and of wave 0");
    assert_eq!(w.idle().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["wave +10", "PostSync"]);
}

/// A sync stopped by a timeout stops in the wave it waited in: the waves after it didn't run
/// (the last sync's hooks stand for them), and its `SyncFail` hooks don't move where it stopped.
#[test]
fn a_sync_stopped_stops_in_a_wave() {
    let a = app(
        "Failed",
        status(),
        json!([
            step("NetworkPolicy", "np", "Succeeded"),
            step("ExternalSecret", "es", "Succeeded"),
            hook("refresh", "Sync", "Succeeded"),
            step("StatefulSet", "etcd", "Running"),
            hook("cleanup", "SyncFail", "Succeeded"),
        ]),
    );
    let past = steps_of(&app("Succeeded", json!([]), json!([hook("restore", "PostSync", "Succeeded")])));
    let w = waves_of(&a, Some(&OpTimes::example(t0(), &[], past)));
    use WaveState::*;
    assert_eq!(
        summary(&w),
        named(&[
            ("wave -120", Done),
            ("wave -109", Done),
            ("wave -105", Done),
            ("wave -85", Failed),
            ("wave 0", NotRun),
            ("wave +10", NotRun),
            ("PostSync", NotRun),
            ("SyncFail", Done),
        ])
    );
    assert_eq!(w.current().map(|c| c.name.as_str()), Some("wave -85"));
    assert_eq!(w.current().unwrap().waiting(), 1, "etcd never became healthy");
    // A resource that failed to apply: the sync stopped there, whatever ran after.
    let a = app(
        "Failed",
        status(),
        json!([step("NetworkPolicy", "np", "Succeeded"), {"kind": "ExternalSecret", "namespace": "shop",
            "name": "es", "status": "SyncFailed", "syncPhase": "Sync", "hookPhase": "Failed"}]),
    );
    let w = waves_of(&a, None);
    assert_eq!(w.current().map(|c| c.name.as_str()), Some("wave -109"));
    assert_eq!(w.current().unwrap().state, Failed);
    // Done: every wave went through, no hook of the last sync left.
    let a = app("Succeeded", json!([live("Deployment", "web", None)]), json!([step("Deployment", "web", "Succeeded")]));
    let past = steps_of(&app("Succeeded", json!([]), json!([hook("restore", "PostSync", "Succeeded")])));
    let w = waves_of(&a, Some(&OpTimes::example(t0(), &[], past)));
    assert_eq!(summary(&w), named(&[("wave 0", Done)]), "the hooks of the last sync gone with PostSync");
    assert_eq!(w.current, None);
}

/// Each wave's time comes from when the journal saw its steps: from its first step seen to the
/// last one healthy. A hook whose wave isn't known any more is placed by when it was seen:
/// with the wave that started with it, else in its own after the one before it.
#[test]
fn waves_take_their_time_from_the_journal() {
    let a = app(
        "Running",
        status(),
        json!([
            hook("release-info", "PreSync", "Succeeded"),
            step("NetworkPolicy", "np", "Succeeded"),
            hook("tag", "Sync", "Succeeded"),
            step("ExternalSecret", "es", "Succeeded"),
            hook("chartreuse", "Sync", "Succeeded"),
            step("StatefulSet", "etcd", "Running"),
        ]),
    );
    let steps = steps_of(&a);
    let at = |name: &str| steps.iter().find(|s| s.name == name).unwrap();
    let seen = |first: i64, settled: i64| Seen { first: t0() + first, settled: t0() + settled };
    let journal = OpTimes::example(
        t0() + 2,
        &[
            (at("release-info"), seen(2, 20)),
            (at("np"), seen(20, 26)),
            // Started with np: in its wave.
            (at("tag"), seen(20, 24)),
            (at("es"), seen(28, 31)),
            // Alone between es and etcd: a wave of its own.
            (at("chartreuse"), seen(33, 60)),
            (at("etcd"), seen(62, 62)),
        ],
        Vec::new(),
    );
    let w = waves_of(&a, Some(&journal));
    assert!(w.seen_from_start);
    let names: Vec<&str> = w.waves.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names[..6], ["PreSync", "wave -120", "wave -109", "Sync hooks", "wave -85", "wave 0"]);
    let time = |i: usize| (w.waves[i].start, w.waves[i].end);
    assert_eq!(time(0), (Some(0), Some(20)), "the first wave starts with the sync");
    assert_eq!(time(1), (Some(20), Some(26)));
    assert!(w.waves[1].members.iter().any(|m| m.res.name == "tag"));
    assert_eq!(time(3), (Some(33), Some(60)));
    assert_eq!(time(4), (Some(62), None), "running: no end yet");
    assert_eq!(w.waves[4].took(100), Some(38));
    assert_eq!(time(5), (None, None), "not reached: no time");
    // Opened during the sync: what was there when first seen has no time, nor a place by time.
    let opened = OpTimes::example(
        t0() + 200,
        &[
            (at("release-info"), seen(200, 200)),
            (at("np"), seen(200, 200)),
            (at("tag"), seen(200, 200)),
            (at("es"), seen(200, 200)),
            (at("chartreuse"), seen(200, 210)),
            (at("etcd"), seen(230, 230)),
        ],
        Vec::new(),
    );
    let w = waves_of(&a, Some(&opened));
    assert!(!w.seen_from_start);
    let names: Vec<&str> = w.waves.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names[..3], ["PreSync", "Sync hooks", "wave -120"], "the hooks it can't place: at their phase's start");
    let etcd = w.waves.iter().find(|x| x.name == "wave -85").unwrap();
    assert_eq!((etcd.start, w.waves[2].start), (Some(230), None));
}

/// Opened while Argo CD deletes the last run of a `PreSync` hook (`BeforeHookCreation`), before
/// its result lists anything: from the first frame, `PreSync` runs with that hook in it, since
/// the sync's start, and every Sync wave is to come. Once the hook runs again, it is its step.
#[test]
fn opened_mid_presync_while_a_hook_is_deleted() {
    let mut a = app("Running", status(), json!([]));
    a["spec"] = json!({"destination": {"namespace": "shop"}});
    a["status"]["operationState"]["message"] = json!("waiting for deletion of hook batch/Job/migrate");
    // The Job of the last run, being deleted: in the tree, created before this sync.
    let tree = json!({"nodes": [{"group": "batch", "kind": "Job", "namespace": "shop", "name": "migrate",
        "uid": "old", "createdAt": at(-3600)}]});
    let journal = OpTimes::example(t0() + 87, &[], Vec::new());
    let w = waves_live(&a, Some(&journal), &tree, &HashMap::new());
    use WaveState::*;
    let names = summary(&w);
    assert_eq!(names[0], ("PreSync".to_string(), Running));
    assert!(names[1..].iter().all(|(_, s)| *s == ToCome), "{names:?}");
    let pre = w.current().unwrap();
    assert_eq!(pre.name, "PreSync");
    let m = &pre.members[0];
    assert_eq!((m.res.name.as_str(), m.res.namespace.as_str(), m.wait), ("migrate", "shop", Some(HookWait::Deletion)));
    assert!(m.waiting() && m.hook && m.step.is_none());
    assert_eq!(pre.waiting(), 1);
    assert_eq!((pre.start, pre.end), (Some(0), None), "since the sync's start, Argo CD's time");
    assert_eq!(pre.took(87), Some(87));
    assert!(w.timed() && !w.approx());
    assert_eq!(m.clock, Clock::default(), "the last run's Job says nothing of this one");
    // The Sync dialog's phases say it too.
    let p = crate::k8s::argo::sync_phases::of(&a, &steps_of(&a), Some(&tree)).unwrap();
    let hooks: Vec<(&str, &str)> =
        p.phases.iter().flat_map(|x| x.hooks.iter()).map(|h| (h.res.name.as_str(), h.status.as_str())).collect();
    assert_eq!(hooks, [("migrate", "deleting its last run")]);
    // The hook runs again: listed, Running, in the same PreSync, which still started with the sync.
    let mut b = app("Running", status(), json!([hook("migrate", "PreSync", "Running")]));
    b["status"]["operationState"]["message"] = json!("waiting for completion of hook batch/Job/migrate");
    let tree = json!({"nodes": [{"group": "batch", "kind": "Job", "namespace": "shop", "name": "migrate",
        "uid": "new", "createdAt": at(106), "health": {"status": "Progressing"}}]});
    let steps = steps_of(&b);
    let journal =
        OpTimes::example(t0() + 87, &[(&steps[0], Seen { first: t0() + 106, settled: t0() + 106 })], Vec::new());
    let jobs = HashMap::from([(job_key("migrate"), JobTimes { start: Some(t0() + 107), end: None })]);
    let w = waves_live(&b, Some(&journal), &tree, &jobs);
    let pre = w.current().unwrap();
    assert_eq!((pre.name.as_str(), pre.state, pre.members.len()), ("PreSync", Running, 1));
    assert_eq!(pre.members[0].wait, None);
    assert_eq!(pre.start, Some(0));
    assert_eq!(pre.members[0].clock, Clock { start: Some(107), end: None, approx: false }, "the Job's own start");
    // A Sync hook of a known wave waited for: where the sync is, that wave.
    let mut c = app(
        "Running",
        status(),
        json!([step("NetworkPolicy", "np", "Succeeded"), step("ExternalSecret", "es", "Succeeded")]),
    );
    c["status"]["operationState"]["message"] = json!("waiting for deletion of hook batch/Job/refresh");
    let w = waves_of(&c, None);
    assert_eq!(w.current().map(|x| x.name.as_str()), Some("wave -105"));
    assert_eq!(w.current().unwrap().members[0].wait, Some(HookWait::Deletion));
    // The same hook listed already: no second copy.
    let mut d = app("Running", status(), json!([hook("migrate", "PreSync", "Running")]));
    d["status"]["operationState"]["message"] = json!("waiting for deletion of hook batch/Job/migrate");
    let w = waves_of(&d, None);
    assert_eq!(w.waves.iter().flat_map(|x| x.members.iter()).filter(|m| m.res.name == "migrate").count(), 1);
}

/// Opened mid-Sync with no journal: each wave reached has its time from Argo CD's data. A hook
/// Job's live times and a step's own times are said; an object created during the sync, and a
/// wave placed between the ones around it, are approximate. The last run's Job doesn't count.
#[test]
fn opened_mid_sync_times_come_from_argo_cd() {
    let mut a = app(
        "Running",
        status(),
        json!([
            hook("release-info", "PreSync", "Succeeded"),
            step("NetworkPolicy", "np", "Succeeded"),
            step("ExternalSecret", "es", "Succeeded"),
            hook("refresh", "Sync", "Succeeded"),
            step("StatefulSet", "etcd", "Running"),
        ]),
    );
    // A step whose result says when it ran.
    let es = &mut a["status"]["operationState"]["syncResult"]["resources"][2];
    es["startedAt"] = json!(at(44));
    es["finishedAt"] = json!(at(46));
    let tree = json!({"nodes": [
        {"kind": "NetworkPolicy", "namespace": "shop", "name": "np", "uid": "np", "createdAt": at(40)},
        {"kind": "StatefulSet", "namespace": "shop", "name": "etcd", "uid": "etcd", "createdAt": at(-86_400)},
        {"group": "batch", "kind": "Job", "namespace": "shop", "name": "refresh", "uid": "old", "createdAt": at(-600)},
    ]});
    let jobs = HashMap::from([
        (job_key("release-info"), JobTimes { start: Some(t0() + 3), end: Some(t0() + 35) }),
        (job_key("refresh"), JobTimes { start: Some(t0() + 50), end: Some(t0() + 70) }),
    ]);
    let w = waves_live(&a, None, &tree, &jobs);
    let times: Vec<(&str, Option<i64>, Option<i64>, bool)> =
        w.waves.iter().map(|x| (x.name.as_str(), x.start, x.end, x.approx)).collect();
    assert_eq!(
        times,
        [
            ("PreSync", Some(0), Some(35), false),
            ("wave -120", Some(40), Some(44), true),
            ("wave -109", Some(44), Some(46), false),
            ("wave -105", Some(50), Some(70), false),
            ("wave -85", Some(70), None, true),
            ("wave 0", None, None, false),
            ("wave +10", None, None, false),
        ]
    );
    assert_eq!(w.waves[4].took(100), Some(30));
    assert!(w.timed() && w.approx() && !w.seen_from_start);
    let release = &w.waves[0].members[0];
    assert_eq!(release.clock, Clock { start: Some(3), end: Some(35), approx: false });
    // Ended: the last wave ends with the sync.
    let mut done = a.clone();
    done["status"]["operationState"]["phase"] = json!("Succeeded");
    done["status"]["operationState"]["finishedAt"] = json!(at(15 * 60));
    done["status"]["operationState"]["syncResult"]["resources"][4]["hookPhase"] = json!("Succeeded");
    let w = waves_live(&done, None, &tree, &jobs);
    assert_eq!(w.waves.last().unwrap().end, Some(15 * 60), "finishedAt");
}

/// A hook Job's live times: when it started and completed, or when it failed.
#[test]
fn a_jobs_times_are_its_own() {
    let job = json!({"status": {"startTime": at(5), "completionTime": at(40)}});
    assert_eq!(JobTimes::of(&job), JobTimes { start: Some(t0() + 5), end: Some(t0() + 40) });
    let failed = json!({"status": {"startTime": at(5), "conditions": [
        {"type": "Complete", "status": "False", "lastTransitionTime": at(9)},
        {"type": "Failed", "status": "True", "lastTransitionTime": at(30)}]}});
    assert_eq!(JobTimes::of(&failed).end, Some(t0() + 30));
    let running = json!({"status": {"startTime": at(5), "conditions": [
        {"type": "Failed", "status": "False", "lastTransitionTime": at(9)}]}});
    assert!(!JobTimes::of(&running).ended());
    assert!(JobTimes::of(&failed).ended());
}

#[test]
fn kinds_say_their_plural() {
    let said: Vec<String> = [("CronJob", 34), ("Ingress", 2), ("NetworkPolicy", 3), ("Gateway", 2), ("postgresql", 4)]
        .iter()
        .map(|(k, n)| kind_count(k, *n))
        .collect();
    assert_eq!(said, ["34 CronJobs", "2 Ingresses", "3 NetworkPolicies", "2 Gateways", "4 postgresql"]);
    assert_eq!(kind_count("Deployment", 1), "1 Deployment");
}

proptest! {
    /// For any resources over any waves and a sync running in any of them: that wave is the
    /// current one, every wave before it is done and every one after it to come, and each
    /// resource is in exactly one wave, its own.
    #[test]
    fn a_running_sync_is_where_its_steps_are(
        waves in proptest::collection::vec(-5i64..5, 1..30),
        cut in 0usize..10,
        created in proptest::collection::vec(proptest::option::of(0i64..600), 30),
    ) {
        let mut numbers: Vec<i64> = waves.clone();
        numbers.sort_unstable();
        numbers.dedup();
        let upto = numbers[cut % numbers.len()];
        let status: Vec<Value> =
            waves.iter().enumerate().map(|(i, w)| live("ConfigMap", &format!("c{i}"), Some(*w))).collect();
        let steps: Vec<Value> = waves
            .iter()
            .enumerate()
            .filter(|(_, w)| **w <= upto)
            .map(|(i, w)| step("ConfigMap", &format!("c{i}"), if *w == upto { "Running" } else { "Succeeded" }))
            .collect();
        let a = app("Running", json!(status), json!(steps));
        // Some objects created during the sync, at any time: approximate starts.
        let nodes: Vec<Value> = waves
            .iter()
            .enumerate()
            .filter_map(|(i, _)| Some(json!({"kind": "ConfigMap", "namespace": "shop", "name": format!("c{i}"),
                "createdAt": at(created[i]?)})))
            .collect();
        let w = waves_live(&a, None, &json!({"nodes": nodes}), &HashMap::new());
        sound_times(&w)?;
        let cur = w.current().unwrap();
        prop_assert_eq!(cur.number, Some(upto));
        for x in &w.waves {
            let want = match x.number.unwrap().cmp(&upto) {
                std::cmp::Ordering::Less => WaveState::Done,
                std::cmp::Ordering::Equal => WaveState::Running,
                std::cmp::Ordering::Greater => WaveState::ToCome,
            };
            prop_assert_eq!(x.state, want);
            for m in &x.members {
                let i: usize = m.res.name[1..].parse().unwrap();
                prop_assert_eq!(Some(waves[i]), x.number);
            }
        }
        prop_assert_eq!(w.waves.iter().map(|x| x.members.len()).sum::<usize>(), waves.len());
    }

    /// For any resources over any waves, the sync having applied them up to any wave and Argo
    /// CD deleting the last run of a hook whose wave isn't known: that hook's wave comes right
    /// after, and is where the sync is; the waves before are done and those after to come, and
    /// the times hold.
    #[test]
    fn a_hook_being_deleted_is_where_the_sync_is(
        waves in proptest::collection::vec(-5i64..5, 1..30),
        cut in 0usize..10,
    ) {
        let mut numbers: Vec<i64> = waves.clone();
        numbers.sort_unstable();
        numbers.dedup();
        let upto = numbers[cut % numbers.len()];
        let status: Vec<Value> =
            waves.iter().enumerate().map(|(i, w)| live("ConfigMap", &format!("c{i}"), Some(*w))).collect();
        let steps: Vec<Value> = waves
            .iter()
            .enumerate()
            .filter(|(_, w)| **w <= upto)
            .map(|(i, _)| step("ConfigMap", &format!("c{i}"), "Succeeded"))
            .collect();
        let mut a = app("Running", json!(status), json!(steps));
        a["status"]["operationState"]["message"] = json!("waiting for deletion of hook batch/Job/h");
        let w = waves_of(&a, None);
        sound_times(&w)?;
        let c = w.current.unwrap();
        prop_assert_eq!(w.waves[c].members[0].wait, Some(HookWait::Deletion));
        prop_assert_eq!(w.waves[c].state, WaveState::Running);
        for (i, x) in w.waves.iter().enumerate() {
            let want = match i.cmp(&c) {
                std::cmp::Ordering::Less => WaveState::Done,
                std::cmp::Ordering::Equal => WaveState::Running,
                std::cmp::Ordering::Greater => WaveState::ToCome,
            };
            prop_assert_eq!(x.state, want);
            if i < c {
                prop_assert!(x.number.unwrap() <= upto);
            } else if i > c {
                prop_assert!(x.number.unwrap() > upto);
            }
        }
    }
}

/// The times of a sync's waves hold together: the first wave reached starts with the sync, a
/// wave's start never comes before the one before it's, a wave ends after it starts, a wave not
/// reached has no time, and the one running has no end.
fn sound_times(w: &SyncWaves) -> Result<(), TestCaseError> {
    let reached: Vec<&Wave> = w.waves.iter().filter(|x| !x.state.idle() && x.stage != Stage::SyncFail).collect();
    if let Some(first) = reached.first() {
        prop_assert_eq!(first.start, Some(0));
    }
    let mut last = 0;
    for x in &reached {
        if let Some(s) = x.start {
            prop_assert!(s >= last, "{} starts at {s}, before {last}", x.name);
            last = s;
        }
        if let (Some(s), Some(e)) = (x.start, x.end) {
            prop_assert!(e >= s);
        }
        if x.state == WaveState::Running {
            prop_assert_eq!(x.end, None);
        }
    }
    for x in w.waves.iter().filter(|x| x.state.idle()) {
        prop_assert_eq!((x.start, x.end), (None, None));
    }
    Ok(())
}
