//! Usage history charts and request/limit bars.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::chart::AreaChart;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::{Ctx, card, heading, s};
use crate::k8s;
use crate::ui::selectable::selectable;

/// Requests and limits added up over these pods (millicores, bytes): cpu request, cpu limit,
/// memory request, memory limit.
pub(super) fn totals(pods: &[&Value]) -> [Option<f64>; 4] {
    let (cpu, mem) =
        (k8s::podspec::total(pods.iter().copied(), "cpu"), k8s::podspec::total(pods.iter().copied(), "memory"));
    [cpu.0, cpu.1, mem.0, mem.1]
}

/// The usage heading; says so when the charts cover only some of the pods.
fn usage_title(charted: usize, total: usize) -> String {
    if charted < total { format!("Usage ({charted} of {total} pods)") } else { "Usage".into() }
}

pub(super) fn history(ctx: &Ctx, cx: &App) -> Option<Div> {
    let empty = (Vec::new(), Vec::new());
    let (cpu, mem) = ctx.related.history.as_ref().unwrap_or(&empty);
    let has_cpu_mem = !cpu.is_empty() || !mem.is_empty();
    let volumes = volume_charts(ctx, cx);
    if !has_cpu_mem && ctx.related.gpu.is_none() && volumes.is_none() {
        return None;
    }
    // Side by side: on the same times, so their x-axis labels match.
    let (cpu, mem) = &crate::prom::same_times(cpu, mem);
    // Requests and limits of the pods the charts measure.
    let (pods, total): (Vec<&Value>, usize) =
        if ctx.kind.is("", "Pod") { (vec![ctx.obj], 1) } else { crate::prom::chart_pods(&ctx.related.pods) };
    let is_node = ctx.kind.is("", "Node");
    // Nodes: requests of their pods, and what the node can give (allocatable) as the ceiling.
    let [cpu_req, cpu_lim, mem_req, mem_lim] = if is_node {
        // Like the scheduler: running pods only, sidecars and init containers counted.
        let req = |resource: &str| Some(ctx.related.allocated(resource).0).filter(|v| *v > 0.0);
        [
            req("cpu"),
            s(ctx.obj, "/status/allocatable/cpu").map(k8s::parse_cpu),
            req("memory"),
            s(ctx.obj, "/status/allocatable/memory").map(k8s::parse_bytes),
        ]
    } else if pods.len() > 1 && pods.iter().all(|p| crate::prom::finished(p)) {
        // A finished workload's pods may have run one after the other: their sum is no line.
        [None; 4]
    } else {
        totals(&pods)
    };
    let lim_word = if is_node { "allocatable" } else { "limit" };
    // A node's charts measure the node, not its pods.
    let title = if is_node || !has_cpu_mem { "Usage".into() } else { usage_title(pods.len(), total) };
    let theme = cx.theme();
    let minutes = ctx.history_minutes;
    let chart = |title: &str,
                 data: &crate::prom::Series,
                 req: Option<f64>,
                 lim: Option<f64>,
                 color: Hsla,
                 fmt: fn(f64) -> String,
                 id: &'static str| {
        let spec =
            ChartSpec { title, req, req_word: "request", lim, lim_word, pin_lim: is_node, color, fmt, id, minutes };
        usage_chart(data, spec, cx)
    };
    let ranges = h_flex().gap_0p5().children(
        [(15, "15m"), (60, "1h"), (360, "6h"), (1440, "24h"), (10080, "7d")].into_iter().map(|(m, l)| {
            let panel = ctx.panel.clone();
            Button::new(SharedString::from(format!("range-{m}")))
                .xsmall()
                .label(l)
                .when(m == minutes, ButtonVariants::primary)
                .when(m != minutes, ButtonVariants::ghost)
                .on_click(move |_, _, cx| {
                    let _ = panel.update(cx, |p, cx| p.set_history_minutes(m, cx));
                })
        }),
    );
    Some(
        v_flex()
            .child(h_flex().items_end().child(heading(&title)).child(div().flex_1()).child(div().pb_1().child(ranges)))
            .when(has_cpu_mem, |d| {
                d.child(
                    h_flex()
                        .gap_3()
                        .child(chart("CPU", cpu, cpu_req, cpu_lim, theme.blue, k8s::format_cores, "hist-cpu"))
                        .child(chart("Memory", mem, mem_req, mem_lim, theme.success, k8s::format_bytes, "hist-mem")),
                )
            })
            .children(ctx.related.gpu.as_ref().map(|g| gpu_charts(ctx, g, cx)))
            .children(volumes),
    )
}

