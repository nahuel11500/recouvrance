//! Usage history from the cluster's Prometheus, read through the API server's
//! service proxy (so it works wherever `kubectl` does, with no port-forward).

use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use k8s_openapi::api::core::v1::Service;
use kube::{Api, Client, api::ListParams};

use crate::k8s::run;

/// A lookup: the target found (or not), and when.
pub(crate) type Lookup = (Option<String>, Instant);

/// `namespace/service:port`, found once per cluster (keyed by context).
static FOUND: LazyLock<Mutex<HashMap<String, Lookup>>> = LazyLock::new(Default::default);

/// "No Prometheus" is asked again after this long: one may have been installed since.
const RETRY_MISSING: Duration = Duration::from_secs(300);

/// A cached lookup, unless it found nothing and is old enough to try again.
pub(crate) fn cached(entry: Option<&Lookup>, now: Instant) -> Option<Option<String>> {
    match entry? {
        (None, at) if now.duration_since(*at) >= RETRY_MISSING => None,
        (found, _) => Some(found.clone()),
    }
}

/// Service names that usually serve the Prometheus query API, best first.
const CANDIDATES: [&str; 10] = [
    "kube-prometheus-stack-prometheus",
    "prometheus-operated",
    "prometheus-k8s",
    "prometheus-server",
    "prometheus",
    "vmselect",
    "thanos-query",
    "victoria-metrics-single-server",
    "vmsingle",
    "victoria-metrics",
];

async fn find(client: Client) -> Result<Option<String>> {
    let api: Api<Service> = Api::all(client);
    let list = api.list_metadata(&ListParams::default()).await?;
    let mut best: Option<(usize, String)> = None;
    for s in list.items {
        let (Some(name), Some(ns)) = (s.metadata.name.clone(), s.metadata.namespace) else { continue };
        let Some(rank) = CANDIDATES.iter().position(|c| name == *c || name.ends_with(&format!("-{c}"))) else {
            continue;
        };
        if best.as_ref().is_none_or(|(r, _)| rank < *r) {
            best = Some((rank, format!("{ns}/{name}")));
        }
    }
    let Some((_, target)) = best else { return Ok(None) };
    // Port: 9090 for Prometheus, 8481/8428 for VictoriaMetrics, 9090 for Thanos query too.
    let (ns, name) = target.split_once('/').unwrap_or_default();
    let svc = Api::<Service>::namespaced(api_client(&api), ns).get(name).await?;
    let ports: Vec<i32> = svc.spec.and_then(|s| s.ports).unwrap_or_default().iter().map(|p| p.port).collect();
    let port = [9090, 8481, 8428, 10902, 80]
        .into_iter()
        .find(|p| ports.contains(p))
        .or(ports.first().copied())
        .unwrap_or(9090);
    // VictoriaMetrics cluster: vmselect serves the Prometheus API under /select/<tenant>/prometheus.
    let prefix = if name.contains("vmselect") { "/select/0/prometheus" } else { "" };
    Ok(Some(format!("{ns}/{name}:{port}{prefix}")))
}

fn api_client(api: &Api<Service>) -> Client {
    api.clone().into_client()
}

/// The Prometheus service for this cluster, if any (cached; `override_target`
/// from settings wins).
pub async fn target(context: &str, client: Client) -> Result<Option<String>> {
    if !crate::settings::metrics_on(context) {
        return Ok(None);
    }
    if let Some(t) = crate::settings::get().prometheus.get(context).filter(|t| !t.is_empty()) {
        return Ok(Some(t.clone()));
    }
    let hit = cached(FOUND.lock().unwrap().get(context), Instant::now());
    if let Some(found) = hit {
        return Ok(found);
    }
    let found = run(find(client)).await?;
    FOUND.lock().unwrap().insert(context.to_string(), (found.clone(), Instant::now()));
    Ok(found)
}

/// One series from a range query: (unix seconds, value).
pub type Series = Vec<(i64, f64)>;

/// Points of several series added up by time, in time order.
fn sum_series(all: impl IntoIterator<Item = (i64, f64)>) -> Series {
    let mut by_time: BTreeMap<i64, f64> = BTreeMap::new();
    for (t, val) in all {
        *by_time.entry(t).or_default() += val;
    }
    by_time.into_iter().collect()
}

