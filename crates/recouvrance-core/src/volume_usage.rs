//! A volume's use over time: which claims a pod (or each replica of a StatefulSet) mounts, the
//! Prometheus queries for their bytes used and size, and whether the size a volume reports is
//! a limit its claim is held to.
//!
//! The kubelet reports a mounted volume's size as its filesystem's (`statfs`). For a volume of
//! its own (a TopoLVM logical volume, a cloud disk) that is the claim's size, less the
//! filesystem's own overhead: a hard limit. For a directory on a filesystem other volumes share
//! (a node's disk under a local-path or hostPath provisioner, an NFS export) it is the whole
//! filesystem's size, often far larger than the claim, and nothing holds the claim to it. Some
//! CSI drivers report nothing at all. So the size reported counts as the limit only when it is
//! no larger than the claim's own; otherwise there is no limit line, and the size asked for
//! is drawn as "requested" when the claim says it.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::quantity::parse_bytes;

/// One series: (unix seconds, value).
pub type Series = Vec<(i64, f64)>;

/// A claim a pod mounts, and the pod's volume that mounts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mounted {
    pub volume: String,
    pub claim: String,
    /// A generic ephemeral volume: its claim is made for the pod and named after it.
    pub ephemeral: bool,
}

/// The claims a pod mounts, in its volumes' order: `persistentVolumeClaim` volumes, and
/// generic ephemeral volumes, whose claim is `<pod>-<volume>`. A claim mounted twice is listed
/// once.
pub fn pod_claims(pod: &Value) -> Vec<Mounted> {
    let pod_name = pod.pointer("/metadata/name").and_then(Value::as_str).unwrap_or_default();
    let mut out: Vec<Mounted> = Vec::new();
    for v in pod.pointer("/spec/volumes").and_then(Value::as_array).into_iter().flatten() {
        let Some(volume) = v.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()) else { continue };
        let (claim, ephemeral) = if let Some(c) = v.pointer("/persistentVolumeClaim/claimName").and_then(Value::as_str)
        {
            (c.to_string(), false)
        } else if v.get("ephemeral").is_some_and(Value::is_object) && !pod_name.is_empty() {
            (format!("{pod_name}-{volume}"), true)
        } else {
            continue;
        };
        if claim.is_empty() || out.iter().any(|m| m.claim == claim) {
            continue;
        }
        out.push(Mounted { volume: volume.to_string(), claim, ephemeral });
    }
    out
}

/// A replica's claim from one of a StatefulSet's volumeClaimTemplates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicaClaim {
    pub pod: String,
    pub claim: String,
}

/// A StatefulSet's claims, by volumeClaimTemplate (in its order): each replica pod's, by
/// ordinal. A pod's claim is the one its volume of the template's name mounts, else
/// `<template>-<pod>`, the name the controller gives it. Only the StatefulSet's own replicas
/// (`<name>-<ordinal>`) count.
pub fn replica_claims(sts: &Value, pods: &[Value]) -> Vec<(String, Vec<ReplicaClaim>)> {
    let name = sts.pointer("/metadata/name").and_then(Value::as_str).unwrap_or_default();
    let mut replicas: Vec<(u64, &Value, &str)> = pods
        .iter()
        .filter_map(|p| {
            let pod = p.pointer("/metadata/name").and_then(Value::as_str)?;
            let ordinal = pod.strip_prefix(name)?.strip_prefix('-')?;
            if ordinal.is_empty() || !ordinal.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some((ordinal.parse().ok()?, p, pod))
        })
        .collect();
    replicas.sort_by_key(|r| r.0);
    replicas.dedup_by_key(|r| r.0);
    let templates = sts.pointer("/spec/volumeClaimTemplates").and_then(Value::as_array).into_iter().flatten();
    templates
        .filter_map(|t| t.pointer("/metadata/name").and_then(Value::as_str).filter(|n| !n.is_empty()))
        .map(|template| {
            let claims = replicas
                .iter()
                .map(|(_, pod, pod_name)| {
                    let mounted = pod_claims(pod).into_iter().find(|m| m.volume == template && !m.ephemeral);
                    let claim = mounted.map_or_else(|| format!("{template}-{pod_name}"), |m| m.claim);
                    ReplicaClaim { pod: pod_name.to_string(), claim }
                })
                .collect();
            (template.to_string(), claims)
        })
        .collect()
}

/// `claim` escaped for a regex in a PromQL string: a claim name is lowercase letters, digits,
/// `-` and `.`, but any other character is escaped too.
fn regex_escaped(claim: &str) -> String {
    let mut out = String::with_capacity(claim.len());
    for c in claim.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else if c == '"' {
            out.push_str("\\\"");
        } else {
            // `\\.` in the PromQL string is `\.` in the regex.
            out.push_str("\\\\");
            out.push(c);
        }
    }
    out
}

