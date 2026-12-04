use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use futures::StreamExt as _;
use serde_json::{Value, json};

use super::{
    AppDiff, Names, PARALLEL, by_resource, cached, errors_by_text, kind_text, not_compared, read_all, regroup, sides,
    summary, summary_lines,
};
use crate::k8s::argo::Summary;
use crate::smartdiff::SmartDiff;

/// One of Argo CD's managed resources, its states as the JSON text it sends.
fn res(group: &str, kind: &str, ns: &str, name: &str, live: Option<Value>, desired: Option<Value>) -> Value {
    let text = |v: &Option<Value>| v.as_ref().map(Value::to_string);
    json!({"group": group, "kind": kind, "namespace": ns, "name": name,
        "normalizedLiveState": text(&live), "predictedLiveState": text(&desired),
        "liveState": text(&live), "targetState": text(&desired)})
}

fn deploy(ns: &str, tag: &str, replicas: i64) -> Value {
    json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web", "namespace": ns},
        "spec": {"replicas": replicas, "template": {
            "metadata": {"annotations": {"checksum/config": format!("{tag}-sum")}},
            "spec": {"containers": [{"name": "web", "image": format!("registry.example.com/shop/web:{tag}")}]}}},
        "status": {"replicas": replicas}})
}

fn config(ns: &str, name: &str, level: &str) -> Value {
    json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": ns},
        "data": {"LOG_LEVEL": level}})
}

/// An environment where a sync takes web from 1.15 to `tag`, its replicas from 3 to
/// `replicas`, and `LOG_LEVEL` from info to debug.
fn env(ns: &str, tag: &str, replicas: i64) -> AppDiff {
    AppDiff::of(&json!({"items": [
        res("apps", "Deployment", ns, "web", Some(deploy(ns, "1.15", 3)), Some(deploy(ns, tag, replicas))),
        res("", "ConfigMap", ns, "app-config", Some(config(ns, "app-config", "info")),
            Some(config(ns, "app-config", "debug"))),
    ]}))
}

/// The same, Argo CD saying it differs.
fn modified(mut item: Value) -> Value {
    item["modified"] = json!(true);
    item
}

fn texts(groups: &[super::Cross]) -> Vec<&str> {
    groups.iter().map(|g| g.text.as_str()).collect()
}

fn apps(groups: &[super::Cross], text: &str) -> Vec<usize> {
    groups.iter().find(|g| g.text == text).map_or_else(Vec::new, |g| g.apps.iter().map(|(a, _)| *a).collect())
}

#[test]
fn managed_resources_give_the_live_and_desired_sides() {
    let body = json!({"items": [
        modified(res("apps", "Deployment", "shop", "web", Some(deploy("shop", "1.15", 3)), Some(deploy("shop", "1.16", 3)))),
        // Created by the sync, pruned by it, the same, a hook, one with no name.
        modified(res("", "Service", "shop", "web", None, Some(json!({"apiVersion": "v1", "kind": "Service"})))),
        modified(res("", "ConfigMap", "shop", "old", Some(config("shop", "old", "info")), None)),
        {"group": "", "kind": "ConfigMap", "namespace": "shop", "name": "same", "modified": false,
            "normalizedLiveState": "{}", "predictedLiveState": "{}"},
        {"kind": "Job", "name": "migrate", "hook": true, "targetState": "{}"},
        {"kind": "ConfigMap", "name": "", "targetState": "{}"},
    ]});
    let s = sides(&body);
    let labels = |o: &crate::smartdiff::Objects| o.keys().map(crate::smartdiff::ObjectKey::label).collect::<Vec<_>>();
    assert_eq!(labels(&s.live), ["ConfigMap shop/old", "Deployment shop/web"]);
    assert_eq!(labels(&s.desired), ["Service shop/web", "Deployment shop/web"]);
    assert_eq!((s.same, s.hooks, s.modified.len()), (1, 1, 3));
    // The status is left out: Argo CD doesn't sync it.
    assert!(s.live.values().all(|o| o.get("status").is_none()));
    // Without the normalized and predicted states, the plain ones.
    let plain = json!({"items": [{"group": "", "kind": "ConfigMap", "namespace": "a", "name": "c",
        "liveState": config("a", "c", "info").to_string(), "targetState": config("a", "c", "debug").to_string()}]});
    let d = AppDiff::of(&plain);
    assert_eq!(
        d.diff.groups.iter().map(crate::smartdiff::Group::text).collect::<Vec<_>>(),
        ["config key LOG_LEVEL changed"]
    );
    assert!(AppDiff::of(&json!({})).in_sync(), "no items: nothing to sync");
}