/// Two series charted side by side, kept to the times both have, so their x-axis labels
/// read the same times (memory often has a point CPU's rate has not, or the other way).
/// When they share no time (one is empty), both as they are.
pub fn same_times(a: &[(i64, f64)], b: &[(i64, f64)]) -> (Series, Series) {
    let times = |s: &[(i64, f64)]| s.iter().map(|p| p.0).collect::<std::collections::HashSet<i64>>();
    let (ta, tb) = (times(a), times(b));
    if ta.is_disjoint(&tb) {
        return (a.to_vec(), b.to_vec());
    }
    let keep = |s: &[(i64, f64)], other: &std::collections::HashSet<i64>| -> Series {
        s.iter().filter(|p| other.contains(&p.0)).copied().collect()
    };
    (keep(a, &tb), keep(b, &ta))
}

/// The end of a range query: now, on a 15 s grid. Every step is a multiple of 15 s, so
/// queries sent together (CPU and memory) land their points on the same times.
fn range_end(now: i64) -> i64 {
    now - now.rem_euclid(15)
}

/// `query_range` over the last `minutes`, summed into one series.
pub async fn range(client: Client, target: String, promql: String, minutes: i64, step_secs: i64) -> Result<Series> {
    let all = range_by(client, target, promql, minutes, step_secs, "").await?;
    Ok(sum_series(all.into_values().flatten()))
}

/// `query_range` keeping one series per value of `label` (summed when several share it).
pub async fn range_by(
    client: Client,
    target: String,
    promql: String,
    minutes: i64,
    step_secs: i64,
    label: &str,
) -> Result<HashMap<String, Series>> {
    let label = label.to_string();
    run(async move {
        let end = range_end(jiff::Timestamp::now().as_second());
        let start = end - minutes * 60;
        let mut q = form_urlencoded(&[
            ("query", &promql),
            ("start", &start.to_string()),
            ("end", &end.to_string()),
            ("step", &step_secs.to_string()),
        ]);
        q.insert(0, '?');
        let text = get_text(client, &target, format!("/api/v1/query_range{q}")).await?;
        let v: serde_json::Value = serde_json::from_str(&text)?;
        if v["status"] != "success" {
            bail!("prometheus: {}", v["error"].as_str().unwrap_or("query failed"));
        }
        let mut points: HashMap<String, Vec<(i64, f64)>> = HashMap::new();
        for r in v["data"]["result"].as_array().into_iter().flatten() {
            let key = r["metric"][label.as_str()].as_str().unwrap_or_default().to_string();
            let series = points.entry(key).or_default();
            for p in r["values"].as_array().into_iter().flatten() {
                let t = p[0].as_f64().unwrap_or(0.0) as i64;
                let val: f64 = p[1].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                series.push((t, val));
            }
        }
        Ok(points.into_iter().map(|(k, p)| (k, sum_series(p))).collect())
    })
    .await
}

/// How long an instant query may take: a scan waits for it.
const INSTANT_WAIT: Duration = Duration::from_secs(10);

/// One series of an instant query: its labels and its value.
pub type Sample = (BTreeMap<String, String>, f64);

/// An instant query (`/api/v1/query`): each series' labels and value now.
pub async fn instant(client: Client, target: String, promql: String) -> Result<Vec<Sample>> {
    run(async move {
        let q = form_urlencoded(&[("query", &promql)]);
        let read = get_text(client, &target, format!("/api/v1/query?{q}"));
        let text = tokio::time::timeout(INSTANT_WAIT, read).await.map_err(|_| anyhow::anyhow!("timed out"))??;
        parse_vector(&text)
    })
    .await
}

/// GET `path` (with its query) from the target, through the API server or straight.
pub(crate) async fn get_text(client: Client, target: &str, path: String) -> Result<String> {
    match proxy_path(target)? {
        Some(base) => {
            let req = http::Request::get(format!("{base}{path}")).body(Vec::new())?;
            Ok(client.request_text(req).await?)
        }
        None => crate::assistant::get_url(format!("{}{path}", target.trim_end_matches('/'))).await,
    }
}

