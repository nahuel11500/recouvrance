//! The Jobs card's CronJobs beyond their health in the tree: each one's schedule in words,
//! whether it is suspended, late or failing, and when it runs next. Read from their live
//! state in Argo CD's managed resources (what the Sync diff is made of), and judged as the
//! Problems scan judges them (`problems::cronjobs`), so both count the same ones.

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;

use super::Node;
use crate::cron::Cron;
use crate::json::arr_at as arr;
use crate::k8s::argo::diagnosis::span_text;
use crate::problems::cronjobs::{LeanCronJob, Verdict, verdict};
use crate::status::Tone;

/// What the live state of a CronJob says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronSpec {
    /// Its schedule in words, in this machine's time zone (`every day at 13:30`), else as
    /// written, with its zone (`0 8,20 * * * UTC`).
    pub schedule: String,
    pub suspended: bool,
    /// When it last started a run.
    pub last_run: Option<Timestamp>,
    /// It should have run by now and hasn't.
    pub late: bool,
    /// Its runs keep failing: no success in several runs.
    pub failing: bool,
    /// The first run it missed, when it is late and its schedule reads here.
    pub missed: Option<Timestamp>,
    /// The next time it runs; None when suspended, or when its schedule doesn't read here.
    pub next: Option<Timestamp>,
}

/// The CronJobs among `managed` (Argo CD's managed resources) that are in the cluster, by
/// namespace and name, at `now`; `local`: the time zone their times are said in.
pub fn of_managed(managed: &Value, now: Timestamp, local: &TimeZone) -> HashMap<(String, String), CronSpec> {
    arr(managed, "/items")
        .iter()
        .filter(|i| i.get("kind").and_then(Value::as_str) == Some("CronJob"))
        .filter_map(|i| {
            // `null` (not in the cluster yet) doesn't read as one.
            let live: LeanCronJob = serde_json::from_str(i.get("liveState")?.as_str()?).ok()?;
            let key = |k: &str| i.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            Some(((key("namespace"), key("name")), spec(&live, now, local)))
        })
        .collect()
}

fn spec(job: &LeanCronJob, now: Timestamp, local: &TimeZone) -> CronSpec {
    let schedule = job.schedule();
    // Its fields, read, in their zone (UTC without one, as the controller runs).
    let read = schedule.and_then(|(fields, zone)| {
        let tz = zone.map_or(Ok(TimeZone::UTC), TimeZone::get).ok()?;
        Some((fields, Cron::parse(fields).ok()?, tz))
    });
    let next = read.as_ref().and_then(|(_, cron, tz)| cron.next_after(&now.to_zoned_datetime(tz.clone())));
    let words = read.as_ref().zip(next.as_ref()).and_then(|((f, _, _), next)| crate::cron::in_words(f, next, local));
    let written = schedule
        .map_or_else(|| "no schedule".to_string(), |(fields, zone)| format!("{fields} {}", zone.unwrap_or("UTC")));
    let verdict = verdict(job, now);
    let late = matches!(verdict, Some(Verdict::Stopped(_)));
    let missed = read.as_ref().filter(|_| late).and_then(|(_, cron, tz)| {
        let from = job.last_run().or_else(|| job.created())?;
        Some(cron.next_after(&from.to_zoned_datetime(tz.clone()))?.timestamp())
    });
    CronSpec {
        schedule: words.unwrap_or(written),
        suspended: job.suspended(),
        last_run: job.last_run(),
        late,
        failing: matches!(verdict, Some(Verdict::Failing(_))),
        missed,
        next: next.filter(|_| !job.suspended()).map(|z| z.timestamp()),
    }
}

/// Where a CronJob stands, worst first: the Jobs card lists them in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CronState {
    /// Its last run failed (Argo CD says Degraded), or its runs keep failing.
    Failed,
    /// It should have run by now and hasn't.
    Late,
    Running,
    Suspended,
    /// Another word of Argo CD's on its health (`Unknown`...).
    Other,
    Fine,
}

impl CronState {
    pub fn of(node: &Node, spec: Option<&CronSpec>) -> Self {
        match node.tone {
            Tone::Bad => Self::Failed,
            _ if spec.is_some_and(|s| s.failing) => Self::Failed,
            _ if spec.is_some_and(|s| s.late) => Self::Late,
            Tone::Busy => Self::Running,
            _ if spec.is_some_and(|s| s.suspended) || node.health.as_deref() == Some("Suspended") => Self::Suspended,
            Tone::Done if node.health.is_some() => Self::Other,
            _ => Self::Fine,
        }
    }
}