#[test]
fn a_secrets_values_never_show() {
    let secret = |v: &str| {
        json!({"apiVersion": "v1", "kind": "Secret", "metadata": {"name": "db", "namespace": "a"},
        "data": {"password": v}})
    };
    let body = json!({"items": [res("", "Secret", "a", "db", Some(secret("czNjcjN0")), Some(secret("bjN3")))]});
    let d = AppDiff::of(&body);
    let lines = format!("{:?}", d.diff.resources.iter().map(|r| r.lines(true)).collect::<Vec<_>>());
    assert!(!lines.contains("czNjcjN0") && !lines.contains("bjN3"), "{lines}");
    let groups = regroup(&[Some(&d.diff)], &[], false);
    assert_eq!(texts(&groups), ["Secret db key password changed"]);
}

/// The same change in several Applications is one line with all of them; a change in only
/// some says which; an Application not read (its error) is in none.
#[test]
fn the_same_change_across_applications_is_shown_once() {
    let diffs = [env("dev", "1.16", 3), env("staging", "1.16", 5), env("prod", "1.16", 5), env("canary", "1.17", 3)];
    let mut read: Vec<Option<&SmartDiff>> = diffs.iter().map(|d| Some(&d.diff)).collect();
    read.insert(1, None);
    let groups = regroup(&read, &[], false);
    assert_eq!(
        texts(&groups),
        [
            "image web 1.15 → 1.16",
            "image web 1.15 → 1.17",
            "replicas 3 → 5",
            "ConfigMap app-config key LOG_LEVEL changed"
        ],
        "images first, the one in the most Applications first"
    );
    assert_eq!(apps(&groups, "image web 1.15 → 1.16"), [0, 2, 3]);
    assert_eq!(apps(&groups, "image web 1.15 → 1.17"), [4]);
    assert_eq!(apps(&groups, "replicas 3 → 5"), [2, 3]);
    assert_eq!(apps(&groups, "ConfigMap app-config key LOG_LEVEL changed"), [0, 2, 3, 4]);
    // Each Application's resources where: the Deployment, its own in each namespace.
    let image = &groups[0];
    for (app, resources) in &image.apps {
        let diff = read[*app].unwrap();
        let names: Vec<String> = resources.iter().map(|r| diff.resources[*r].key.label()).collect();
        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("Deployment ") && names[0].ends_with("/web"), "{names:?}");
    }
    assert_eq!(
        summary(&groups, 4).unwrap(),
        "4 changes in 4 environments: image web 1.15 → 1.16 (3) · image web 1.15 → 1.17 (1) · replicas 3 → 5 (2) \
         · ConfigMap app-config key LOG_LEVEL changed (4)"
    );
    assert_eq!(summary(&[], 0), None);
    // The noise, by rule: the checksum annotation and the status, in every one of them.
    let noise = regroup(&read, &[], true);
    assert!(texts(&noise).contains(&"noise: checksum annotation"), "{:?}", texts(&noise));
    assert_eq!(apps(&noise, "noise: checksum annotation"), [0, 2, 3, 4]);
}