/// The range queries for these claims of `namespace`: bytes used, and the size their volumes
/// report, one series per claim (`max`: several Prometheus replicas behind one query, or a claim
/// mounted on several nodes, count once).
pub fn queries(namespace: &str, claims: &[String]) -> (String, String) {
    let re = claims.iter().map(|c| regex_escaped(c)).collect::<Vec<_>>().join("|");
    let ns = namespace.replace('\\', "\\\\").replace('"', "\\\"");
    let q = |metric: &str| {
        format!(r#"max by (persistentvolumeclaim) ({metric}{{namespace="{ns}",persistentvolumeclaim=~"{re}"}})"#)
    };
    (q("kubelet_volume_stats_used_bytes"), q("kubelet_volume_stats_capacity_bytes"))
}

/// A claim as Prometheus answered for it: its bytes used over time, and the size its volume
/// reported last (None when it reported none).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measured {
    pub used: Series,
    pub reported: Option<f64>,
}

/// Each claim's answer, from the two queries' series by claim (`queries`). A claim neither
/// query has a series for is left out: its volume reports nothing to Prometheus. Points that
/// are not numbers are dropped.
pub fn measured(
    claims: &[String],
    used: &HashMap<String, Series>,
    size: &HashMap<String, Series>,
) -> BTreeMap<String, Measured> {
    let finite = |s: Option<&Series>| -> Series {
        let mut s: Series = s.into_iter().flatten().filter(|p| p.1.is_finite()).copied().collect();
        s.sort_by_key(|p| p.0);
        s
    };
    claims
        .iter()
        .filter_map(|c| {
            let (used, size) = (finite(used.get(c)), finite(size.get(c)));
            if used.is_empty() && size.is_empty() {
                return None;
            }
            Some((c.clone(), Measured { used, reported: size.last().map(|p| p.1).filter(|v| *v > 0.0) }))
        })
        .collect()
}

/// How far the size a volume reports may be over its claim's and still be the volume's own: a
/// filesystem is a little smaller than its device, but a provisioner may round the size up (a
/// claim of 10G given 10Gi is 7.4% over).
pub const OWN_UP_TO: f64 = 1.1;

/// The line a chart draws for a claim.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Line {
    /// The size its volume reports, its own: writes stop there.
    Capacity(f64),
    /// No size it is held to is known: the size the claim asked for, labelled so.
    Requested(f64),
}

/// Why a claim's chart has no capacity line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Note {
    /// Its volume reports no size.
    NotReported,
    /// Its volume reports this size, larger than the claim's: that of a filesystem it shares.
    Shared(f64),
    /// Its volume reports this size, but the claim couldn't be read to check it is its own.
    Unchecked(f64),
}

/// What a claim's chart says of its size: the line, and why it isn't the capacity.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limit {
    pub line: Option<Line>,
    pub note: Option<Note>,
}

impl Limit {
    pub fn capacity(&self) -> Option<f64> {
        match self.line {
            Some(Line::Capacity(c)) => Some(c),
            _ => None,
        }
    }
}

/// A quantity at `path`, when it is a positive size.
fn bytes_at(obj: &Value, path: &str) -> Option<f64> {
    obj.pointer(path).and_then(Value::as_str).map(parse_bytes).filter(|b| *b > 0.0)
}

/// Whether the size a volume reports is a limit its claim is held to (see the module's doc):
/// `reported` (from the kubelet or Prometheus) is the capacity when it is no more than
/// `OWN_UP_TO` times the claim's size (its status' capacity, else what it requests). Otherwise
/// the size the claim requests is drawn, labelled as requested, with a note saying why.
pub fn limit(reported: Option<f64>, claim: Option<&Value>) -> Limit {
    let reported = reported.filter(|r| r.is_finite() && *r > 0.0);
    let Some(claim) = claim else {
        return Limit { line: None, note: reported.map(Note::Unchecked).or(Some(Note::NotReported)) };
    };
    let requested = bytes_at(claim, "/spec/resources/requests/storage");
    let size = bytes_at(claim, "/status/capacity/storage").or(requested);
    let note = match (reported, size) {
        (Some(r), Some(s)) if r <= s * OWN_UP_TO => return Limit { line: Some(Line::Capacity(r)), note: None },
        (Some(r), Some(_)) => Note::Shared(r),
        (Some(r), None) => Note::Unchecked(r),
        (None, _) => Note::NotReported,
    };
    Limit { line: requested.map(Line::Requested), note: Some(note) }
}