/// One chart of claims' use: a pod's volume, a PVC, or a StatefulSet's template with a line
/// per replica.
struct VolumeChart<'a> {
    id: String,
    title: String,
    /// (the line's name, the claim, its use when read).
    lines: Vec<(String, String, Option<&'a crate::volumes::ClaimUse>)>,
}

/// The charts of the claims the page mounts, two side by side like CPU and memory: a pod's
/// (with its ephemeral volumes), a PVC's own, or one per volumeClaimTemplate of a StatefulSet.
fn volume_charts(ctx: &Ctx, cx: &App) -> Option<Div> {
    use recouvrance_core::volume_usage::{pod_claims, replica_claims};
    let charts = ctx.related.volumes.as_ref()?;
    let ns = s(ctx.obj, "/metadata/namespace")?;
    let find = |claim: &str| charts.of(ns, claim);
    let list: Vec<VolumeChart> = if ctx.kind.is("", "Pod") {
        pod_claims(ctx.obj)
            .into_iter()
            .map(|m| {
                let what = if m.ephemeral { "ephemeral volume" } else { "volume" };
                VolumeChart {
                    id: format!("vol-{}", m.claim),
                    title: format!("Storage of {what} {} ({})", m.volume, m.claim),
                    lines: vec![(m.volume, m.claim.clone(), find(&m.claim))],
                }
            })
            .collect()
    } else if ctx.kind.is("", "PersistentVolumeClaim") {
        let claim = s(ctx.obj, "/metadata/name")?.to_string();
        vec![VolumeChart {
            id: "vol-own".into(),
            title: "Storage".into(),
            lines: vec![(claim.clone(), claim.clone(), find(&claim))],
        }]
    } else if ctx.kind.is("apps", "StatefulSet") {
        replica_claims(ctx.obj, &ctx.related.pods)
            .into_iter()
            .filter(|(_, replicas)| !replicas.is_empty())
            .map(|(template, replicas)| {
                let n = replicas.len();
                let shown = n.min(crate::volumes::MAX_REPLICAS);
                let of = if shown < n {
                    format!("first {shown} of {n} replicas")
                } else {
                    crate::plural::count(n, "replica")
                };
                VolumeChart {
                    id: format!("vol-tpl-{template}"),
                    title: format!("Storage of {template} ({of})"),
                    lines: replicas.into_iter().take(shown).map(|r| (r.pod, r.claim.clone(), find(&r.claim))).collect(),
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    if list.is_empty() {
        return None;
    }
    let mut cards = list.into_iter().map(|c| volume_chart(c, &charts.history, ctx.history_minutes, cx));
    let mut rows = v_flex();
    while let Some(a) = cards.next() {
        rows = rows
            .child(h_flex().pt_3().gap_3().child(a).child(cards.next().unwrap_or_else(|| div().flex_1().min_w_0())));
    }
    Some(rows)
}

/// What a claim's chart says under its header: why it has no history, and why no capacity line.
fn volume_notes(u: Option<&crate::volumes::ClaimUse>, history: &crate::volumes::History) -> Vec<String> {
    use crate::volumes::History;
    use recouvrance_core::volume_usage::Note;
    let mut notes = Vec::new();
    let has_history = u.is_some_and(|u| !u.used.is_empty());
    match history {
        History::Missing => notes.push("History needs Prometheus with the kubelet's volume metrics.".to_string()),
        History::Failed(e) => notes.push(format!("History: Prometheus {e}.")),
        History::Read if !has_history => notes.push("No history: its volume reports no stats to Prometheus.".into()),
        History::Read => {}
    }
    let Some(u) = u else { return notes };
    match u.limit.note {
        Some(Note::NotReported) => notes.push("Its volume doesn't report a size.".into()),
        Some(Note::Shared(size)) => notes.push(format!(
            "Its volume reports {}, the size of a filesystem it shares: not a limit of its own.",
            k8s::format_bytes(size)
        )),
        Some(Note::Unchecked(size)) => notes.push(format!(
            "Its volume reports {}, but the claim couldn't be read ({}) to check it is its own.",
            k8s::format_bytes(size),
            u.error.as_deref().unwrap_or("no size")
        )),
        None => {}
    }
    notes
}

/// "4.1Gi used of 10Gi (41%)", or "4.1Gi used" without a capacity; None when nothing measured it.
fn volume_used_text(u: &crate::volumes::ClaimUse) -> Option<(String, Option<f64>)> {
    // The kubelet's value is the newest; else the last point of the history.
    let used = u.live.map(|l| l.used).or(u.used.last().map(|p| p.1))?;
    Some(match u.limit.capacity() {
        Some(c) => {
            let ratio = used / c;
            (
                format!(
                    "{} used of {} ({})",
                    k8s::format_bytes(used),
                    k8s::format_bytes(c),
                    crate::volumes::percent(ratio)
                ),
                Some(ratio),
            )
        }
        None => (format!("{} used", k8s::format_bytes(used)), None),
    })
}

/// One claim chart: bytes used over the range (a line per claim), a dashed line at each
/// capacity (or at the size requested, labelled so, when the volume reports none of its own).
fn volume_chart(chart: VolumeChart, history: &crate::volumes::History, minutes: i64, cx: &App) -> Div {
    use crate::volumes::{CRITICAL_FROM, FULL_FROM};
    use recouvrance_core::volume_usage::{Line, common_times};
    let theme = cx.theme();
    let palette = [theme.chart_1, theme.chart_2, theme.chart_3, theme.chart_4, theme.chart_5];
    let ratio_color = |r: Option<f64>, normal: Hsla| match r {
        Some(r) if r >= CRITICAL_FROM => theme.danger,
        Some(r) if r >= FULL_FROM => theme.warning,
        _ => normal,
    };
    let single = chart.lines.len() == 1;
    // The lines with a history, charted over the times they all have.
    let charted: Vec<(usize, &crate::volumes::ClaimUse)> = chart
        .lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| l.2.filter(|u| !u.used.is_empty()).map(|u| (i, u)))
        .collect();
    let series: Vec<crate::prom::Series> = charted.iter().map(|(_, u)| u.used.clone()).collect();
    let rows = common_times(&series);
    let mut lines: Vec<(f64, &'static str)> = Vec::new();
    for (_, _, u) in &chart.lines {
        let line = match u.and_then(|u| u.limit.line) {
            Some(Line::Capacity(c)) => (c, "capacity"),
            Some(Line::Requested(r)) => (r, "requested"),
            None => continue,
        };
        if !lines.iter().any(|l| l.0 == line.0) {
            lines.push(line);
        }
    }
    let time_fmt = if minutes > 1440 { "%a %H:%M" } else { "%H:%M" };
    let label = move |t: i64| {
        jiff::Timestamp::from_second(t)
            .map_or_default(|t| t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime(time_fmt).to_string())
    };
    let max = rows.iter().flat_map(|r| r.1.iter().copied()).fold(0.0, f64::max);
    // One capacity over all the lines: the top of the chart, like a node's allocatable.
    let pinned = match lines.as_slice() {
        [(c, "capacity")] if max <= *c => Some(*c),
        _ => None,
    };
    let top = pinned.unwrap_or_else(|| lines.iter().map(|l| l.0).fold(max, f64::max) * 1.25);
    let fmt = k8s::format_bytes;
    let header_text = match chart.lines.first().and_then(|l| l.2).filter(|_| single) {
        Some(u) => volume_used_text(u),
        None => None,
    };
    let legend = lines.iter().map(|(v, word)| format!("{word} {}", fmt(*v))).collect::<Vec<_>>().join(" · ");
    let body = if rows.is_empty() {
        let text = if single && header_text.is_some() {
            "Only its use now: no history to draw."
        } else {
            "Not measured: no history, and no running pod's kubelet reports it here."
        };
        div().h(px(48.)).text_sm().text_color(theme.muted_foreground).child(selectable(text.to_string()))
    } else {
        let data: Vec<(String, Vec<f64>)> = rows.into_iter().map(|(t, v)| (label(t), v)).collect();
        let mut c = AreaChart::new(data)
            .id(SharedString::from(chart.id.clone()))
            // Painted in place on each read, like a chart in a list row.
            .appear(false)
            .x(|p: &(String, Vec<f64>)| SharedString::from(p.0.clone()))
            .linear()
            .x_tick_count(5)
            .y_domain(0.0, top.max(1.0))
            .y_padding(if pinned.is_some() { 0.0 } else { 10.0 }, 0.0)
            .y_axis(true)
            .y_tick_count(3)
            .y_tick_format(fmt)
            .tooltip_value(move |_, _, v| fmt(v).into());
        for (n, (i, _)) in charted.iter().enumerate() {
            let color = palette[*i % palette.len()];
            c = c
                .y(move |p: &(String, Vec<f64>)| p.1.get(n).copied().unwrap_or_default())
                .stroke(color)
                .fill(color.opacity(if single { 0.15 } else { 0.06 }))
                .name(chart.lines[*i].0.clone());
        }
        for (v, _) in &lines {
            if *v <= top {
                c = c.reference_line(*v);
            }
        }
        div().h(px(140.)).child(c)
    };
    // Each replica's use under a StatefulSet's chart, in its line's color.
    let replicas = (!single).then(|| {
        v_flex().gap_0p5().children(chart.lines.iter().enumerate().map(|(i, (name, _, u))| {
            let (text, ratio) = u.and_then(volume_used_text).unwrap_or_else(|| ("not measured".to_string(), None));
            let notes = volume_notes(*u, history).join(" ");
            let dot = palette[i % palette.len()];
            let id = format!("{}-claim-{i}", chart.id);
            replica_row(&id, name.clone(), dot, text, ratio_color(ratio, theme.foreground), notes, cx)
        }))
    });
    let notes = if single { volume_notes(chart.lines[0].2, history) } else { Vec::new() };
    let (value, ratio) = header_text.unwrap_or_default();
    v_flex()
        .flex_1()
        .min_w_0()
        .p_3()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .child(chart_header(&chart.id, chart.title, value, ratio_color(ratio, palette[0]), legend, cx))
        .children(notes.into_iter().map(|n| div().text_xs().text_color(theme.muted_foreground).child(selectable(n))))
        .child(body)
        .children(replicas)
}

/// GPU utilization (average across GPUs) and GPU memory, under the CPU and memory charts.
fn gpu_charts(ctx: &Ctx, g: &crate::prom::GpuUsage, cx: &App) -> Div {
    let theme = cx.theme();
    let minutes = ctx.history_minutes;
    let pct = |v: f64| format!("{v:.0}%");
    let title = if g.gpus > 1 { format!("GPU ({} GPUs, average)", g.gpus) } else { "GPU".to_string() };
    let util = ChartSpec {
        title: &title,
        req: None,
        req_word: "",
        lim: Some(100.0),
        lim_word: "max",
        pin_lim: true,
        color: theme.warning,
        fmt: pct,
        id: "hist-gpu",
        minutes,
    };
    let mem = ChartSpec {
        title: "GPU memory",
        req: None,
        req_word: "",
        lim: g.mem_total,
        lim_word: "total",
        pin_lim: true,
        color: theme.danger,
        fmt: k8s::format_bytes,
        id: "hist-gpu-mem",
        minutes,
    };
    let (util_data, mem_data) = crate::prom::same_times(&g.util, &g.mem);
    h_flex().pt_3().gap_3().child(usage_chart(&util_data, util, cx)).child(usage_chart(&mem_data, mem, cx))
}

/// One usage chart: a series against optional request and limit/capacity lines.
pub struct ChartSpec<'a> {
    pub title: &'a str,
    pub req: Option<f64>,
    pub req_word: &'a str,
    pub lim: Option<f64>,
    pub lim_word: &'a str,
    /// Always keep the limit line in view (capacity); otherwise a far limit is hidden.
    pub pin_lim: bool,
    pub color: Hsla,
    pub fmt: fn(f64) -> String,
    pub id: &'static str,
    pub minutes: i64,
}

pub fn usage_chart(data: &crate::prom::Series, spec: ChartSpec, cx: &App) -> Div {
    let theme = cx.theme();
    let ChartSpec { title, req, req_word, lim, lim_word, pin_lim, color, fmt, id, minutes } = spec;
    let time_fmt = if minutes > 1440 { "%a %H:%M" } else { "%H:%M" };
    let label = move |t: i64| {
        jiff::Timestamp::from_second(t)
            .map_or_default(|t| t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime(time_fmt).to_string())
    };
    let max = data.iter().map(|p| p.1).fold(0.0, f64::max);
    // Scale to usage and request; a far-away limit would flatten the curve.
    let top = match lim.filter(|l| pin_lim && max <= *l) {
        // A pinned ceiling (capacity, 100%) is the top of the chart, so ticks land on round values.
        Some(l) => l,
        None => [Some(max), req, lim.filter(|_| pin_lim)].into_iter().flatten().fold(0.0, f64::max) * 1.25,
    };
    let shown_lim = lim.filter(|l| *l <= top);
    // A series that stopped (a node that no longer reports) has an old last value: say how
    // old, in grey, rather than show it as the current usage.
    let stale = data
        .last()
        .filter(|p| is_stale(p.0, jiff::Timestamp::now().as_second(), minutes))
        .and_then(|p| jiff::Timestamp::from_second(p.0).ok());
    let data: Vec<(String, f64)> = data.iter().map(|(t, v)| (label(*t), *v)).collect();
    let last = data.last().map_or_default(|p| fmt(p.1));
    let last = match stale {
        Some(t) => format!("{last} · {} ago", k8s::age(t)),
        None => last,
    };
    let legend = [req.map(|r| format!("{req_word} {}", fmt(r))), lim.map(|l| format!("{lim_word} {}", fmt(l)))]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let mut c = AreaChart::new(data)
        .id(id)
        .x(|p: &(String, f64)| SharedString::from(p.0.clone()))
        .y(|p: &(String, f64)| p.1)
        .stroke(color)
        .fill(color.opacity(0.15))
        .linear()
        // Five times spread from the first point to the last, not every 30th point: two
        // charts over the same times label the same times whatever their point count.
        .x_tick_count(5)
        .y_domain(0.0, top.max(1.0))
        // No headroom above a pinned ceiling, so the top tick reads exactly the ceiling.
        .y_padding(if pin_lim && lim == Some(top) { 0.0 } else { 10.0 }, 0.0)
        .y_axis(true)
        .y_tick_count(3)
        .y_tick_format(fmt)
        .tooltip_value(move |_, _, v| fmt(v).into());
    for line in [req, shown_lim].into_iter().flatten() {
        c = c.reference_line(line);
    }
    v_flex()
        .flex_1()
        .min_w_0()
        .p_3()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .child(chart_header(
            id,
            title.to_string(),
            last,
            if stale.is_some() { theme.muted_foreground } else { color },
            legend,
            cx,
        ))
        .child(div().h(px(140.)).child(c))
}

/// A chart's header: its title, the value now in `color`, and the legend on the right.
///
/// When the three don't fit on one line, the value and legend go to a second one; a part
/// wider than the card on its line alone is cut short with an ellipsis, the whole of it on
/// hover. Nothing is drawn past the card's edge (#1268).
fn chart_header(id: &str, title: String, value: String, color: Hsla, legend: String, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .flex_wrap()
        .gap_x_2()
        .child(
            one_line(format!("{id}-title"), title)
                .debug_selector(|| "chart-title".into())
                .text_sm()
                .font_weight(FontWeight::MEDIUM),
        )
        // A multi-replica chart has no value of its own, a chart without lines no legend.
        .when(!value.is_empty(), |d| {
            d.child(
                one_line(format!("{id}-value"), value)
                    .debug_selector(|| "chart-value".into())
                    .text_sm()
                    .text_color(color),
            )
        })
        .child(div().flex_1())
        .when(!legend.is_empty(), |d| {
            d.child(
                one_line(format!("{id}-legend"), legend)
                    .debug_selector(|| "chart-legend".into())
                    .text_xs()
                    .text_color(theme.muted_foreground),
            )
        })
}

/// A replica's line under a StatefulSet's storage chart: its line's color and the claim's
/// name, then its use in `color` (on a second line when they don't fit side by side: the name
/// is the part cut short, not the figure), and the notes on a line of their own, wrapped.
/// Inside the card however long the name (#1268).
fn replica_row(id: &str, name: String, dot: Hsla, used: String, color: Hsla, notes: String, cx: &App) -> Div {
    v_flex()
        .text_xs()
        .child(
            h_flex()
                .flex_wrap()
                .gap_x_2()
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .child(div().flex_none().size_2().rounded_full().bg(dot))
                        .child(one_line(format!("{id}-name"), name).debug_selector(|| "replica-name".into())),
                )
                .child(one_line(format!("{id}-used"), used).debug_selector(|| "replica-used".into()).text_color(color)),
        )
        .when(!notes.is_empty(), |d| {
            d.child(
                div()
                    .debug_selector(|| "replica-notes".into())
                    .pl_4()
                    .text_color(cx.theme().muted_foreground)
                    .child(selectable(notes)),
            )
        })
}

/// `text` on one line, cut short with an ellipsis when the line is too narrow for it, the
/// whole of it on hover. A text of [`ALWAYS_FITS`] characters or fewer ("CPU", "Memory") has
/// no tooltip: a card is always wide enough for it.
fn one_line(id: String, text: String) -> Stateful<Div> {
    let tip = (text.chars().count() > ALWAYS_FITS).then(|| SharedString::from(text.clone()));
    div()
        .id(SharedString::from(id))
        .min_w_0()
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .when_some(tip, |d, full| {
            d.hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(full.clone(), w, cx))
        })
        .child(selectable(text))
}

/// The most characters [`one_line`] fits in the narrowest card without cutting them.
const ALWAYS_FITS: usize = 16;

/// Whether a chart's last point, at `last`, is too old to be the current usage: further back
/// than two of the chart's steps (the range over 120 points, 15 s at least, as `prom`
/// queries it) and than five minutes, Prometheus' lookback. A series still reported ends
/// within a step of now.
fn is_stale(last: i64, now: i64, minutes: i64) -> bool {
    let step = (minutes * 60 / 120).max(15);
    now - last > (2 * step).max(300)
}

pub(super) fn quantity_cpu(v: Option<&str>) -> Option<f64> {
    v.map(k8s::parse_cpu)
}

pub(super) fn quantity_mem(v: Option<&str>) -> Option<f64> {
    v.map(k8s::parse_bytes)
}

/// What a bar's full width stands for: the limit, else twice the request (or the usage
/// when above). None without a request or a limit: nothing to measure usage against.
fn bar_max(value: f64, request: Option<f64>, limit: Option<f64>) -> Option<f64> {
    limit.or(request.map(|r| (r * 2.0).max(value))).map(|m| m.max(1e-9))
}

/// A bar of usage against limit (or request), with a tick at the request. An empty
/// track without a request or a limit (the figure next to it says the usage).
pub(super) fn usage_bar(value: Option<f64>, request: Option<f64>, limit: Option<f64>, color: Hsla, cx: &App) -> Div {
    let track = cx.theme().secondary;
    let (Some(value), Some(max)) = (value, value.and_then(|v| bar_max(v, request, limit))) else {
        return div().h(px(6.)).w_full().rounded_full().bg(track);
    };
    let fill = (value / max).clamp(0.0, 1.0) as f32;
    let over = limit.is_some_and(|l| value >= l * 0.95);
    div()
        .relative()
        .h(px(6.))
        .w_full()
        .rounded_full()
        .bg(track)
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .rounded_full()
                .bg(if over { cx.theme().danger } else { color })
                .w(relative(fill)),
        )
        .when_some(request, |d, r| {
            let at = (r / max).clamp(0.0, 1.0) as f32;
            d.child(div().absolute().top(px(-3.)).h(px(12.)).w(px(2.)).bg(cx.theme().foreground).left(relative(at)))
        })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn usage_card(
    icon: Lucide,
    title: &str,
    usage: Option<f64>,
    request: Option<f64>,
    limit: Option<f64>,
    fmt: fn(f64) -> String,
    color: Hsla,
    cx: &App,
) -> Div {
    let muted = cx.theme().muted_foreground;
    let show = |v: Option<f64>| v.map_or_else(|| "-".into(), fmt);
    v_flex()
        .w(px(250.))
        .gap_1()
        .child(
            h_flex()
                .gap_1()
                .text_xs()
                .child(Icon::new(icon).size_3p5().text_color(color))
                .child(selectable(title.to_string())),
        )
        .child(
            card(cx)
                .child(div().text_xs().text_color(muted).child(selectable("Usage")))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div().w(px(56.)).flex_none().whitespace_nowrap().text_sm().child(selectable(show(usage))),
                        )
                        .child(div().flex_1().child(usage_bar(usage, request, limit, color, cx))),
                )
                .child(div().pt_1().text_xs().text_color(muted).child(selectable("Allocation")))
                .child(div().text_xs().child(selectable(format!("Requests: {}", show(request)))))
                .child(div().text_xs().child(selectable(format!("Limits: {}", show(limit))))),
        )
}

