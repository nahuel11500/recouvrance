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
    of(app, &steps_of(app), &all_waves(app, None), journal).unwrap()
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
    assert_eq!(time(0), (Some(2), Some(20)));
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
    ) {
        let mut numbers: Vec<i64> = waves.clone();
        numbers.sort_unstable();
        numbers.dedup();
        let at = numbers[cut % numbers.len()];
        let status: Vec<Value> =
            waves.iter().enumerate().map(|(i, w)| live("ConfigMap", &format!("c{i}"), Some(*w))).collect();
        let steps: Vec<Value> = waves
            .iter()
            .enumerate()
            .filter(|(_, w)| **w <= at)
            .map(|(i, w)| step("ConfigMap", &format!("c{i}"), if *w == at { "Running" } else { "Succeeded" }))
            .collect();
        let a = app("Running", json!(status), json!(steps));
        let w = waves_of(&a, None);
        let cur = w.current().unwrap();
        prop_assert_eq!(cur.number, Some(at));
        for x in &w.waves {
            let want = match x.number.unwrap().cmp(&at) {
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
}