/// The same field with the same edit on resources of one kind is one line, whatever their
/// names.
#[test]
fn a_change_of_a_resources_own_is_one_per_kind() {
    let one = AppDiff::of(&json!({"items": [
        res("", "ConfigMap", "a", "app-config", Some(config("a", "app-config", "info")),
            Some(config("a", "app-config", "debug"))),
    ]}));
    let other = AppDiff::of(&json!({"items": [
        res("", "ConfigMap", "b", "worker-config", Some(config("b", "worker-config", "info")),
            Some(config("b", "worker-config", "debug"))),
    ]}));
    let groups = regroup(&[Some(&one.diff), Some(&other.diff)], &[], false);
    assert_eq!(texts(&groups), ["2 ConfigMaps: key LOG_LEVEL changed"]);
    assert_eq!(apps(&groups, "2 ConfigMaps: key LOG_LEVEL changed"), [0, 1]);
}

#[test]
fn a_configmap_regenerated_in_each_environment_is_one_change() {
    let regenerated = |ns: &str, old: &str, new: &str| {
        AppDiff::of(&json!({"items": [
            res("", "ConfigMap", ns, old, Some(config(ns, old, "info")), None),
            res("", "ConfigMap", ns, new, None, Some(config(ns, new, "debug"))),
        ]}))
    };
    let a = regenerated("a", "app-config-bbbbbbbbbb", "app-config-cccccccccc");
    let b = regenerated("b", "app-config-dddddddddd", "app-config-ffffffffff");
    let groups = regroup(&[Some(&a.diff), Some(&b.diff)], &[], false);
    assert_eq!(apps(&groups, "ConfigMap app-config regenerated under a new name"), [0, 1], "{:?}", texts(&groups));
    assert_eq!(apps(&groups, "ConfigMap app-config key LOG_LEVEL changed"), [0, 1]);
}

#[test]
fn nothing_to_sync_and_noise_only_are_told_apart() {
    let same = deploy("a", "1.15", 3);
    let synced =
        AppDiff::of(&json!({"items": [res("apps", "Deployment", "a", "web", Some(same.clone()), Some(same))]}));
    assert!(synced.in_sync() && !synced.noise_only());
    assert_eq!(synced.same, 1);
    let stamped = |chart: &str| {
        let mut d = deploy("a", "1.15", 3);
        d["metadata"]["labels"] = json!({"helm.sh/chart": chart});
        d
    };
    let noise = AppDiff::of(&json!({"items": [
        res("apps", "Deployment", "a", "web", Some(stamped("web-1.1.0")), Some(stamped("web-1.2.0")))
    ]}));
    assert!(noise.noise_only() && !noise.in_sync());
    assert!(regroup(&[Some(&noise.diff)], &[], false).is_empty());
}

/// A future that waits once before it is ready.
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[test]
fn reads_run_a_few_at_a_time_and_one_failing_spares_the_others() {
    let (running, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let stream = read_all(20, |i| {
        let (running, most) = (running.clone(), most.clone());
        async move {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            YieldOnce(false).await;
            running.fetch_sub(1, Ordering::SeqCst);
            if i % 3 == 0 { Err(format!("app {i} failed")) } else { Ok(i) }
        }
    });
    let mut got: Vec<(usize, Result<usize, String>)> = futures::executor::block_on(stream.collect());
    got.sort_by_key(|(i, _)| *i);
    assert_eq!(got.len(), 20, "every Application answers, failed or not");
    for (i, r) in &got {
        assert_eq!(r.is_err(), i % 3 == 0);
    }
    assert_eq!(most.load(Ordering::SeqCst), PARALLEL);
}

#[test]
fn a_diff_is_kept_by_application_and_version() {
    let reads = AtomicUsize::new(0);
    // Counted when it runs: a read kept is never awaited.
    let read = || async {
        reads.fetch_add(1, Ordering::SeqCst);
        Ok::<_, String>(Arc::new(AppDiff::default()))
    };
    let key = |v: &str| ("argocd.example.com".to_string(), "argocd".to_string(), "kept-web".to_string(), v.to_string());
    let run = |k, f| futures::executor::block_on(cached(k, false, f));
    run(key("10"), read()).unwrap();
    run(key("10"), read()).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 1, "the same version is kept");
    run(key("11"), read()).unwrap();
    run(key("10"), read()).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 3, "a new version reads again, and replaces the old one");
    run(key(""), read()).unwrap();
    run(key(""), read()).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 5, "no version known: always read");
    // Read again: whatever is kept, and kept anew.
    futures::executor::block_on(cached(key("10"), true, read())).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 6);
    run(key("10"), read()).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 6);
    // A failed read isn't kept.
    let failed =
        futures::executor::block_on(cached(key("12"), false, async { Err::<Arc<AppDiff>, _>("down".to_string()) }));
    assert!(failed.is_err());
    run(key("12"), read()).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 7);
}