#[cfg(test)]
mod tests {
    #[test]
    fn bar_without_request_or_limit_has_no_scale() {
        use super::bar_max;
        // No request, no limit: no bar, whatever the usage (was always 80% full).
        for v in [0.0, 0.002, 1.0, 1e9] {
            assert_eq!(bar_max(v, None, None), None);
        }
        assert_eq!(bar_max(0.5, Some(1.0), Some(4.0)), Some(4.0));
        assert_eq!(bar_max(0.5, Some(1.0), None), Some(2.0));
        assert_eq!(bar_max(3.0, Some(1.0), None), Some(3.0));
    }

    #[test]
    fn a_series_that_stopped_is_stale() {
        use super::is_stale;
        let now = 1_700_000_000;
        // Reported: the last point is within a step of now, on every range.
        for minutes in [15, 60, 360, 1440, 10080] {
            let step = (minutes * 60 / 120).max(15);
            assert!(!is_stale(now - step, now, minutes), "{minutes}");
        }
        // A node gone 20 minutes ago, on the 15 min and 1 h ranges.
        assert!(is_stale(now - 1200, now, 15));
        assert!(is_stale(now - 1200, now, 60));
        // Gone a day ago, on the 7 d range (a point every 84 min).
        assert!(is_stale(now - 86400, now, 10080));
    }

