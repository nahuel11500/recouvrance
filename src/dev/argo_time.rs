//! The Argo CD page's timings, in a snapshot run (`RECOUVRANCE_ARGOTIME`): from its first open
//! after the connect, when the list of environments shows its first rows and all of them; a
//! search typed a key at a time and a filter changed, each to the rows updated and drawn; one
//! environment opened, to its cards and to its Versions card read; its Sync popup to the
//! Application read; its Sync diff, History and Jobs dialogs to their first frame. Each step
//! prints its time, the requests and bytes the Argo CD API servers answered (by path shape),
//! and the process's memory, as lines starting with `argo-time:`.
//!
//! `RECOUVRANCE_ARGOTIME=1` opens the environment of the most Applications; `=<name>` that
//! one. `RECOUVRANCE_ARGOTIME=watch:<seconds>` instead leaves the list on screen that long once
//! it is complete, then prints what it asked per minute, how often its rows were worked out
//! again, and the peak memory (`argo-watch:`). `RECOUVRANCE_ARGOTIME_SEARCH` is the text typed
//! (`prod` by default).

use std::time::{Duration, Instant};

use anyhow::Result;
use gpui_kit::component::WindowExt as _;
use gpui_kit::*;

use super::argo_meter;
use crate::app::AppView;
use crate::ui::argo::{ArgoView, bench};

/// How long a step may take before it is given up.
const LIMIT: Duration = Duration::from_secs(180);

type Pump<'a> = &'a dyn Fn(&mut HeadlessAppContext, Duration);

pub fn run(
    cx: &mut HeadlessAppContext,
    window: AnyWindowHandle,
    app_view: &Entity<AppView>,
    pump: Pump,
    spec: &str,
) -> Result<()> {
    argo_meter::reset();
    let start = Instant::now();
    cx.update_window(window, |_, w, cx| app_view.update(cx, |a, cx| a.qa_page("argo", w, cx)))?;
    let Some(page) = cx.update(|cx| app_view.read(cx).demo_argo()) else {
        eprintln!("argo-time: the Argo CD page didn't open");
        return Ok(());
    };
    cx.update(|cx| page.update(cx, ArgoView::bench_show_list));
    let mut first = false;
    let complete = loop {
        let s = cx.update(|cx| page.read(cx).bench_list());
        if s.lines > 0 && !first {
            first = true;
            report("first rows", start.elapsed(), &format!("{} environments, {} Applications", s.envs, s.apps));
        }
        if s.complete && s.lines > 0 {
            report("all rows", start.elapsed(), &format!("{} environments, {} Applications", s.envs, s.apps));
            break true;
        }
        if start.elapsed() > LIMIT {
            eprintln!("argo-time: all rows: not within {} s ({s:?})", LIMIT.as_secs());
            break false;
        }
        pump(cx, Duration::from_millis(10));
    };
    if !complete {
        return Ok(());
    }
    if let Some(secs) = spec.strip_prefix("watch:") {
        return watch(cx, pump, secs.parse().unwrap_or(300));
    }
    eprintln!("argo-time: list frame: {}", frames(cx, window, 20));

    // A search typed a key at a time: each key filters the rows and draws them.
    let text = std::env::var("RECOUVRANCE_ARGOTIME_SEARCH").unwrap_or_else(|_| "prod".into());
    argo_meter::reset();
    let (mut total, mut worst) = (Duration::ZERO, Duration::ZERO);
    for n in 1..=text.chars().count() {
        let typed: String = text.chars().take(n).collect();
        let t = Instant::now();
        cx.update_window(window, |_, w, cx| page.update(cx, |p, cx| p.bench_search(&typed, w, cx)))?;
        draw(cx, window)?;
        let took = t.elapsed();
        total += took;
        worst = worst.max(took);
    }
    let kept = cx.update(|cx| page.read(cx).bench_list()).kept;
    report(
        "search",
        total,
        &format!("{:?} typed, slowest key {} ms, {kept} environments kept", text, worst.as_millis()),
    );
    cx.update_window(window, |_, w, cx| page.update(cx, |p, cx| p.bench_clear(w, cx)))?;
    pump(cx, Duration::from_millis(200));

    // A filter changed: the environments out of sync.
    argo_meter::reset();
    let t = Instant::now();
    cx.update(|cx| page.update(cx, ArgoView::bench_filter));
    draw(cx, window)?;
    let kept = cx.update(|cx| page.read(cx).bench_list()).kept;
    report("filter", t.elapsed(), &format!("out of sync: {kept} environments kept"));
    cx.update_window(window, |_, w, cx| page.update(cx, |p, cx| p.bench_clear(w, cx)))?;
    pump(cx, Duration::from_millis(200));

    // One environment opened: its cards, then the Versions card's reads.
    argo_meter::reset();
    let name = (spec != "1").then_some(spec);
    let t = Instant::now();
    let Some(opened) = cx.update(|cx| page.update(cx, |p, cx| p.bench_open_env(name, cx))) else {
        eprintln!("argo-time: no environment {name:?} to open");
        return Ok(());
    };
    let mut cards = false;
    loop {
        let e = cx.update(|cx| page.read(cx).bench_env()).unwrap_or_default();
        if e.cards.is_some() && !cards {
            cards = true;
            draw(cx, window)?;
            let read = if e.cards == Some(true) { "read" } else { "FAILED" };
            report("environment cards", t.elapsed(), &format!("{opened}: {read}"));
        }
        if cards && !e.loading && !e.versions {
            report("environment settled", t.elapsed(), &format!("{opened}: Versions read"));
            break;
        }
        if t.elapsed() > LIMIT {
            eprintln!("argo-time: environment: not settled within {} s ({e:?})", LIMIT.as_secs());
            break;
        }
        pump(cx, Duration::from_millis(10));
    }
    eprintln!("argo-time: environment frame: {}", frames(cx, window, 20));

    // Its Sync popup: the Application read, as the popup says what a sync would do.
    argo_meter::reset();
    let t = Instant::now();
    cx.update_window(window, |_, w, cx| page.update(cx, |p, cx| p.bench_sync_popup(w, cx)))?;
    loop {
        if let Some(ok) = cx.update(|cx| page.read(cx).bench_sync_ready()) {
            draw(cx, window)?;
            report("sync popup", t.elapsed(), if ok { "read" } else { "FAILED" });
            break;
        }
        if t.elapsed() > LIMIT {
            eprintln!("argo-time: sync popup: not read within {} s", LIMIT.as_secs());
            break;
        }
        pump(cx, Duration::from_millis(10));
    }
    eprintln!("argo-time: sync popup frame: {}", frames(cx, window, 10));
    cx.update_window(window, |_, w, cx| w.close_dialog(cx))?;
    pump(cx, Duration::from_millis(300));

    // Its dialogs: to their first frame, then a frame drawn again with each open.
    for which in ["diff", "history", "jobs"] {
        argo_meter::reset();
        let t = Instant::now();
        cx.update_window(window, |_, w, cx| page.update(cx, |p, cx| p.bench_dialog(which, w, cx)))?;
        draw(cx, window)?;
        report(&format!("{which} dialog"), t.elapsed(), "");
        eprintln!("argo-time: {which} dialog frame: {}", frames(cx, window, 10));
        cx.update_window(window, |_, w, cx| w.close_dialog(cx))?;
        pump(cx, Duration::from_millis(300));
    }
    Ok(())
}