/// The times every series has, each series kept to them, so several claims share one chart's
/// x axis. Empty when they have no time in common.
pub fn common_times(all: &[Series]) -> Vec<(i64, Vec<f64>)> {
    let Some((first, rest)) = all.split_first() else { return Vec::new() };
    let maps: Vec<BTreeMap<i64, f64>> = rest.iter().map(|s| s.iter().copied().collect()).collect();
    let mut seen = std::collections::BTreeSet::new();
    first
        .iter()
        .filter(|p| seen.insert(p.0))
        .filter_map(|(t, v)| {
            let mut row = vec![*v];
            for m in &maps {
                row.push(*m.get(t)?);
            }
            Some((*t, row))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    fn claim(capacity: Option<&str>, requested: Option<&str>) -> Value {
        let mut c = json!({"metadata": {"name": "data", "namespace": "a"}, "spec": {}, "status": {}});
        if let Some(r) = requested {
            c["spec"]["resources"] = json!({"requests": {"storage": r}});
        }
        if let Some(cap) = capacity {
            c["status"]["capacity"] = json!({"storage": cap});
        }
        c
    }

    const GI: f64 = 1024.0 * 1024.0 * 1024.0;

    #[test]
    fn a_pods_claims_include_its_ephemeral_volumes() {
        let pod = json!({"metadata": {"name": "db-0"}, "spec": {"volumes": [
            {"name": "config", "configMap": {"name": "c"}},
            {"name": "data", "persistentVolumeClaim": {"claimName": "data-db-0"}},
            {"name": "scratch", "ephemeral": {"volumeClaimTemplate": {"spec": {}}}},
            // The same claim mounted again, and a volume without a claim name.
            {"name": "data-again", "persistentVolumeClaim": {"claimName": "data-db-0"}},
            {"name": "broken", "persistentVolumeClaim": {}},
            {"name": "tmp", "emptyDir": {}},
        ]}});
        assert_eq!(
            pod_claims(&pod),
            vec![
                Mounted { volume: "data".into(), claim: "data-db-0".into(), ephemeral: false },
                Mounted { volume: "scratch".into(), claim: "db-0-scratch".into(), ephemeral: true },
            ]
        );
        assert!(pod_claims(&json!({"metadata": {"name": "p"}})).is_empty());
        assert!(pod_claims(&json!({"metadata": {"name": "p"}, "spec": {"volumes": [{"name": "x"}]}})).is_empty());
    }

    #[test]
    fn a_statefulsets_claims_are_its_replicas_by_template() {
        let sts = json!({"metadata": {"name": "db"}, "spec": {"volumeClaimTemplates": [
            {"metadata": {"name": "data"}}, {"metadata": {"name": "wal"}},
        ]}});
        let pod = |name: &str, volumes: Value| json!({"metadata": {"name": name}, "spec": {"volumes": volumes}});
        let pods = [
            pod("db-10", json!([])),
            // Its volume names the claim (a claim adopted under another name).
            pod("db-2", json!([{"name": "data", "persistentVolumeClaim": {"claimName": "restored"}}])),
            // Not a replica of this StatefulSet.
            pod("db-backup-1", json!([])),
            pod("db-x", json!([])),
            pod("dbx-0", json!([])),
        ];
        let claims = replica_claims(&sts, &pods);
        let names = |t: usize| claims[t].1.iter().map(|r| r.claim.as_str()).collect::<Vec<_>>();
        assert_eq!((claims[0].0.as_str(), claims[1].0.as_str()), ("data", "wal"));
        assert_eq!(names(0), ["restored", "data-db-10"]);
        assert_eq!(names(1), ["wal-db-2", "wal-db-10"]);
        assert_eq!(claims[0].1[1].pod, "db-10");
        // No templates: nothing to chart.
        assert!(replica_claims(&json!({"metadata": {"name": "db"}}), &pods).is_empty());
    }

    #[test]
    fn the_queries_select_the_claims_of_one_namespace() {
        let (used, size) = queries("a", &["data-db-0".into(), "x.y".into()]);
        assert_eq!(
            used,
            r#"max by (persistentvolumeclaim) (kubelet_volume_stats_used_bytes{namespace="a",persistentvolumeclaim=~"data-db-0|x\\.y"})"#
        );
        assert!(size.contains("kubelet_volume_stats_capacity_bytes{namespace=\"a\""));
    }

    #[test]
    fn each_claim_gets_its_series_and_its_last_reported_size() {
        let claims: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let used = HashMap::from([
            ("a".to_string(), vec![(30, 3.0), (15, 1.0), (45, f64::NAN)]),
            ("b".to_string(), vec![(15, 5.0)]),
            ("other".to_string(), vec![(15, 9.0)]),
        ]);
        let size = HashMap::from([
            ("a".to_string(), vec![(15, 100.0), (30, 200.0)]),
            ("b".to_string(), vec![(15, 0.0)]),
            ("c".to_string(), vec![(15, 50.0)]),
        ]);
        let m = measured(&claims, &used, &size);
        assert_eq!(m["a"], Measured { used: vec![(15, 1.0), (30, 3.0)], reported: Some(200.0) });
        // A size of 0 is none reported.
        assert_eq!(m["b"].reported, None);
        assert_eq!(m["c"], Measured { used: vec![], reported: Some(50.0) });
        // Nothing for d: its volume reports nothing. Nobody asked for "other".
        assert_eq!(m.keys().collect::<Vec<_>>(), ["a", "b", "c"]);
    }

    #[test]
    fn a_volume_of_its_own_has_its_size_as_the_limit() {
        // A TopoLVM volume: its filesystem is a little under the claim's 10Gi.
        let l = limit(Some(9.8 * GI), Some(&claim(Some("10Gi"), Some("10Gi"))));
        assert_eq!(l, Limit { line: Some(Line::Capacity(9.8 * GI)), note: None });
        assert_eq!(l.capacity(), Some(9.8 * GI));
        // Rounded up by the provisioner (10G asked, 10Gi given), or expanded since.
        assert_eq!(limit(Some(10.0 * GI), Some(&claim(Some("10G"), Some("10G")))).capacity(), Some(10.0 * GI));
        assert_eq!(limit(Some(20.0 * GI), Some(&claim(Some("20Gi"), Some("10Gi")))).capacity(), Some(20.0 * GI));
        // Bound but no status capacity yet: its request is its size.
        assert_eq!(limit(Some(GI), Some(&claim(None, Some("1Gi")))).capacity(), Some(GI));
    }

    #[test]
    fn a_shared_filesystems_size_is_not_the_limit() {
        // A directory on a node's 200Gi disk, for a claim of 5Gi.
        let l = limit(Some(200.0 * GI), Some(&claim(Some("5Gi"), Some("5Gi"))));
        assert_eq!(l, Limit { line: Some(Line::Requested(5.0 * GI)), note: Some(Note::Shared(200.0 * GI)) });
        assert_eq!(l.capacity(), None);
    }

    #[test]
    fn without_a_reported_size_only_the_request_is_drawn() {
        let l = limit(None, Some(&claim(Some("5Gi"), Some("5Gi"))));
        assert_eq!(l, Limit { line: Some(Line::Requested(5.0 * GI)), note: Some(Note::NotReported) });
        assert_eq!(limit(Some(0.0), Some(&claim(None, None))), Limit { line: None, note: Some(Note::NotReported) });
        // A claim that couldn't be read: no line, the size reported unchecked.
        assert_eq!(limit(Some(GI), None), Limit { line: None, note: Some(Note::Unchecked(GI)) });
        assert_eq!(limit(None, None), Limit { line: None, note: Some(Note::NotReported) });
        // A claim without any size: the reported one can't be checked.
        assert_eq!(limit(Some(GI), Some(&claim(None, None))), Limit { line: None, note: Some(Note::Unchecked(GI)) });
    }

    #[test]
    fn charts_of_several_claims_keep_their_common_times() {
        let rows = common_times(&[vec![(1, 1.0), (2, 2.0), (3, 3.0)], vec![(2, 20.0), (3, 30.0), (4, 40.0)]]);
        assert_eq!(rows, vec![(2, vec![2.0, 20.0]), (3, vec![3.0, 30.0])]);
        assert!(common_times(&[]).is_empty());
        assert!(common_times(&[vec![(1, 1.0)], vec![(2, 1.0)]]).is_empty());
    }

    proptest! {
        /// Whatever the sizes, a capacity line is drawn only at the size reported and only when
        /// it is no more than `OWN_UP_TO` times the claim's; any other line is the request, and
        /// then a note says why.
        #[test]
        fn the_capacity_line_is_never_over_the_claims_size(
            reported in proptest::option::of(0.0..1e13f64),
            capacity in proptest::option::of(1u64..10_000),
            requested in proptest::option::of(1u64..10_000),
        ) {
            let c = claim(capacity.map(|c| format!("{c}Mi")).as_deref(), requested.map(|r| format!("{r}Mi")).as_deref());
            let l = limit(reported, Some(&c));
            let size = capacity.or(requested).map(|m| m as f64 * 1024.0 * 1024.0);
            match l.line {
                Some(Line::Capacity(cap)) => {
                    prop_assert_eq!(Some(cap), reported);
                    prop_assert!(cap <= size.unwrap() * OWN_UP_TO);
                    prop_assert!(l.note.is_none());
                }
                Some(Line::Requested(r)) => {
                    prop_assert_eq!(Some(r), requested.map(|m| m as f64 * 1024.0 * 1024.0));
                    prop_assert!(l.note.is_some());
                }
                None => {
                    prop_assert!(requested.is_none());
                    prop_assert!(l.note.is_some());
                }
            }
        }
    }
}