/// `modified` is left out when false: once one item has it, one without it is in sync; with
/// none (an older Argo CD), the states tell. Argo CD saying a resource differs is never taken
/// as in sync, even when the diff shows nothing.
#[test]
fn an_answer_with_or_without_modified() {
    let changed = res("", "ConfigMap", "a", "c", Some(config("a", "c", "info")), Some(config("a", "c", "debug")));
    // No item says: the states tell.
    let d = AppDiff::of(&json!({"items": [&changed]}));
    assert_eq!(d.diff.groups.len(), 1);
    // One says it differs: another without it is in sync, whatever its states.
    let other = res("", "ConfigMap", "a", "d", Some(config("a", "d", "info")), Some(config("a", "d", "warn")));
    let d = AppDiff::of(&json!({"items": [modified(changed), other]}));
    assert_eq!(regroup(&[Some(&d.diff)], &[], false).len(), 1, "only c");
    assert_eq!(d.same, 1);
    // Said modified, but the same once normalized: not in sync, not noise only, said.
    let same = config("a", "e", "info");
    let d = AppDiff::of(&json!({"items": [modified(res("", "ConfigMap", "a", "e", Some(same.clone()), Some(same)))]}));
    assert!(!d.in_sync() && !d.noise_only());
    assert_eq!(d.unexplained.iter().map(crate::smartdiff::ObjectKey::label).collect::<Vec<_>>(), ["ConfigMap a/e"]);
}

fn summary_of(sync: &str, conditions: &[(&str, &str)]) -> Summary {
    Summary {
        sync: sync.into(),
        conditions: conditions.iter().map(|(t, m)| ((*t).to_string(), (*m).to_string())).collect(),
        ..Default::default()
    }
}

/// An Application Argo CD couldn't compare is said so, not read as everything pruned.
#[test]
fn an_application_argo_cd_could_not_compare_is_said() {
    let why = not_compared(&summary_of("OutOfSync", &[("ComparisonError", "repository not found")])).unwrap();
    assert_eq!(why, "ComparisonError: repository not found");
    assert!(not_compared(&summary_of("Synced", &[("InvalidSpecError", "no destination")])).is_some());
    assert!(not_compared(&summary_of("Unknown", &[])).unwrap().contains("Unknown"));
    // A failed sync or a warning doesn't stop the comparison.
    assert_eq!(not_compared(&summary_of("OutOfSync", &[("SyncError", "x"), ("OrphanedResourceWarning", "y")])), None);
    assert_eq!(not_compared(&summary_of("Synced", &[])), None);
}

/// The same key changed to other values in other Applications is one line, the environments
/// that differ said.
#[test]
fn the_same_key_to_different_values_says_where_it_differs() {
    let level = |ns: &str, to: &str| {
        AppDiff::of(&json!({"items": [res("", "ConfigMap", ns, "app-config",
            Some(config(ns, "app-config", "info")), Some(config(ns, "app-config", to)))]}))
    };
    let (a, b, c) = (level("a", "debug"), level("b", "warn"), level("c", "debug"));
    let groups = regroup(&[Some(&a.diff), Some(&b.diff), Some(&c.diff)], &[], false);
    assert_eq!(texts(&groups), ["ConfigMap app-config key LOG_LEVEL changed (differs in 1 environment)"]);
    assert_eq!(groups[0].apps.iter().map(|(a, _)| *a).collect::<Vec<_>>(), [0, 1, 2]);
    assert_eq!(groups[0].differs, [1], "the one unlike the most");
}