/// The list on screen `secs` seconds: what it asked of Argo CD per minute, how often its rows
/// were worked out again and what that took, and the memory.
fn watch(cx: &mut HeadlessAppContext, pump: Pump, secs: u64) -> Result<()> {
    argo_meter::reset();
    let (n0, build0, take0) = bench::rebuilds();
    let t = Instant::now();
    pump(cx, Duration::from_secs(secs));
    let minutes = t.elapsed().as_secs_f64() / 60.0;
    let (_, requests, bytes) = argo_meter::snapshot();
    let (n, build, take) = bench::rebuilds();
    eprintln!(
        "argo-watch: {secs} s: {:.1} requests/min, {:.2} MB/min, rows worked out {} times ({:.0} ms off the UI \
         thread, {:.0} ms on it), RSS {} MB, peak {} MB",
        requests as f64 / minutes,
        bytes as f64 / 1e6 / minutes,
        n - n0,
        (build - build0).as_secs_f64() * 1000.0,
        (take - take0).as_secs_f64() * 1000.0,
        memory("VmRSS").unwrap_or(0),
        memory("VmHWM").unwrap_or(0),
    );
    for (shape, count, bytes) in argo_meter::snapshot().0 {
        eprintln!("argo-watch:   {shape}: {count} requests, {:.2} MB", bytes as f64 / 1e6);
    }
    Ok(())
}

/// One step's line: its time, what Argo CD answered since the meter's reset, the memory; then
/// the requests by path shape.
fn report(step: &str, took: Duration, detail: &str) {
    let (lines, requests, bytes) = argo_meter::snapshot();
    let (rebuilt, _, _) = bench::rebuilds();
    eprintln!(
        "argo-time: {step}: {} ms, {requests} requests, {:.2} MB, RSS {} MB, peak {} MB, rows worked out {rebuilt} \
         times so far{}{detail}",
        took.as_millis(),
        bytes as f64 / 1e6,
        memory("VmRSS").unwrap_or(0),
        memory("VmHWM").unwrap_or(0),
        if detail.is_empty() { "" } else { "; " },
    );
    for (shape, count, bytes) in lines {
        eprintln!("argo-time:   {shape}: {count} requests, {:.2} MB", bytes as f64 / 1e6);
    }
}

/// Draw one frame of what is on screen.
fn draw(cx: &mut HeadlessAppContext, window: AnyWindowHandle) -> Result<()> {
    cx.run_until_parked();
    cx.update_window(window, |_, w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    })?;
    Ok(())
}

/// The median and slowest of `n` frames of what is on screen, drawn again.
fn frames(cx: &mut HeadlessAppContext, window: AnyWindowHandle, n: usize) -> String {
    let mut times: Vec<Duration> = (0..n)
        .map(|_| {
            let t = Instant::now();
            let _ = cx.update_window(window, |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
            });
            t.elapsed()
        })
        .collect();
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    format!("median {:.2} ms, slowest {:.2} ms over {n}", ms(times[n / 2]), ms(times[n - 1]))
}

/// A line of `/proc/self/status` (Linux) in MB.
fn memory(field: &str) -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb = status.lines().find_map(|l| l.strip_prefix(field)?.strip_prefix(':'))?;
    Some(kb.trim().trim_end_matches("kB").trim().parse::<u64>().ok()? / 1024)
}