/// An instant query's answer, when it is a vector.
fn parse_vector(text: &str) -> Result<Vec<Sample>> {
    let v: serde_json::Value = serde_json::from_str(text)?;
    if v["status"] != "success" {
        bail!("prometheus: {}", v["error"].as_str().unwrap_or("query failed"));
    }
    Ok(v["data"]["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let labels = r["metric"]
                .as_object()?
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect();
            Some((labels, r["value"][1].as_str()?.parse().ok()?))
        })
        .collect())
}

/// CPU (millicores) and memory (bytes) of each container of a pod over the last `minutes`.
pub async fn container_usage(
    client: Client,
    target: String,
    ns: &str,
    pod: &str,
    minutes: i64,
) -> Result<HashMap<String, (Series, Series)>> {
    let sel = format!(r#"namespace="{ns}",pod="{pod}",container!="",container!="POD""#);
    let step = (minutes * 60 / 120).max(15);
    let cpu = range_by(
        client.clone(),
        target.clone(),
        format!("sum by (container) (rate(container_cpu_usage_seconds_total{{{sel}}}[{}s]))", step.max(300)),
        minutes,
        step,
        "container",
    );
    let mem = range_by(
        client,
        target,
        format!("sum by (container) (container_memory_working_set_bytes{{{sel}}})"),
        minutes,
        step,
        "container",
    );
    let (cpu, mem) = futures::join!(cpu, mem);
    let (cpu, mut mem) = (cpu?, mem?);
    let mut out = HashMap::new();
    for (name, c) in cpu {
        let m = mem.remove(&name).unwrap_or_default();
        out.insert(name, (c.into_iter().map(|(t, v)| (t, v * 1000.0)).collect(), m));
    }
    for (name, m) in mem {
        out.insert(name, (Vec::new(), m));
    }
    Ok(out)
}

/// The API server proxy path for `namespace/service:port[/path]` (VictoriaMetrics
/// vmselect needs `/select/0/prometheus`); None for a direct `http(s)://` URL.
pub fn proxy_path(target: &str) -> Result<Option<String>> {
    if target.starts_with("http://") || target.starts_with("https://") {
        return Ok(None);
    }
    let (ns, rest) = target.split_once('/').context("target is namespace/service:port[/path] or an http(s) URL")?;
    let (svc, prefix) = match rest.split_once('/') {
        Some((svc, p)) => (svc, format!("/{}", p.trim_end_matches('/'))),
        None => (rest, String::new()),
    };
    Ok(Some(format!("/api/v1/namespaces/{ns}/services/{svc}/proxy{prefix}")))
}

pub(crate) fn form_urlencoded(pairs: &[(&str, &str)]) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

/// Pods a workload's usage charts cover at most: each name goes in the query URL.
pub const MAX_CHART_PODS: usize = 300;

/// A pod that has finished: Succeeded, or Failed (evicted pods are). It uses nothing now.
pub fn finished(pod: &serde_json::Value) -> bool {
    matches!(pod.pointer("/status/phase").and_then(|v| v.as_str()), Some("Succeeded" | "Failed"))
}

/// The pods a workload's charts measure, and of how many: those not finished, so a Job's
/// past runs don't add to its request line. When all have finished (a completed Job), all of
/// them, so its history still shows.
pub fn chart_pods(pods: &[serde_json::Value]) -> (Vec<&serde_json::Value>, usize) {
    let live: Vec<&serde_json::Value> = pods.iter().filter(|p| !finished(p)).collect();
    let mut chosen = if live.is_empty() { pods.iter().collect() } else { live };
    let total = chosen.len();
    chosen.truncate(MAX_CHART_PODS);
    (chosen, total)
}

/// A regex matching exactly these pod names, escaped for a PromQL string (`pod=~"…"`).
pub fn pods_regex(pods: &[String]) -> String {
    pods.iter().map(|p| regex::escape(p).replace('\\', "\\\\")).collect::<Vec<_>>().join("|")
}

/// CPU (cores) and memory (bytes) of a set of pods over the last `minutes`.
pub async fn pod_usage(
    client: Client,
    target: String,
    ns: &str,
    pods: &[String],
    minutes: i64,
) -> Result<(Series, Series)> {
    let sel = format!(r#"namespace="{ns}",pod=~"{}","#, pods_regex(pods));
    usage(client, target, &sel, minutes).await
}

/// CPU (cores) and memory (bytes) used by every container in the cluster.
pub async fn cluster_usage(client: Client, target: String, minutes: i64) -> Result<(Series, Series)> {
    usage(client, target, "", minutes).await
}

/// CPU (cores) and memory (bytes) used by all containers on a node.
pub async fn node_usage(client: Client, target: String, node: &str, minutes: i64) -> Result<(Series, Series)> {
    usage(client, target, &format!(r#"node="{node}","#), minutes).await
}

/// CPU and memory of the containers `matchers` picks (`label="value",` terms, each with its
/// comma, or nothing for all), over the last `minutes`: about 120 points.
async fn usage(client: Client, target: String, matchers: &str, minutes: i64) -> Result<(Series, Series)> {
    let step = (minutes * 60 / 120).max(15);
    let (cpu, mem) = usage_queries(matchers, step);
    let cpu = range(client.clone(), target.clone(), cpu, minutes, step);
    let mem = range(client, target, mem, minutes, step);
    let (cpu, mem) = futures::join!(cpu, mem);
    Ok((cpu?, mem?))
}

/// The CPU (a rate over at least 5 minutes, so a sparse scrape still draws a line) and
/// working-set memory queries, the pause container and pod-level series left out.
fn usage_queries(matchers: &str, step: i64) -> (String, String) {
    let sel = format!(r#"{matchers}container!="",container!="POD""#);
    (
        format!("sum(rate(container_cpu_usage_seconds_total{{{sel}}}[{}s]))", step.max(300)),
        format!("sum(container_memory_working_set_bytes{{{sel}}})"),
    )
}

/// GPU use from NVIDIA's DCGM exporter: average utilization (%), memory used and total (bytes),
/// and how many GPUs were seen.
#[derive(Clone, Debug, Default)]
pub struct GpuUsage {
    pub util: Series,
    pub mem: Series,
    pub mem_total: Option<f64>,
    pub gpus: usize,
}

/// What GPU metrics are about: some pods, a node, or the whole cluster.
pub enum GpuScope<'a> {
    Pods { ns: &'a str, pods: &'a [String] },
    Node(&'a str),
    Cluster,
}

/// DCGM selectors for a scope. The pod using a GPU is `exported_namespace`/`exported_pod` when
/// Prometheus scrapes the exporter as a target (the usual ServiceMonitor), or `namespace`/`pod`
/// with honorLabels; nodes are `hostname` (or `Hostname`, `node`, `kubernetes_node`).
pub fn gpu_selectors(scope: &GpuScope) -> Vec<String> {
    match scope {
        GpuScope::Pods { ns, pods } => {
            let re = pods_regex(pods);
            // Without honorLabels, namespace/pod name the exporter itself, never a workload.
            vec![
                format!(r#"exported_namespace="{ns}",exported_pod=~"{re}""#),
                format!(r#"namespace="{ns}",pod=~"{re}",container!="nvidia-dcgm-exporter""#),
            ]
        }
        GpuScope::Node(node) => vec![
            format!(r#"hostname="{node}""#),
            format!(r#"Hostname="{node}""#),
            format!(r#"node="{node}""#),
            format!(r#"kubernetes_node="{node}""#),
        ],
        GpuScope::Cluster => vec![String::new()],
    }
}

/// `agg(metric{sel1}) or agg(metric{sel2})…`: the first label scheme that has data wins.
fn gpu_query(agg: &str, metric: &str, selectors: &[String]) -> String {
    selectors.iter().map(|sel| format!("{agg}({metric}{{{sel}}})")).collect::<Vec<_>>().join(" or ")
}

/// GPU history for a scope; None when there is no GPU data (no GPUs, or no DCGM exporter).
pub async fn gpu_usage(client: Client, target: String, scope: GpuScope<'_>, minutes: i64) -> Option<GpuUsage> {
    let sel = gpu_selectors(&scope);
    let step = (minutes * 60 / 120).max(15);
    let util = range(client.clone(), target.clone(), gpu_query("avg", "DCGM_FI_DEV_GPU_UTIL", &sel), minutes, step);
    let used = range(client.clone(), target.clone(), gpu_query("sum", "DCGM_FI_DEV_FB_USED", &sel), minutes, step);
    let free = range(client.clone(), target.clone(), gpu_query("sum", "DCGM_FI_DEV_FB_FREE", &sel), minutes, step);
    let count = range(client, target, gpu_query("count", "DCGM_FI_DEV_GPU_UTIL", &sel), minutes, step);
    let (util, used, free, count) = futures::join!(util, used, free, count);
    let util = util.ok()?;
    if util.is_empty() {
        return None;
    }
    // DCGM reports framebuffer memory in MiB.
    let mib = |s: Series| s.into_iter().map(|(t, v)| (t, v * 1024.0 * 1024.0)).collect::<Series>();
    let mem = mib(used.unwrap_or_default());
    let mem_total = match (mem.last(), free.ok().and_then(|f| f.last().copied())) {
        (Some((_, u)), Some((_, f))) => Some(u + f * 1024.0 * 1024.0),
        _ => None,
    };
    let gpus = count.ok().and_then(|c| c.last().map(|(_, n)| *n as usize)).unwrap_or(0);
    Some(GpuUsage { util, mem, mem_total, gpus })
}

#[cfg(test)]
mod gpu_tests {
    #[test]
    fn queries() {
        use super::{GpuScope, gpu_query, gpu_selectors};
        let pods = ["trainer".to_string()];
        let sel = gpu_selectors(&GpuScope::Pods { ns: "ml", pods: &pods });
        assert_eq!(
            gpu_query("avg", "DCGM_FI_DEV_GPU_UTIL", &sel),
            r#"avg(DCGM_FI_DEV_GPU_UTIL{exported_namespace="ml",exported_pod=~"trainer"}) or avg(DCGM_FI_DEV_GPU_UTIL{namespace="ml",pod=~"trainer",container!="nvidia-dcgm-exporter"})"#
        );
        assert_eq!(
            gpu_query("sum", "DCGM_FI_DEV_FB_USED", &gpu_selectors(&GpuScope::Cluster)),
            "sum(DCGM_FI_DEV_FB_USED{})"
        );
    }
}

#[cfg(test)]
mod target_tests {
    #[test]
    fn targets() {
        use super::proxy_path;
        assert_eq!(
            proxy_path("monitoring/prom:9090").unwrap().unwrap(),
            "/api/v1/namespaces/monitoring/services/prom:9090/proxy"
        );
        assert_eq!(
            proxy_path("vm/vmselect:8481/select/0/prometheus/").unwrap().unwrap(),
            "/api/v1/namespaces/vm/services/vmselect:8481/proxy/select/0/prometheus"
        );
        assert!(proxy_path("https://vm.example/select/0/prometheus").unwrap().is_none());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_an_instant_vector() {
        let text = r#"{"status":"success","data":{"resultType":"vector","result":[
            {"metric":{"namespace":"a","persistentvolumeclaim":"data"},"value":[1700000000.1,"0.93"]},
            {"metric":{},"value":[1700000000.1,"1"]},
            {"metric":{"namespace":"b"},"value":[1700000000.1,"not a number"]}
        ]}}"#;
        let v = super::parse_vector(text).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].0["persistentvolumeclaim"].as_str(), v[0].1), ("data", 0.93));
        assert!(v[1].0.is_empty());
        let failed = super::parse_vector(r#"{"status":"error","error":"bad query"}"#).unwrap_err();
        assert_eq!(failed.to_string(), "prometheus: bad query");
    }

    #[test]
    fn usage_queries_pick_the_containers_asked() {
        let (cpu, mem) = super::usage_queries(r#"node="n1","#, 30);
        assert_eq!(
            cpu,
            r#"sum(rate(container_cpu_usage_seconds_total{node="n1",container!="",container!="POD"}[300s]))"#
        );
        assert_eq!(mem, r#"sum(container_memory_working_set_bytes{node="n1",container!="",container!="POD"})"#);
        let (cpu, _) = super::usage_queries("", 600);
        assert_eq!(cpu, r#"sum(rate(container_cpu_usage_seconds_total{container!="",container!="POD"}[600s]))"#);
    }

    use std::time::{Duration, Instant};

    #[test]
    fn sums_series_by_time() {
        let summed = super::sum_series([(30, 1.0), (10, 2.0), (30, 0.5), (20, 4.0), (10, 1.0)]);
        assert_eq!(summed, [(10, 3.0), (20, 4.0), (30, 1.5)]);
        assert!(super::sum_series([]).is_empty());
    }

    #[test]
    fn side_by_side_series_share_their_times() {
        let cpu = [(15, 1.0), (30, 2.0), (45, 3.0), (60, 4.0)];
        let mem = [(0, 9.0), (15, 8.0), (45, 7.0), (60, 6.0), (75, 5.0)];
        let (c, m) = super::same_times(&cpu, &mem);
        assert_eq!(c, [(15, 1.0), (45, 3.0), (60, 4.0)]);
        assert_eq!(m, [(15, 8.0), (45, 7.0), (60, 6.0)]);
        // Nothing in common (one empty): left as they are, not both emptied.
        let (c, m) = super::same_times(&cpu, &[]);
        assert_eq!((c.as_slice(), m.as_slice()), (&cpu[..], &[][..]));
        let (c, m) = super::same_times(&cpu, &[(16, 1.0)]);
        assert_eq!((c.as_slice(), m.as_slice()), (&cpu[..], &[(16, 1.0)][..]));
    }

    #[test]
    fn range_queries_end_on_a_shared_grid() {
        for now in [0, 1, 14, 15, 1_700_000_007, 1_700_000_014] {
            let end = super::range_end(now);
            assert!(end <= now && now - end < 15 && end % 15 == 0, "{now} -> {end}");
        }
        // Every step the charts use is a multiple of the grid.
        for minutes in [15, 60, 360, 1440, 10080] {
            assert_eq!((minutes * 60 / 120).max(15) % 15, 0, "{minutes}");
        }
    }

    #[test]
    fn missing_prometheus_is_retried() {
        let start = Instant::now();
        let later = start + super::RETRY_MISSING + Duration::from_secs(1);
        let found = (Some("monitoring/prom:9090".to_string()), start);
        let missing = (None, start);
        assert_eq!(super::cached(None, start), None, "never looked up");
        assert_eq!(super::cached(Some(&found), later), Some(Some("monitoring/prom:9090".into())), "found: kept");
        assert_eq!(super::cached(Some(&missing), start), Some(None), "missing: cached for a while");
        assert_eq!(super::cached(Some(&missing), later), None, "missing: asked again later");
    }

    #[test]
    fn encodes_queries() {
        assert_eq!(super::form_urlencoded(&[("query", r#"sum(x{a="b"})"#)]), "query=sum%28x%7Ba%3D%22b%22%7D%29");
        assert_eq!(super::pods_regex(&["a.b".into(), "c".into()]), r"a\\.b|c");
    }

    #[test]
    fn charts_leave_out_finished_pods() {
        let pod = |name: &str, phase: &str| serde_json::json!({"metadata": {"name": name}, "status": {"phase": phase}});
        let names = |pods: &[&serde_json::Value]| -> Vec<String> {
            pods.iter().map(|p| p["metadata"]["name"].as_str().unwrap_or_default().to_string()).collect()
        };
        // A Job on its third run: the two finished runs (one evicted) are not charted.
        let pods = [pod("a", "Succeeded"), pod("b", "Failed"), pod("c", "Running"), pod("d", "Pending")];
        let (charted, total) = super::chart_pods(&pods);
        assert_eq!((names(&charted), total), (vec!["c".to_string(), "d".to_string()], 2));
        // All finished: their history still shows.
        let (charted, total) = super::chart_pods(&pods[..2]);
        assert_eq!((charted.len(), total), (2, 2));
        // Capped at what fits in the query.
        let many: Vec<_> = (0..super::MAX_CHART_PODS + 5).map(|i| pod(&format!("p{i}"), "Running")).collect();
        let (charted, total) = super::chart_pods(&many);
        assert_eq!((charted.len(), total), (super::MAX_CHART_PODS, super::MAX_CHART_PODS + 5));
    }
}

#[cfg(test)]
mod query_tests {
    use serde_json::{Value, json};

    use crate::k8s::fake_api::{FakeApi, list, refused};

    const PROXY: &str = "/api/v1/namespaces/obs/services/prom:9090/proxy";

    /// A matrix answer: one series per (labels, points).
    fn matrix(series: &[(Value, &[(i64, &str)])]) -> (u16, Value) {
        let result: Vec<Value> = series
            .iter()
            .map(|(metric, points)| json!({"metric": metric, "values": points.iter().map(|(t, v)| json!([t, v])).collect::<Vec<_>>()}))
            .collect();
        (200, json!({"status": "success", "data": {"resultType": "matrix", "result": result}}))
    }

    /// A Prometheus answering CPU, memory and GPU range queries, and an instant one.
    fn prometheus() -> FakeApi {
        FakeApi::by_query(|path, query| {
            let Some(api) = path.strip_prefix(PROXY) else { return refused(404) };
            match api {
                "/api/v1/query" => (
                    200,
                    json!({"status": "success", "data": {"resultType": "vector",
                    "result": [{"metric": {"pod": "web-1"}, "value": [1, "2.5"]}]}}),
                ),
                "/api/v1/query_range" if query.contains("container_cpu_usage") => matrix(&[
                    (json!({"container": "app"}), &[(60, "0.5"), (120, "0.25")]),
                    (json!({"container": "proxy"}), &[(60, "0.125")]),
                ]),
                "/api/v1/query_range" if query.contains("container_memory_working_set") => matrix(&[
                    (json!({"container": "app"}), &[(60, "100")]),
                    (json!({"container": "init"}), &[(60, "7")]),
                ]),
                "/api/v1/query_range" if query.contains("avg%28DCGM_FI_DEV_GPU_UTIL") => {
                    matrix(&[(json!({}), &[(60, "40")])])
                }
                "/api/v1/query_range" if query.contains("count%28DCGM_FI_DEV_GPU_UTIL") => {
                    matrix(&[(json!({}), &[(60, "2")])])
                }
                "/api/v1/query_range" if query.contains("DCGM_FI_DEV_FB_USED") => {
                    matrix(&[(json!({}), &[(60, "100")])])
                }
                "/api/v1/query_range" if query.contains("DCGM_FI_DEV_FB_FREE") => matrix(&[(json!({}), &[(60, "50")])]),
                "/api/v1/query_range" if query.contains("broken") => {
                    (200, json!({"status": "error", "error": "parse error"}))
                }
                _ => refused(404),
            }
        })
    }

    /// A query's parameter, as asked.
    fn param(asked: &str, name: &str) -> String {
        let query = asked.split_once('?').map_or("", |q| q.1);
        query.split('&').find_map(|p| p.strip_prefix(&format!("{name}="))).unwrap_or_default().to_string()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_range_asks_for_its_minutes_and_adds_up_its_series() {
        let api = prometheus();
        let target = "obs/prom:9090".to_string();
        let cpu = r#"sum by (container) (rate(container_cpu_usage_seconds_total{}[5m]))"#.to_string();
        let by = super::range_by(api.client(), target.clone(), cpu.clone(), 30, 15, "container").await.unwrap();
        assert_eq!(by["app"], [(60, 0.5), (120, 0.25)]);
        assert_eq!(by["proxy"], [(60, 0.125)]);
        let asked = api.urls();
        let (start, end): (i64, i64) =
            (param(&asked[0], "start").parse().unwrap(), param(&asked[0], "end").parse().unwrap());
        assert_eq!(end - start, 30 * 60);
        assert_eq!(end % 15, 0);
        assert_eq!(param(&asked[0], "step"), "15");
        assert_eq!(super::range(api.client(), target.clone(), cpu, 30, 15).await.unwrap(), [(60, 0.625), (120, 0.25)]);
        let failed = super::range(api.client(), target.clone(), "broken".into(), 30, 15).await.unwrap_err();
        assert!(failed.to_string().contains("parse error"), "{failed}");
        let samples = super::instant(api.client(), target, "up".into()).await.unwrap();
        assert_eq!(samples.len(), 1);
        assert_eq!((samples[0].0["pod"].as_str(), samples[0].1), ("web-1", 2.5));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pod_s_containers_in_millicores_and_bytes() {
        let api = prometheus();
        let usage = super::container_usage(api.client(), "obs/prom:9090".into(), "shop", "web-1", 60).await.unwrap();
        assert_eq!(usage["app"], (vec![(60, 500.0), (120, 250.0)], vec![(60, 100.0)]));
        assert_eq!(usage["proxy"], (vec![(60, 125.0)], vec![]));
        // Memory only: an init container that ran a moment.
        assert_eq!(usage["init"], (vec![], vec![(60, 7.0)]));
        // About 120 points over the hour: a step of 30 s.
        assert!(api.urls().iter().all(|a| param(a, "step") == "30"), "{:?}", api.urls());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn usage_of_pods_a_node_and_the_cluster() {
        let api = prometheus();
        let target = || "obs/prom:9090".to_string();
        let expected = (vec![(60, 0.625), (120, 0.25)], vec![(60, 107.0)]);
        assert_eq!(super::node_usage(api.client(), target(), "n1", 120).await.unwrap(), expected);
        assert!(
            api.urls().iter().all(|a| param(a, "step") == "60" && a.contains("node%3D%22n1%22")),
            "{:?}",
            api.urls()
        );
        assert_eq!(super::cluster_usage(api.client(), target(), 120).await.unwrap(), expected);
        let pods = ["web-1".to_string()];
        assert_eq!(super::pod_usage(api.client(), target(), "shop", &pods, 120).await.unwrap(), expected);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn gpu_memory_in_bytes_with_its_total() {
        let api = prometheus();
        let gpu = super::gpu_usage(api.client(), "obs/prom:9090".into(), super::GpuScope::Cluster, 60).await.unwrap();
        let mib = 1024.0 * 1024.0;
        assert_eq!(gpu.util, [(60, 40.0)]);
        assert_eq!(gpu.mem, [(60, 100.0 * mib)]);
        assert_eq!(gpu.mem_total, Some(150.0 * mib));
        assert_eq!(gpu.gpus, 2);
    }

    /// A cluster with Services named like Prometheus servers.
    fn services(names: &'static [(&'static str, &'static str)]) -> FakeApi {
        FakeApi::by_path(move |path| match path {
            "/api/v1/services" => {
                list(names.iter().map(|(ns, name)| json!({"metadata": {"name": name, "namespace": ns}})).collect())
            }
            p => {
                let Some((ns, name)) = p.strip_prefix("/api/v1/namespaces/").and_then(|r| r.split_once("/services/"))
                else {
                    return refused(404);
                };
                (
                    200,
                    json!({"apiVersion": "v1", "kind": "Service", "metadata": {"name": name, "namespace": ns},
                    "spec": {"ports": [{"port": 8080}, {"port": 9090}]}}),
                )
            }
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_best_known_prometheus_is_found() {
        let found = |names: &'static [(&'static str, &'static str)]| async move {
            super::find(services(names).client()).await.unwrap()
        };
        assert_eq!(
            found(&[
                ("a", "prometheus-server"),
                ("obs", "x-kube-prometheus-stack-prometheus"),
                ("b", "prometheus-adapter")
            ])
            .await,
            Some("obs/x-kube-prometheus-stack-prometheus:9090".to_string())
        );
        // Of two as good, the first listed.
        assert_eq!(
            found(&[("a", "prometheus-operated"), ("b", "prometheus-operated")]).await,
            Some("a/prometheus-operated:9090".to_string())
        );
        assert_eq!(found(&[("b", "prometheus-adapter"), ("c", "grafana")]).await, None);
        // Found once a cluster, by its context.
        let api = services(&[("mon", "prometheus")]);
        assert_eq!(
            super::target("prom-test-found", api.client()).await.unwrap(),
            Some("mon/prometheus:9090".to_string())
        );
        assert_eq!(
            super::target("prom-test-found", api.client()).await.unwrap(),
            Some("mon/prometheus:9090".to_string())
        );
        assert_eq!(api.paths().iter().filter(|p| *p == "/api/v1/services").count(), 1);
    }
}