/// What the card says of a CronJob in `state`: `failed twice in a row`, `failed · started 3 h
/// ago`, `missed its 06:00 run`, `running for 12 min`, `suspended · last ran 4 days ago`, and
/// of one that is fine when it runs next (`next at 17:26`). Times
/// come from its runs (`runs`, its Jobs, oldest first), when each was created, and from its
/// live state; at `now`, clocks in `local`.
pub fn words(
    state: CronState,
    node: &Node,
    runs: &[&Node],
    spec: Option<&CronSpec>,
    now: Timestamp,
    local: &TimeZone,
) -> String {
    let ago = |t: Timestamp| span_text(now.as_second() - t.as_second());
    let last = |tone: Tone| runs.iter().rev().find(|r| r.tone == tone).and_then(|r| r.created);
    match state {
        CronState::Failed => match runs.iter().rev().take_while(|r| r.tone == Tone::Bad).count() {
            2 => "failed twice in a row".to_string(),
            n if n > 2 => format!("failed {n} times in a row"),
            _ => match last(Tone::Bad) {
                Some(t) => format!("failed · started {} ago", ago(t)),
                None if node.tone == Tone::Bad => "failed".to_string(),
                None => "keeps failing".to_string(),
            },
        },
        CronState::Late => match (spec.and_then(|s| s.missed), spec.and_then(|s| s.last_run)) {
            (Some(m), _) if now.as_second() - m.as_second() < 86400 => format!("missed its {} run", clock(m, local)),
            (_, Some(t)) => format!("no run for {}", ago(t)),
            _ => "never ran".to_string(),
        },
        CronState::Running => {
            last(Tone::Busy).map_or_else(|| "running".to_string(), |t| format!("running for {}", ago(t)))
        }
        CronState::Suspended => match spec.and_then(|s| s.last_run) {
            Some(t) => format!("suspended · last ran {} ago", ago(t)),
            None => "suspended".to_string(),
        },
        CronState::Other => match (&node.health, &node.message) {
            (Some(h), Some(m)) => format!("{h}: {m}"),
            (h, _) => h.clone().unwrap_or_default(),
        },
        CronState::Fine => spec
            .and_then(|s| s.next)
            .map_or_else(|| "last run OK".to_string(), |t| format!("next {}", when(t, now, local))),
    }
}

/// `16:00`: `t` on the clock of `local`.
pub fn clock(t: Timestamp, local: &TimeZone) -> String {
    let z = t.to_zoned_datetime(local.clone());
    format!("{:02}:{:02}", z.hour(), z.minute())
}

/// When `t` comes, seen from `now` in `local`: `at 16:00`, `tomorrow at 03:00`, `on Friday at
/// 03:00` within the week, else `on Dec 24 at 03:00`.
pub fn when(t: Timestamp, now: Timestamp, local: &TimeZone) -> String {
    let (at, today) = (t.to_zoned_datetime(local.clone()), now.to_zoned_datetime(local.clone()).date());
    let days = (at.date() - today).get_days();
    let clock = clock(t, local);
    match days {
        ..=0 => format!("at {clock}"),
        1 => format!("tomorrow at {clock}"),
        2..=6 => format!("on {:?} at {clock}", at.weekday()),
        _ => format!("on {} at {clock}", at.strftime("%b %-d")),
    }
}

/// The runs the cluster keeps of each CronJob among `nodes`, oldest first: its Jobs, which the
/// controller names `<cronjob>-<minutes>`, as indices into `nodes`, by namespace and CronJob
/// name. Worked out once per read: a row of the Jobs card only looks its own up. A Job made by
/// hand from one (`kubectl create job --from`) isn't named so, and isn't counted.
pub fn runs_by_cron(nodes: &[Node]) -> HashMap<(String, String), Vec<usize>> {
    let mut out: HashMap<(String, String), Vec<(u64, usize)>> = HashMap::new();
    for (i, n) in nodes.iter().enumerate().filter(|(_, n)| n.res.kind == "Job") {
        let Some((cron, at)) = n.res.name.rsplit_once('-') else { continue };
        let Ok(at) = at.parse::<u64>() else { continue };
        out.entry((n.res.namespace.clone(), cron.to_string())).or_default().push((at, i));
    }
    out.into_iter()
        .map(|(k, mut runs)| {
            runs.sort_unstable();
            (k, runs.into_iter().map(|(_, i)| i).collect())
        })
        .collect()
}