    #[test]
    fn usage_title_says_when_some_pods_are_left_out() {
        assert_eq!(super::usage_title(1, 1), "Usage");
        assert_eq!(super::usage_title(1, 0), "Usage");
        assert_eq!(super::usage_title(300, 500), "Usage (300 of 500 pods)");
    }
}

#[cfg(all(test, feature = "dev"))]
mod layout_tests {
    use gpui_kit::component::v_flex;
    use gpui_kit::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, Window,
        px, rgb,
    };

    /// A chart's card `width` px wide, with a header with this title and value, and a
    /// StatefulSet replica's line with this claim name.
    struct Card {
        width: f32,
        title: &'static str,
        value: &'static str,
    }

    impl Render for Card {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let color = rgb(0x0033_66cc).into();
            let header = super::chart_header(
                "chart",
                self.title.to_string(),
                self.value.into(),
                color,
                "capacity 19.52Gi".into(),
                cx,
            );
            let replica = super::replica_row(
                "claim",
                self.title.to_string(),
                color,
                self.value.into(),
                color,
                "Its volume reports 98.3Gi, the size of a filesystem it shares: not a limit of its own.".into(),
                cx,
            );
            v_flex().debug_selector(|| "card".into()).w(px(self.width)).p_3().child(header).child(replica)
        }
    }

    /// However long the title, the value or the claim's name, and however narrow the card,
    /// nothing is drawn past the card's edge (#1268).
    #[gpui_kit::test]
    fn a_long_title_keeps_the_header_inside_its_card(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let titles =
            ["CPU", "Storage of volume data (data-a-long-statefulset-name-0)", "Storage-of-one-very-long-word-x"];
        let values = ["2.45Gi used of 19.52Gi (12%)", "2.45Gi used of 19.52Gi (12%) · 3 hours ago"];
        for width in [320., 200.] {
            for value in values {
                // The use's width, which a long claim name must not take from.
                let mut used = Vec::new();
                for title in titles {
                    let (_, cx) = cx.add_window_view(|_, _| Card { width, title, value });
                    cx.update(|window, cx| drop(window.draw(cx)));
                    let card = cx.debug_bounds("card").expect("the card is drawn");
                    let parts =
                        ["chart-title", "chart-value", "chart-legend", "replica-name", "replica-used", "replica-notes"];
                    for part in parts {
                        let b = cx.debug_bounds(part).unwrap_or_else(|| panic!("{part} is drawn"));
                        assert!(
                            b.right() <= card.right() && b.left() >= card.left(),
                            "{width} px, {title}, {value}: {part} {b:?} in {card:?}"
                        );
                    }
                    used.push(cx.debug_bounds("replica-used").expect("drawn").size.width);
                }
                assert!(used.windows(2).all(|w| w[0] == w[1]), "{width} px, {value}: the use is cut: {used:?}");
            }
        }
    }
}