/// Only a core ConfigMap is named by its stem; another group's kind of the same name is not,
/// and says its group.
#[test]
fn a_configmap_of_another_group_is_not_folded_by_its_stem() {
    let cm = |name: &str, level: &str| {
        json!({"apiVersion": "example.com/v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": "a"},
            "data": {"LOG_LEVEL": level}})
    };
    let name = "app-config-bbbbbbbbbb";
    let d = AppDiff::of(&json!({"items": [res("example.com", "ConfigMap", "a", name, Some(cm(name, "info")),
        Some(cm(name, "debug")))]}));
    let groups = regroup(&[Some(&d.diff)], &[], false);
    assert_eq!(texts(&groups), ["ConfigMap.example.com app-config-bbbbbbbbbb: data.LOG_LEVEL: info → debug"]);
    assert_eq!(kind_text("", "Service"), "Service");
    assert_eq!(kind_text("serving.knative.dev", "Service"), "Service.serving.knative.dev");
    assert_eq!(kind_text("apps", "Deployment"), "Deployment");
}

#[test]
fn the_same_error_is_said_once_with_its_applications() {
    let errors = [(0, "forbidden"), (1, "timeout"), (2, "forbidden"), (3, "forbidden")];
    assert_eq!(errors_by_text(errors), [("forbidden".to_string(), vec![0, 2, 3]), ("timeout".to_string(), vec![1])]);
}

/// One annotation added on 36 Deployments of different names, in 3 environments, is one line;
/// the same rule edit naming each environment and its client is one line once the names are
/// replaced, the environment whose rule differs otherwise said; images first.
#[test]
fn one_change_on_many_resources_and_environments_is_one_line() {
    let example = super::example::diffs();
    let read: Vec<Option<&SmartDiff>> = example.iter().map(|(_, _, d)| Some(&d.diff)).collect();
    let names: Vec<Names> = example.iter().map(|(_, n, _)| n.clone()).collect();
    let groups = regroup(&read, &names, false);
    assert_eq!(
        texts(&groups),
        [
            "image web 1.15.0 → 1.16.0",
            "36 Deployments: annotation example.io/role added (36 values)",
            "PrometheusRule shop-rules: spec.groups[shop].rules changed (differs in 1 environment)",
        ]
    );
    assert_eq!(groups[1].apps.len(), 3);
    assert_eq!(groups[1].apps[0].1.len(), 36, "each environment's 36 resources");
    assert!(groups[1].differs.is_empty());
    assert_eq!(groups[2].differs, [2], "the third's threshold differs; the names alone don't");
    // Without the names, every environment's rule is its own: no most to differ from.
    let groups = regroup(&read, &[], false);
    assert!(groups[2].differs.is_empty() && groups[2].text.ends_with("(3 values)"), "{:?}", texts(&groups));
    let (heading, lines) = summary_lines(&groups, 3).unwrap();
    assert_eq!(heading, "3 changes in 3 environments");
    assert_eq!(lines.len(), 3);
}

#[test]
fn an_environments_names_become_placeholders() {
    let n = Names::new(["shop-prod-acme".into(), "shop-prod-acme-workload".into(), "ab".into()], Some("acme".into()));
    assert_eq!(n.apply("ns shop-prod-acme-workload in shop-prod-acme"), "ns ‹env› in ‹env›");
    assert_eq!(n.apply("client=acme, acmeco, acme-eu, xacme"), "client=‹client›, acmeco, ‹client›-eu, xacme");
    assert_eq!(n.apply("ab stays"), "ab stays", "too short to replace");
    assert_eq!(Names::default().apply("anything"), "anything");
}

proptest::proptest! {
    /// A text without an environment's names is left as it is, and replacing twice is
    /// replacing once.
    #[test]
    fn names_change_only_what_they_name(text in "[a-z0-9 =,./-]{0,40}", env in "[a-z]{3,8}-prod-[a-z]{3,6}") {
        let client = env.rsplit('-').next().map(String::from);
        let n = Names::new([env.clone()], client.clone());
        let once = n.apply(&text);
        if !text.contains(&env) && !client.as_ref().is_some_and(|c| text.contains(c.as_str())) {
            proptest::prop_assert_eq!(&once, &text);
        }
        proptest::prop_assert_eq!(n.apply(&once), once);
    }
}