/// The CronJob of `specs` that runs next (suspended ones don't run): its name and when.
pub fn next_run(specs: &HashMap<(String, String), CronSpec>) -> Option<(&str, Timestamp)> {
    specs.iter().filter_map(|((_, name), s)| Some((name.as_str(), s.next?))).min_by_key(|(name, t)| (*t, *name))
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use jiff::tz::TimeZone;
    use serde_json::{Value, json};

    use super::{CronState, of_managed, when, words};
    use crate::k8s::argo::dashboard::{Category, Node};
    use crate::k8s::argo::diagnosis::Res;

    fn t(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn managed(items: &[Value]) -> Value {
        let item = |live: &Value| {
            let name = live.pointer("/metadata/name").and_then(Value::as_str).unwrap_or("new");
            json!({"group": "batch", "kind": "CronJob", "namespace": "shop", "name": name,
                "liveState": live.to_string(), "targetState": live.to_string()})
        };
        json!({"items": items.iter().map(item).collect::<Vec<_>>()})
    }

    fn cronjob(name: &str, schedule: &str, last: Option<&str>, success: Option<&str>, suspend: bool) -> Value {
        json!({"apiVersion": "batch/v1", "kind": "CronJob",
            "metadata": {"name": name, "namespace": "shop", "creationTimestamp": "2026-11-01T00:00:00Z"},
            "spec": {"schedule": schedule, "suspend": suspend},
            "status": {"lastScheduleTime": last, "lastSuccessfulTime": success}})
    }

    fn node(name: &str, health: Option<&str>, created: Option<&str>) -> Node {
        let tone = crate::k8s::argo::dashboard::health_tone(health);
        let res = Res { group: "batch".into(), kind: "Job".into(), name: name.into(), ..Default::default() };
        Node {
            res,
            category: Category::Jobs,
            health: health.map(String::from),
            tone,
            message: None,
            pods: None,
            created: created.map(t),
            problem: None,
        }
    }

    /// Each CronJob in the cluster says its schedule in words, at local time, whether it is
    /// suspended or late, and when it runs next; one not created yet isn't there.
    #[test]
    fn the_live_state_says_schedule_lateness_and_next_run() {
        let now = t("2026-11-24T10:30:00Z");
        let paris = TimeZone::get("Europe/Paris").unwrap();
        let mut m = managed(&[
            cronjob("daily", "30 12 * * *", Some("2026-11-23T12:30:00Z"), Some("2026-11-23T12:31:00Z"), false),
            // Last ran three days ago, every day at 06:00: it missed its runs.
            cronjob("stuck", "0 6 * * *", Some("2026-11-21T06:00:00Z"), Some("2026-11-21T06:01:00Z"), false),
            cronjob("paused", "0 3 * * *", Some("2026-11-20T03:00:00Z"), None, true),
            cronjob("odd", "0 8,20 * * *", Some("2026-11-23T20:00:00Z"), Some("2026-11-23T20:01:00Z"), false),
        ]);
        m["items"].as_array_mut().unwrap().push(json!({"kind": "CronJob", "namespace": "shop", "name": "soon",
            "liveState": "null", "targetState": "{}"}));
        let specs = of_managed(&m, now, &paris);
        let get = |n: &str| &specs[&("shop".to_string(), n.to_string())];
        assert_eq!(specs.len(), 4, "the one not in the cluster yet is left out");
        assert_eq!(get("daily").schedule, "every day at 13:30");
        assert!(!get("daily").late && !get("daily").suspended);
        assert_eq!(get("daily").next, Some(t("2026-11-24T12:30:00Z")));
        assert!(get("stuck").late);
        assert_eq!(get("stuck").missed, Some(t("2026-11-22T06:00:00Z")));
        assert!(get("paused").suspended && !get("paused").late, "suspended isn't late");
        assert_eq!(get("paused").next, None, "a suspended one doesn't run");
        assert_eq!(get("odd").schedule, "0 8,20 * * * UTC");
        assert_eq!(super::next_run(&specs), Some(("daily", t("2026-11-24T12:30:00Z"))));
    }

    /// The words of each state, from the runs the cluster keeps and the live state.
    #[test]
    fn each_state_says_what_it_needs_in_a_few_words() {
        let now = t("2026-11-24T10:30:00Z");
        let utc = TimeZone::UTC;
        let cron = node("crawl", Some("Degraded"), None);
        let ok = node("crawl-1", Some("Healthy"), Some("2026-11-24T04:00:00Z"));
        let bad = node("crawl-2", Some("Degraded"), Some("2026-11-24T07:30:00Z"));
        let say = |state, runs: &[&Node], spec: Option<&super::CronSpec>| words(state, &cron, runs, spec, now, &utc);
        assert_eq!(say(CronState::Failed, &[&ok, &bad], None), "failed · started 3 h ago");
        assert_eq!(say(CronState::Failed, &[&ok, &bad, &bad], None), "failed twice in a row");
        assert_eq!(say(CronState::Failed, &[&bad, &bad, &bad], None), "failed 3 times in a row");
        let running = node("crawl-3", Some("Progressing"), Some("2026-11-24T10:18:00Z"));
        assert_eq!(say(CronState::Running, &[&ok, &running], None), "running for 12 min");
        let mut spec = super::CronSpec {
            schedule: String::new(),
            suspended: false,
            last_run: Some(t("2026-11-23T06:00:00Z")),
            late: true,
            failing: false,
            missed: Some(t("2026-11-24T06:00:00Z")),
            next: None,
        };
        assert_eq!(say(CronState::Late, &[], Some(&spec)), "missed its 06:00 run");
        spec.missed = Some(t("2026-11-22T06:00:00Z"));
        assert_eq!(say(CronState::Late, &[], Some(&spec)), "no run for 28 h");
        spec.suspended = true;
        spec.last_run = Some(t("2026-11-20T06:00:00Z"));
        assert_eq!(say(CronState::Suspended, &[], Some(&spec)), "suspended · last ran 4 days ago");
        spec.next = Some(t("2026-11-25T03:00:00Z"));
        assert_eq!(say(CronState::Fine, &[], Some(&spec)), "next tomorrow at 03:00");
        assert_eq!(say(CronState::Fine, &[], None), "last run OK");
        // The state: Argo CD's health first, then what the live state says.
        assert_eq!(CronState::of(&cron, Some(&spec)), CronState::Failed);
        assert_eq!(CronState::of(&node("x", Some("Healthy"), None), Some(&spec)), CronState::Late);
        spec.late = false;
        assert_eq!(CronState::of(&node("x", Some("Healthy"), None), Some(&spec)), CronState::Suspended);
        assert_eq!(CronState::of(&node("x", Some("Healthy"), None), None), CronState::Fine);
        assert_eq!(CronState::of(&node("x", None, None), None), CronState::Fine);
        assert_eq!(CronState::of(&running, None), CronState::Running);
    }

    /// A CronJob's runs are its own Jobs, by when they were scheduled: not those of another
    /// whose name starts with its own, nor one made by hand.
    #[test]
    fn a_cronjob_s_runs_are_its_own_jobs_in_order() {
        let job = |name: &str| node(name, Some("Healthy"), None);
        let nodes = [
            job("crawl-29001000"),
            job("crawl-extra-29000990"),
            job("crawl-28999990"),
            job("crawl-manual-x7k2"),
            node("crawl", Some("Healthy"), None),
        ];
        let runs = super::runs_by_cron(&nodes);
        let names = |cron: &str| -> Vec<&str> {
            runs[&(String::new(), cron.to_string())].iter().map(|&i| nodes[i].res.name.as_str()).collect()
        };
        assert_eq!(names("crawl"), ["crawl-28999990", "crawl-29001000"]);
        assert_eq!(names("crawl-extra"), ["crawl-extra-29000990"]);
        assert_eq!(runs.len(), 2, "the CronJob itself and the Job made by hand are no runs");
    }

    #[test]
    fn the_next_run_says_its_day_when_not_today() {
        let now = t("2026-11-24T10:30:00Z"); // a Tuesday
        let utc = TimeZone::UTC;
        assert_eq!(when(t("2026-11-24T16:00:00Z"), now, &utc), "at 16:00");
        assert_eq!(when(t("2026-11-25T03:00:00Z"), now, &utc), "tomorrow at 03:00");
        assert_eq!(when(t("2026-11-27T03:00:00Z"), now, &utc), "on Friday at 03:00");
        assert_eq!(when(t("2026-12-24T03:00:00Z"), now, &utc), "on Dec 24 at 03:00");
    }
}