fn rules(ns: &str, edited: &[usize]) -> Value {
    let rule = |i: usize| {
        let to = if edited.contains(&i) { "2" } else { "1" };
        json!({"alert": format!("A{i}"), "expr": format!("up > {to}"),
            "annotations": {"summary": format!("down {to}"), "runbook": "r"}})
    };
    json!({"apiVersion": "monitoring.coreos.com/v1", "kind": "PrometheusRule",
        "metadata": {"name": "alerts", "namespace": ns},
        "spec": {"groups": [{"name": "app", "rules": (0..4).map(rule).collect::<Vec<_>>()}]}})
}

fn labeled(ns: &str, name: &str, team: Option<&str>) -> Value {
    let mut d = deploy(ns, "1.15", 3);
    d["metadata"]["name"] = json!(name);
    if let Some(team) = team {
        d["metadata"]["labels"] = json!({"team": team});
    }
    d
}

/// One Application's diff says a resource's fields in one line for it (they show unfolded,
/// in its row): a `PrometheusRule` with two rules edited is one line, not one per field. A
/// field alike on several resources stays one line on their kind; a lone field its own line.
#[test]
fn one_application_says_a_resource_once_whatever_its_fields() {
    let ns = "shop";
    let d = AppDiff::of(&json!({"items": [
        res("monitoring.coreos.com", "PrometheusRule", ns, "alerts", Some(rules(ns, &[])), Some(rules(ns, &[2, 3]))),
        res("apps", "Deployment", ns, "web", Some(labeled(ns, "web", None)), Some(labeled(ns, "web", Some("a")))),
        res("apps", "Deployment", ns, "api", Some(labeled(ns, "api", None)), Some(labeled(ns, "api", Some("a")))),
        res("", "ConfigMap", ns, "app-config", Some(config(ns, "app-config", "info")),
            Some(config(ns, "app-config", "debug"))),
    ]}));
    let fields = regroup(&[Some(&d.diff)], &[], false);
    assert!(fields.len() > 5, "one line per field before: {:?}", texts(&fields));
    let groups = by_resource(&d.diff);
    assert_eq!(
        texts(&groups),
        [
            "ConfigMap app-config key LOG_LEVEL changed",
            "2 Deployments: metadata.labels added",
            "PrometheusRule alerts: spec.groups[app].rules[2, 3] changed: annotations, expr (4 fields)",
        ],
        "{:?}",
        texts(&fields)
    );
    let rule = groups.iter().find(|g| g.text.starts_with("PrometheusRule")).unwrap();
    assert_eq!(rule.apps.len(), 1);
    assert_eq!(d.diff.resources[rule.apps[0].1[0]].key.name, "alerts");
}

/// A resource's fields in a few words: the list items they are in and the fields under them,
/// a shared place, or only how many.
#[test]
fn a_resource_s_fields_in_a_few_words() {
    use crate::smartdiff::Edit::{Added, Changed};
    let f = |paths: &[&str], edit| -> String {
        super::fields_text(&paths.iter().map(|p| ((*p).to_string(), edit)).collect::<Vec<_>>())
    };
    assert_eq!(
        f(&["spec.template.spec.containers[web].image", "spec.template.spec.containers[web].args"], Changed),
        "spec.template.spec.containers[web] changed: image, args (2 fields)"
    );
    assert_eq!(f(&["spec.a", "data.b"], Added), "2 fields added: spec, data");
    assert_eq!(
        f(&["metadata.annotations.x.io/a", "metadata.annotations.x.io/b"], Changed),
        "metadata.annotations changed: x.io/a, x.io/b (2 fields)"
    );
    let many: Vec<String> = (0..6).map(|i| format!("spec.rules[{i}].expr")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert_eq!(f(&many, Changed), "spec.rules[0, 1, 2, 3, +2 more] changed: expr (6 fields)");
}

/// At most `KEPT` diffs are kept, and `KEPT_BYTES` in all, the oldest dropped first; the
/// last one read is kept whatever its size.
#[test]
fn kept_diffs_stay_within_their_count_and_size() {
    use std::time::Instant;
    let diff = |n: usize, bytes: usize| {
        let key = (String::new(), String::new(), n.to_string(), "1".to_string());
        (key, Instant::now(), Arc::new(AppDiff { bytes, ..Default::default() }))
    };
    let names = |all: &super::Kept| all.iter().map(|(k, _, _)| k.2.clone()).collect::<Vec<_>>();
    let mut all: super::Kept = (0..super::KEPT).map(|n| diff(n, 0)).collect();
    super::trim(&mut all);
    assert_eq!(all.len(), super::KEPT);
    all.push_back(diff(super::KEPT, 0));
    super::trim(&mut all);
    assert_eq!(all.len(), super::KEPT);
    assert_eq!(all.front().unwrap().0.2, "1", "the oldest went");
    let mb = 1024 * 1024;
    let mut all: super::Kept = [diff(0, 32 * mb), diff(1, 32 * mb)].into();
    super::trim(&mut all);
    assert_eq!(names(&all), ["0", "1"], "64 MB in all is kept");
    all.push_back(diff(2, 1));
    super::trim(&mut all);
    assert_eq!(names(&all), ["1", "2"]);
    let mut all: super::Kept = [diff(0, 40 * mb), diff(1, 40 * mb)].into();
    super::trim(&mut all);
    assert_eq!(names(&all), ["1"]);
    let mut all: super::Kept = [diff(0, 100 * mb)].into();
    super::trim(&mut all);
    assert_eq!(names(&all), ["0"], "the last read is kept whatever its size");
}

/// Another Application's diff kept doesn't drop this one's.
#[test]
fn diffs_of_several_applications_are_kept_together() {
    let reads = AtomicUsize::new(0);
    let read = || async {
        reads.fetch_add(1, Ordering::SeqCst);
        Ok::<_, String>(Arc::new(AppDiff::default()))
    };
    let key = |app: &str| ("argocd.example.com".to_string(), "argocd".to_string(), app.to_string(), "1".to_string());
    let run = |k, f| futures::executor::block_on(cached(k, false, f));
    run(key("together-a"), read()).unwrap();
    run(key("together-b"), read()).unwrap();
    run(key("together-a"), read()).unwrap();
    run(key("together-b"), read()).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

/// A diff's size counts its lines and both sides of each resource; a resource whose change
/// the diff explains is not said unexplained.
#[tokio::test]
async fn a_diff_says_its_size_and_what_it_cannot_explain() {
    let changed = res("", "ConfigMap", "a", "c", Some(config("a", "c", "info")), Some(config("a", "c", "debug")));
    let body = json!({"items": [modified(changed)]});
    let d = AppDiff::of(&body);
    assert!(d.unexplained.is_empty());
    let lines: usize = d.diff.resources.iter().map(crate::smartdiff::ResourceChange::lines_bytes).sum();
    assert!(lines > 0);
    assert_eq!(d.bytes, 2 * lines + 1024);
    let off = super::of_managed(body).await.unwrap();
    assert_eq!((off.bytes, off.diff.resources.len()), (d.bytes, 1));
}

#[test]
fn a_word_is_replaced_only_where_it_stands_alone() {
    let r = |text: &str| super::replace_word(text, "prod", "X");
    assert_eq!(r("prod"), "X");
    assert_eq!(r("a prod b, prod-eu"), "a X b, X-eu");
    assert_eq!(r("prodprod"), "prodprod");
    assert_eq!(r("production xprod"), "production xprod");
}

#[test]
fn a_path_is_cut_at_dots_outside_brackets() {
    let s = |p: &str| super::segments(p);
    assert_eq!(s("spec.groups[a.b].rules[3].expr"), ["spec", "groups[a.b]", "rules[3]", "expr"]);
    assert_eq!(s("spec.x[a[b.c].d].e"), ["spec", "x[a[b.c].d]", "e"]);
    assert_eq!(s("metadata.labels.app.kubernetes.io/name"), ["metadata", "labels", "app.kubernetes.io/name"]);
    let names = |n: usize| (0..n).map(|i| i.to_string()).collect::<Vec<_>>();
    assert_eq!(super::some(&names(4)), "0, 1, 2, 3");
    assert_eq!(super::some(&names(5)), "0, 1, 2, 3, +1 more");
}

#[test]
fn a_resource_s_fields_of_mixed_edits_or_lists_are_said_changed() {
    use crate::smartdiff::Edit::{Added, Changed, Removed};
    let f = |fields: &[(&str, crate::smartdiff::Edit)]| {
        super::fields_text(&fields.iter().map(|(p, e)| ((*p).to_string(), *e)).collect::<Vec<_>>())
    };
    assert_eq!(f(&[("spec.a.x", Added), ("spec.a.y", Removed)]), "spec.a changed: x, y (2 fields)");
    assert_eq!(f(&[("spec.a.x", Added), ("spec.a.y", Added)]), "spec.a added: x, y (2 fields)");
    // Items of two lists: not one list's items.
    assert_eq!(
        f(&[("spec.rules[1].expr", Changed), ("spec.alerts[2].expr", Changed)]),
        "spec changed: rules[1], alerts[2] (2 fields)"
    );
    // A field and one under it: the shorter path is no place.
    assert_eq!(f(&[("spec.a", Changed), ("spec.a.b", Changed)]), "spec changed: a (2 fields)");
}

/// The same key changed to other values in two Applications, one each: no most to differ
/// from, so the values are counted.
#[test]
fn two_applications_with_different_values_have_no_most() {
    let level = |ns: &str, to: &str| {
        AppDiff::of(&json!({"items": [res("", "ConfigMap", ns, "app-config",
            Some(config(ns, "app-config", "info")), Some(config(ns, "app-config", to)))]}))
    };
    let (a, b) = (level("a", "debug"), level("b", "warn"));
    let groups = regroup(&[Some(&a.diff), Some(&b.diff)], &[], false);
    assert_eq!(texts(&groups), ["ConfigMap app-config key LOG_LEVEL changed (2 values)"]);
    assert!(groups[0].differs.is_empty());
}

/// Fields changed alike on several resources stay one line each on their kind, however many
/// each resource has; a resource's one field stays its own line.
#[test]
fn fields_alike_on_several_resources_are_not_one_resources_line() {
    let ns = "shop";
    let two = |name: &str| {
        let mut d = labeled(ns, name, Some("a"));
        d["metadata"]["annotations"] = json!({"owner": "x"});
        d
    };
    let d = AppDiff::of(&json!({"items": [
        res("apps", "Deployment", ns, "web", Some(labeled(ns, "web", None)), Some(two("web"))),
        res("apps", "Deployment", ns, "api", Some(labeled(ns, "api", None)), Some(two("api"))),
        res("apps", "StatefulSet", ns, "db", Some(labeled(ns, "db", None)), Some(labeled(ns, "db", Some("a")))),
    ]}));
    let groups = by_resource(&d.diff);
    assert_eq!(
        texts(&groups),
        [
            "2 Deployments: metadata.annotations added",
            "2 Deployments: metadata.labels added",
            "StatefulSet db: metadata.labels added"
        ]
    );
}

#[test]
fn the_summary_names_five_changes_then_counts() {
    let cross = |i: usize| super::Cross {
        key: super::CrossKey::Resource(String::new(), "ConfigMap".into(), i.to_string()),
        text: format!("change {i}"),
        apps: vec![(0, vec![0])],
        differs: Vec::new(),
    };
    let groups: Vec<super::Cross> = (0..6).map(cross).collect();
    let (_, lines) = summary_lines(&groups[..5], 1).unwrap();
    assert_eq!(lines.len(), 5);
    let (heading, lines) = summary_lines(&groups, 1).unwrap();
    assert_eq!(heading, "6 changes in 1 environment");
    assert_eq!(lines.last().unwrap(), "1 change more");
    assert_eq!(lines.len(), 6);
}
