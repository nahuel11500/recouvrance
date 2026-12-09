//! The Sync dialog of the environment page (`Sync running`, or `Last sync`): like a CI run,
//! its state in one line (`Failed · stopped in wave 0`), the reason in plain words and
//! Argo CD's own message under it, four facts (who started it, when, how long against the
//! usual, the versions it deploys), then its waves in a cascade, as Argo CD runs them: a row
//! each, with a bar on a time axis common to all when the app saw them. The wave running, or
//! where the sync stopped, is unfolded; a click on another unfolds it. A wave running or
//! stopped lists its workloads (broken, rolling out, ready), with tabs that count them, a
//! filter, and `Events & logs →` on each.
//!
//! It reads nothing: it shows the cards of the tab, read again by the page as they are (its
//! stream, and every few seconds while a sync runs), and follows each new read.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use jiff::Timestamp;

use super::super::ArgoView;
use super::View;
use super::dialogs::words_match;
use super::waves::{capital, idle, idle_text, stuck, turning, wave_color};
use crate::k8s::argo::dashboard::Category;
use crate::k8s::argo::diagnosis::{Res, span_text};
use crate::k8s::argo::release::Change;
use crate::k8s::argo::short_revision;
use crate::k8s::argo::sync_phases::{self, Outcome, PhaseName, SyncPhases, Workload};
use crate::k8s::argo::sync_waves::{HookWait, Member, Stage, SyncWaves, Wave, WaveState, kind_count};
use crate::status::Tone;
use crate::ui::selectable::selectable;

/// The dialog's width, at most (narrower on a small window): as wide as Problems.
const WIDTH: f32 = 1100.;
/// The name column of a hook's or a workload's row.
const NAME_W: f32 = 240.;
/// A workload's bar.
const BAR_W: f32 = 110.;
/// Resources and hooks of a wave listed, at most.
const MEMBERS_SHOWN: usize = 10;
/// A workload's row in Rollout.
const ROW_H: f32 = 30.;
/// The Rollout list's height: nine rows and a half (more below shows), then it scrolls.
const ROLLOUT_H: f32 = 9.5 * ROW_H;
/// A fact's value, in pixels.
const VALUE_PX: f32 = 17.;
/// The text of the Rollout list and its summary, in pixels.
const LIST_PX: f32 = 15.;
/// The columns of a wave's row: its mark, its number, its bar, its time (wider without bars).
const DOT_W: f32 = 26.;
const NUM_W: f32 = 50.;
const BAR_COL: f32 = 300.;
const TIME_W: f32 = 84.;
const TIME_W_ALONE: f32 = 110.;
/// A wave's row.
const WAVE_H: f32 = 32.;
/// The kind column of a wave's member.
const KIND_W: f32 = 190.;

impl ArgoView {
    /// The Sync card's one entry to the dialog, `label ↗` as every detail button: `Follow the
    /// sync` while one runs, else `Last sync steps`.
    pub(super) fn sync_dialog_button(&self, running: bool, cx: &mut Context<Self>) -> Button {
        let label = if running { "Follow the sync ↗" } else { "Last sync steps ↗" };
        Button::new("argo-dash-sync-open")
            .xsmall()
            .outline()
            .label(label)
            .on_click(cx.listener(|this, _, window, cx| this.open_sync_dialog(window, cx)))
    }

    /// Open the Sync dialog of the tab shown, over the page.
    pub(super) fn open_sync_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dashboard.is_none() {
            return;
        }
        let argo = cx.entity();
        let view = cx.new(|cx| SyncDialog::new(&argo, window, cx));
        window.open_dialog(cx, move |dialog, _, cx| {
            let title = view.read(cx).title(cx);
            dialog
                .title(div().text_lg().font_weight(FontWeight::BOLD).child(selectable(title)))
                .w(px(WIDTH))
                .child(view.clone())
        });
    }
}

/// Which wave shows unfolded.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Open {
    /// The one running, or where the sync stopped.
    Current,
    /// The one picked, by its phase, its number and its first member (two waves of hooks
    /// whose number isn't known): kept as the sync goes on.
    Wave(Stage, Option<i64>, String),
    /// None: the one unfolded was folded.
    Closed,
}

/// The dialog's content: the page's cards of the tab shown, as they are read again.
pub(super) struct SyncDialog {
    argo: WeakEntity<ArgoView>,
    open: Open,
    /// Rollout's tab: all, broken, rolling out, ready.
    roll_tab: usize,
    /// Rollout's `Filter by name`, kept across tabs and phases.
    filter: Entity<InputState>,
    /// Where Rollout's list is scrolled, for its scrollbar.
    roll_scroll: ScrollHandle,
    _follow: Subscription,
}

impl SyncDialog {
    fn new(argo: &Entity<ArgoView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Each new read of the page shows here.
        let follow = cx.observe(argo, |_, _, cx| cx.notify());
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name"));
        Self {
            argo: argo.downgrade(),
            open: Open::Current,
            roll_tab: 0,
            filter,
            roll_scroll: ScrollHandle::new(),
            _follow: follow,
        }
    }

    /// `Sync running` while one runs, else `Last sync`.
    fn title(&self, cx: &App) -> &'static str {
        let running = self.argo.upgrade().is_some_and(|argo| {
            let a = argo.read(cx);
            a.dashboard
                .as_ref()
                .and_then(|d| d.shown()?.ok())
                .is_some_and(|c| c.sync_phases.as_ref().is_some_and(|p| p.outcome == Outcome::Syncing))
        });
        if running { "Sync running" } else { "Last sync" }
    }

    /// Close the dialog, then do `then` on the page.
    fn on_page(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut ArgoView, &mut Window, &mut Context<ArgoView>),
    ) {
        window.close_dialog(cx);
        let _ = self.argo.update(cx, |a, cx| then(a, window, cx));
    }

    /// A resource or a hook of a wave: its mark, its kind (`Job · hook`), its name, where it is
    /// (`healthy`, `not healthy yet`, a hook's `Succeeded`), what it says when it failed; with
    /// `panel`, `Events & logs →` on one this sync applied. A hook says how long it ran (so far
    /// at `now`, in seconds from the sync's start).
    fn member_row(&self, i: usize, m: &Member, panel: bool, now: Option<i64>, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let (mark, color) = if m.failed() {
            ("✕", theme.danger)
        } else if m.waiting() {
            ("⧗", theme.blue)
        } else if m.step.is_some() {
            ("✓", theme.success)
        } else {
            ("○", muted)
        };
        // How long a hook ran, or has run so far, as Argo CD says.
        let ran = |end: Option<i64>| {
            let c = &m.clock;
            let took = c.end.or(end).zip(c.start).map(|(e, s)| (e - s).max(0))?;
            let t = sync_phases::clock(took);
            Some(if c.approx { format!(" · ~{t}") } else { format!(" · {t}") })
        };
        let status = match (&m.step, m.wait) {
            (_, Some(HookWait::Deletion)) => "deleting its last run".to_string(),
            (_, Some(HookWait::Completion)) => "Running".to_string(),
            (Some(st), _) if m.hook => {
                let so_far = if m.waiting() { now } else { None };
                format!("{}{}", st.result(), ran(so_far).unwrap_or_default())
            }
            (Some(st), _) if m.failed() => st.result().to_string(),
            (Some(_), _) if m.waiting() => "not healthy yet".to_string(),
            (Some(_), _) => "healthy".to_string(),
            (None, _) if m.past => "ran in the last sync".to_string(),
            (None, _) => String::new(),
        };
        let kind = if m.hook { format!("{} · hook", m.res.kind) } else { m.res.kind.clone() };
        let open = (panel && m.reached()).then(|| self.panel_button(("argo-wave-member", i), &m.res, cx));
        let message = m.step.as_ref().filter(|_| m.failed()).map(|st| st.message.clone()).filter(|t| !t.is_empty());
        v_flex()
            .gap_0p5()
            .when(m.failed(), |v| v.pl_1().border_l_2().border_color(theme.danger))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_h(px(26.))
                    .text_sm()
                    .child(
                        div()
                            .w(px(18.))
                            .flex_none()
                            .font_weight(FontWeight::BOLD)
                            .text_color(color)
                            .child(selectable(mark)),
                    )
                    .child(
                        div().w(px(KIND_W)).flex_none().min_w_0().truncate().text_color(muted).child(selectable(kind)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(selectable(m.res.name.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(if m.waiting() { color } else { muted })
                            .child(selectable(status)),
                    )
                    .children(open),
            )
            .children(message.map(|t| div().pl(px(26.)).text_xs().text_color(muted).line_clamp(3).child(selectable(t))))
    }

    /// `Events & logs →`: `res` in the Events & logs panel, over the dialog.
    fn panel_button(&self, id: impl Into<ElementId>, res: &Res, cx: &mut Context<Self>) -> Button {
        let res = res.clone();
        Button::new(id).xsmall().outline().label("Events & logs →").on_click(cx.listener(move |this, _, window, cx| {
            let res = res.clone();
            let _ = this.argo.update(cx, |a, cx| a.open_panel(res, window, cx));
        }))
    }
}

/// A workload of Rollout, as its list shows it.
struct Rolled {
    res: Res,
    tone: Tone,
    /// Not ready yet: what Argo CD says of it.
    workload: Option<Workload>,
}

/// What the page holds for the dialog.
struct Shown {
    phases: Option<SyncPhases>,
    waves: Option<SyncWaves>,
    /// The Application's name (for the journal), unless it is the made-up example.
    name: Option<String>,
    has_steps: bool,
    /// `Events & logs →` can read what it opens (a context reaches the cluster, or the example).
    panel: bool,
    /// The versions it deploys (none: config only); None when it can't be told.
    versions: Option<Vec<Change>>,
    revision: Option<String>,
    /// Every workload the Application has (a wave lists those it holds).
    workloads: Vec<Res>,
}

impl Render for SyncDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let shown = self.argo.upgrade().and_then(|argo| {
            let a = argo.read(cx);
            let d = a.dashboard.as_ref()?;
            let cards = d.shown()?.ok()?;
            let k = d.current().cloned().filter(|_| d.example.is_none());
            let reaches = k.as_ref().is_some_and(|k| a.find(k).is_some_and(|app| app.on.is_some()));
            let phases = cards.sync_phases.clone();
            let busy = phases.as_ref().is_some_and(|p| p.outcome != Outcome::Succeeded);
            Some(Shown {
                phases,
                waves: cards.sync_waves.clone(),
                name: k.map(|k| k.2),
                has_steps: cards.last_sync.as_ref().is_some_and(|s| !s.steps.is_empty()),
                panel: reaches || d.example.is_some(),
                versions: a.last_sync_versions(busy),
                revision: cards.last_sync.as_ref().and_then(|s| s.revision.clone()),
                workloads: cards
                    .nodes
                    .iter()
                    .filter(|n| {
                        n.category == Category::Workloads
                            && crate::k8s::argo::sync_waves::WORKLOAD_KINDS.contains(&n.res.kind.as_str())
                    })
                    .map(|n| n.res.clone())
                    .collect(),
            })
        });
        let Some(shown) = shown else {
            return v_flex().pb_2().text_color(muted).child(selectable("Nothing read yet."));
        };
        let Some(p) = &shown.phases else {
            return v_flex().pb_2().text_color(muted).child(selectable("This Application has never synced."));
        };
        let now = Timestamp::now();
        let waves = shown.waves.as_ref();
        v_flex()
            .gap_3()
            .pb_2()
            .child(status_line(p, waves, cx))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(reason(p, waves, now)))
                    // What it waits for, in the Events & logs panel: a hook's pod logs.
                    .children(
                        p.waiting
                            .as_ref()
                            .filter(|_| shown.panel && p.outcome == Outcome::Syncing)
                            .map(|w| self.panel_button("argo-sync-waiting-panel", &w.res, cx)),
                    ),
            )
            .children(raw_message(p, cx))
            .children((p.outcome == Outcome::Syncing).then(|| p.share(now)).flatten().map(|s| {
                let fill = if p.slow(now) { theme.warning } else { theme.blue };
                bar(s, fill, 6., cx)
            }))
            .child(facts(p, &shown, now, cx))
            .children(waves.map(|w| self.wave_list(p, w, &shown, now, cx)))
            .child(self.footer(&shown, cx))
    }
}

/// `✕ Failed · stopped in wave 0`, `⟳ Syncing · wave 0`, `✓ Succeeded`.
fn status_line(p: &SyncPhases, waves: Option<&SyncWaves>, cx: &App) -> Div {
    let theme = cx.theme();
    let (icon, color) = match p.outcome {
        Outcome::Syncing => (Lucide::LoaderCircle, theme.blue),
        Outcome::Succeeded => (Lucide::CircleCheck, theme.success),
        Outcome::Failed => (Lucide::CircleX, theme.danger),
    };
    let at = waves.and_then(SyncWaves::current).map(|w| w.name.clone());
    let text = match (p.outcome, at) {
        (Outcome::Syncing, Some(w)) => format!("Syncing · {w}"),
        (Outcome::Syncing, None) => "Syncing".into(),
        (Outcome::Failed, Some(w)) => format!("Failed · stopped in {w}"),
        (Outcome::Failed, None) => "Failed".into(),
        (Outcome::Succeeded, _) => "Succeeded".into(),
    };
    h_flex()
        .gap_2()
        .items_center()
        .child(if p.outcome == Outcome::Syncing {
            turning(20., color).into_any_element()
        } else {
            Icon::new(icon).size_5().text_color(color).into_any_element()
        })
        .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).text_color(color).child(selectable(text)))
}

/// The reason in plain words: in which wave, what it waits for, why it stopped and what didn't
/// run, or that it went through.
fn reason(p: &SyncPhases, waves: Option<&SyncWaves>, now: Timestamp) -> Div {
    let bold = |text: String| div().font_weight(FontWeight::SEMIBOLD).child(selectable(text));
    let line = h_flex().flex_wrap().gap_1().text_base();
    let healthy = |w: &sync_phases::Waiting| w.what.contains("healthy");
    let more = |w: &sync_phases::Waiting| {
        (w.more > 0).then(|| {
            if healthy(w) { format!("and {} more", w.more) } else { format!("and {} more {}", w.more, w.more_of) }
        })
    };
    let cur = waves.and_then(SyncWaves::current);
    // `Wave 0 (15 of 16):` while it runs; `In wave 0,` once it stopped.
    let place = match (cur, waves.and_then(SyncWaves::place)) {
        (Some(c), Some((i, n))) if n > 1 => Some(format!("{} ({i} of {n}):", capital(&c.name))),
        (Some(c), _) => Some(format!("{}:", capital(&c.name))),
        _ => None,
    };
    let stopped_in = cur.map(|c| format!("In {},", c.name));
    let not_run = waves.and_then(idle_text).map(|t| format!("{} didn't run.", capital(&t)));
    let after = p.elapsed(now).map_or_default(|t| format!(" after {}", sync_phases::clock(t)));
    match (p.outcome, &p.waiting) {
        // The hook's Job of its last run being deleted: Argo CD lists it only once it runs again.
        (Outcome::Syncing, Some(w)) if w.what == "deletion of hook" => {
            let wait =
                if place.is_some() { "deleting the last run of the hook" } else { "Deleting the last run of the hook" };
            line.children(place.map(bold))
                .child(selectable(wait))
                .child(bold(w.res.name.clone()))
                .child(selectable("before it runs it again."))
        }
        (Outcome::Syncing, Some(w)) => {
            let to = if healthy(w) {
                "to be healthy."
            } else if w.what.contains("deletion") {
                "to be deleted."
            } else if w.what.contains("hook") {
                "to complete."
            } else {
                "."
            };
            let wait = if place.is_some() { "waiting for" } else { "Waiting for" };
            line.children(place.map(bold))
                .child(selectable(wait))
                .child(bold(w.res.name.clone()))
                .children(more(w))
                .child(selectable(to))
        }
        (Outcome::Failed, Some(w)) if w.what == "deletion of hook" => line
            .children(stopped_in)
            .child(selectable(format!("Argo CD stopped{after} while it deleted the last run of the hook")))
            .child(bold(w.res.name.clone()))
            .child(selectable("."))
            .children(not_run),
        (Outcome::Failed, Some(w)) if healthy(w) => line
            .children(stopped_in)
            .child(bold(w.res.name.clone()))
            .child(selectable(format!("never became healthy; Argo CD stopped waiting{after}.")))
            .children(not_run),
        (Outcome::Failed, _) => {
            let failed = cur.and_then(|c| c.members.iter().find(|m| m.failed()));
            let stuck = cur.and_then(|c| stuck(c, Some(p)));
            // `In wave 0, the hook…`; without a wave, `The hook…`.
            let start = |t: &str| if stopped_in.is_some() { t.to_string() } else { capital(t) };
            let (the_hook, the_sync) = (start("the hook"), start("the sync failed: Argo CD's message below says why."));
            let line = line.children(stopped_in);
            match (failed, stuck) {
                (Some(m), _) if m.hook => {
                    line.child(selectable(the_hook)).child(bold(m.res.name.clone())).child(selectable("failed."))
                }
                (Some(m), _) => line
                    .child(bold(m.res.name.clone()))
                    .child(selectable(format!("({}) couldn't be applied.", m.res.kind))),
                (None, Some(name)) => line
                    .child(bold(name))
                    .child(selectable(format!("never became healthy; Argo CD stopped waiting{after}."))),
                (None, None) => line.child(selectable(the_sync)),
            }
            .children(not_run)
        }
        (Outcome::Syncing, None) => {
            line.children(place.map(bold)).child(selectable("Argo CD is applying its resources."))
        }
        (Outcome::Succeeded, _) => match waves.map(|w| w.waves.len()) {
            Some(n) if n > 1 => line.child(selectable(format!("All {n} waves went through."))),
            _ => line.child(selectable("It went through.")),
        },
    }
}

/// Argo CD's own message, in small under the reason (not when it went through).
fn raw_message(p: &SyncPhases, cx: &App) -> Option<Div> {
    let m = p.message.clone().filter(|_| p.outcome != Outcome::Succeeded)?;
    Some(
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .line_clamp(3)
            .child(selectable(format!("Argo CD: “{m}”"))),
    )
}

/// The four facts in four columns under a thin line, as in the mockup: a small label in
/// capitals over each value, a detail in small (the usual time, the commit): who started it,
/// when, how long against the usual, what it deploys.
fn facts(p: &SyncPhases, shown: &Shown, now: Timestamp, cx: &App) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let fact = |key: &str, value: AnyElement| {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_0p5()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(selectable(key.to_uppercase())),
            )
            .child(value)
    };
    let value =
        || h_flex().flex_wrap().items_baseline().gap_x_1p5().text_size(px(VALUE_PX)).font_weight(FontWeight::SEMIBOLD);
    let small = |t: String| div().text_sm().font_weight(FontWeight::NORMAL).text_color(muted).child(selectable(t));
    let text = |t: String| value().child(selectable(t)).into_any_element();
    let started = p.started.map(|t| {
        let local = t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%H:%M").to_string();
        format!("{local} · {} ago", span_text(now.as_second() - t.as_second()))
    });
    let took = p.elapsed(now).map(|t| {
        let bad = p.outcome == Outcome::Failed || p.slow(now);
        value()
            .child(
                div()
                    .when(bad, |d| {
                        d.text_color(if p.outcome == Outcome::Failed { theme.danger } else { theme.warning })
                    })
                    .child(selectable(sync_phases::clock(t))),
            )
            .children(p.usual.map(|u| small(format!("usually {}", sync_phases::about(u)))))
            .into_any_element()
    });
    let commit = shown.revision.as_deref().map(short_revision);
    let sha = |t: String| div().text_xs().text_color(muted).child(selectable(t));
    let versions = match &shown.versions {
        Some(list) if !list.is_empty() => v_flex()
            .children(list.iter().take(3).map(|v| {
                value()
                    .child(div().text_color(muted).child(selectable(v.name.clone())))
                    .child(
                        div()
                            .text_color(muted)
                            .font_weight(FontWeight::MEDIUM)
                            .child(selectable(v.before.clone().unwrap_or_default())),
                    )
                    .child(selectable("→"))
                    .child(selectable(v.after.clone().unwrap_or_default()))
            }))
            .children(commit.map(|c| sha(format!("commit {c}")))),
        Some(_) => v_flex().child(value().child(selectable("No new version"))).child(sha(match &commit {
            Some(c) => format!("config only · commit {c}"),
            None => "config only".to_string(),
        })),
        None => v_flex().child(value().text_color(muted).child(selectable(match &commit {
            Some(c) => format!("commit {c}"),
            None => "not known".to_string(),
        }))),
    };
    let what = match p.outcome {
        Outcome::Syncing => "Deploys",
        Outcome::Failed => "Tried to deploy",
        Outcome::Succeeded => "Deployed",
    };
    h_flex()
        .gap_5()
        .items_start()
        .pt_3()
        .border_t_1()
        .border_color(theme.foreground.opacity(0.1))
        .child(fact("Started by", text(p.by.clone().unwrap_or_else(|| "not known".into()))))
        .child(fact("Started", text(started.unwrap_or_else(|| "not known".into()))))
        .child(fact(
            if p.outcome == Outcome::Syncing { "So far" } else { "Took" },
            took.unwrap_or_else(|| text("not known".into())),
        ))
        .child(fact(what, versions.into_any_element()))
}

impl SyncDialog {
    /// The waves in a cascade, as in the mockup: per phase a heading (its waves, how long it
    /// took), a row per wave (its mark, its number, what it holds, a bar on a time axis common
    /// to all when the app saw it, how long it took), the one unfolded under its row, then what
    /// the marks say.
    fn wave_list(&self, p: &SyncPhases, w: &SyncWaves, shown: &Shown, now: Timestamp, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let open = match self.open {
            Open::Current => w.current,
            Open::Wave(stage, n, ref first) => {
                w.waves.iter().position(|x| x.stage == stage && x.number == n && first_of(x) == *first)
            }
            Open::Closed => None,
        };
        let timed = w.timed();
        let total = p.elapsed(now).unwrap_or(0).max(1);
        let time_w = if timed { TIME_W } else { TIME_W_ALONE };
        let mut rows: Vec<AnyElement> = Vec::new();
        if timed {
            rows.push(axis(total, time_w, cx).into_any_element());
        }
        for stage in [Stage::PreSync, Stage::Sync, Stage::PostSync, Stage::SyncFail] {
            let list: Vec<(usize, &Wave)> = w.of_stage(stage).collect();
            if list.is_empty() {
                continue;
            }
            // How long the phase took: from its first wave's start to its last one's end.
            let starts = list.iter().filter_map(|(_, x)| x.start);
            let ends = list.iter().filter_map(|(_, x)| Some(x.start? + x.took(total)?));
            let span = starts.min().zip(ends.max()).map(|(s, e)| e - s);
            let about = if list.iter().any(|(_, x)| x.approx) { "~" } else { "" };
            let so_far = w.outcome == Outcome::Syncing && list.iter().any(|(_, x)| x.state != WaveState::Done);
            rows.push(
                h_flex()
                    .mt_2()
                    .pt_1()
                    .pb(px(3.))
                    .gap_2()
                    .items_baseline()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(muted)
                    .child(selectable(stage.title().to_uppercase()))
                    .when(stage == Stage::Sync, |h| {
                        h.child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child(selectable(format!("· {}", crate::plural::count(list.len(), "wave")))),
                        )
                    })
                    .child(div().flex_1())
                    .children(span.map(|d| {
                        let more = if so_far { " so far" } else { "" };
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(selectable(format!("{about}{}{more}", sync_phases::clock(d))))
                    }))
                    .into_any_element(),
            );
            for (i, x) in list {
                let unfolded = open == Some(i);
                rows.push(self.wave_row(i, x, w, p, unfolded, timed, total, cx).into_any_element());
                if unfolded {
                    rows.push(self.wave_detail(p, w, x, shown, total, cx).into_any_element());
                }
            }
        }
        let note = |t: &str| div().text_sm().text_color(muted).child(selectable(t.to_string()));
        let when = if !timed {
            Some("No time per wave: the app wasn't open during this sync, and Argo CD doesn't say.")
        } else if w.approx() {
            Some("Times from Argo CD where the app didn't see them; ~ worked out, approximate.")
        } else if !w.seen_from_start {
            Some("Times from Argo CD where the app didn't see them.")
        } else {
            None
        };
        v_flex()
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .flex_wrap()
                    .items_baseline()
                    .gap_x_2()
                    .child(
                        div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(selectable("WAVES")),
                    )
                    .child(note(
                        "Argo CD applies one wave at a time and waits until all of it is healthy before the next.",
                    ))
                    .children(when.map(note)),
            )
            .child(v_flex().children(rows))
            .child(legend(w, cx))
    }

    /// A wave's row: its mark, its number, what it holds, its bar, how long it took. A click
    /// unfolds it, or folds it back.
    #[allow(clippy::too_many_arguments)]
    fn wave_row(
        &self,
        i: usize,
        x: &Wave,
        w: &SyncWaves,
        p: &SyncPhases,
        unfolded: bool,
        timed: bool,
        total: i64,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let color = wave_color(x.state, cx);
        let current = w.current == Some(i);
        let time_w = if timed { TIME_W } else { TIME_W_ALONE };
        let bar = timed.then(|| {
            let track =
                div().relative().flex_none().w(px(BAR_COL)).h(px(10.)).rounded_full().bg(theme.muted.opacity(0.6));
            match (x.start, x.took(total)) {
                (Some(s), Some(d)) => track.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(s as f32 / total as f32))
                        .w(relative((d as f32 / total as f32).max(0.004)))
                        .rounded(px(3.))
                        .bg(color),
                ),
                _ => track,
            }
        });
        let time = match (x.took(total), x.state) {
            (Some(d), _) if x.approx => format!("~{}", sync_phases::clock(d)),
            (Some(d), _) => sync_phases::clock(d),
            (None, WaveState::NotRun) => "not run".into(),
            (None, WaveState::ToCome) if timed => "to come".into(),
            _ => String::new(),
        };
        let stuck = stuck(x, Some(p));
        let key = (x.stage, x.number, first_of(x));
        h_flex()
            .id(("argo-wave", i))
            .min_h(px(WAVE_H))
            .gap(px(10.))
            .items_center()
            .border_b_1()
            .border_color(theme.border.opacity(0.6))
            .cursor_pointer()
            .when(current || unfolded, |d| d.bg(color.opacity(0.1)))
            .when(!(current || unfolded), |d| d.hover(|s| s.bg(theme.muted.opacity(0.5))))
            .child(div().w(px(DOT_W)).flex_none().flex().justify_center().child(dot(x.state, x.past_only(), true, cx)))
            .child(
                div()
                    .w(px(NUM_W))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .pr_1()
                    .font_family(theme.mono_font_family.clone())
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .when(x.state.idle(), |d| d.text_color(muted))
                    .child(selectable(x.number_text())),
            )
            .child(div().flex_1().min_w_0().child(summary(x, stuck.as_deref(), cx)))
            .children(bar)
            .child(div().w(px(time_w)).flex_none().text_sm().text_color(muted).child(selectable(time)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open = if unfolded { Open::Closed } else { Open::Wave(key.0, key.1, key.2.clone()) };
                cx.notify();
            }))
    }

    /// What a wave unfolded shows: where it is in a sentence, then its hooks and resources (those
    /// not healthy first); a wave running or stopped lists its workloads as Rollout did.
    fn wave_detail(
        &self,
        p: &SyncPhases,
        w: &SyncWaves,
        x: &Wave,
        shown: &Shown,
        total: i64,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let color = wave_color(x.state, cx);
        let n = x.members.len();
        let waiting = x.waiting();
        let at = w.current().map_or_else(String::new, |c| c.name.clone());
        let took = x.took(total).map_or_default(|d| format!(" in {}", sync_phases::clock(d)));
        let waited = x.members.iter().find(|m| m.wait.is_some());
        let head = match x.state {
            WaveState::Running if waited.is_some_and(|m| m.wait == Some(HookWait::Deletion)) => format!(
                "Argo CD deletes the hook {}'s Job of the last run, then runs it again. It lists the hook once it runs.",
                waited.map_or_default(|m| m.res.name.clone())
            ),
            WaveState::Running if waited.is_some() => {
                format!("Waiting for the hook {} to complete.", waited.map_or_default(|m| m.res.name.clone()))
            }
            WaveState::Running if waiting > 0 && x.members.iter().filter(|m| m.waiting()).all(|m| m.hook) => {
                format!("Running its {}: Argo CD waits for them to complete.", crate::plural::count(waiting, "hook"))
            }
            WaveState::Running if waiting > 0 => {
                let rest = n - waiting;
                let others = if rest > 0 { format!(" The {rest} others already are.") } else { String::new() };
                format!("Applied; waiting for {waiting} of {n} to be healthy.{others}")
            }
            WaveState::Running => "Applied and healthy: the next wave starts.".into(),
            WaveState::Failed => {
                match (x.members.iter().find(|m| m.failed()), x.members.iter().find(|m| m.waiting())) {
                    (Some(m), _) if m.hook => format!("The hook {} failed.", m.res.name),
                    (Some(m), _) => format!("{} ({}) couldn't be applied.", m.res.name, m.res.kind),
                    (None, Some(_)) => {
                        let name = stuck(x, Some(p)).unwrap_or_default();
                        let after = x.took(total).map_or_default(|d| format!(" after {}", sync_phases::clock(d)));
                        let rest = n.saturating_sub(waiting);
                        let others = if rest > 0 { format!(" The other {rest} are healthy.") } else { String::new() };
                        format!("{name} never became healthy; Argo CD stopped waiting{after} in this wave.{others}")
                    }
                    (None, None) => "The sync stopped in this wave.".into(),
                }
            }
            WaveState::Done => format!("All {n} healthy{took}."),
            WaveState::ToCome if x.past_only() => {
                "Not started yet. Argo CD lists its hooks once they start: these are the ones the last sync ran.".into()
            }
            WaveState::ToCome => format!("To come: Argo CD applies it once {at} is healthy."),
            WaveState::NotRun => format!("Not run: the sync stopped in {at}."),
        };
        let live = matches!(x.state, WaveState::Running | WaveState::Failed);
        // A wave running or stopped: its workloads in the rollout list, the others not healthy above.
        let workloads: Vec<&Member> = x.members.iter().filter(|m| m.is_workload()).collect();
        let rollout = (live && !workloads.is_empty()).then(|| {
            let mine = |r: &Res| workloads.iter().any(|m| m.res.same(r));
            let not_ready: Vec<Workload> = p
                .phases
                .iter()
                .filter(|ph| ph.name == PhaseName::Rollout)
                .flat_map(|ph| ph.workloads.iter())
                .filter(|wl| mine(&wl.res))
                .cloned()
                .collect();
            let mut all: Vec<Res> = shown.workloads.iter().filter(|r| mine(r)).cloned().collect();
            // A workload not in the tree (yet): as its step names it.
            for m in &workloads {
                if !all.iter().any(|r| r.same(&m.res)) {
                    all.push(m.res.clone());
                }
            }
            self.rollout(&format!("{} · workloads", x.name), &not_ready, &all, shown.panel, cx)
        });
        let mut listed: Vec<&Member> = x
            .members
            .iter()
            .filter(|m| !(rollout.is_some() && m.is_workload()))
            .filter(|m| !live || m.hook || m.waiting() || m.failed())
            .collect();
        listed.sort_by_key(|m| (!m.failed(), !m.waiting(), !m.hook));
        let more = listed.len().saturating_sub(MEMBERS_SHOWN);
        let rows: Vec<Div> = listed
            .iter()
            .take(MEMBERS_SHOWN)
            .enumerate()
            .map(|(i, m)| self.member_row(i, m, shown.panel, Some(total), cx))
            .collect();
        v_flex()
            .gap_1()
            .px_3()
            .py_2()
            .border_l_2()
            .border_color(color)
            .bg(color.opacity(0.04))
            .child(
                div()
                    .text_sm()
                    .text_color(if x.state.idle() { muted } else { color })
                    .when(live, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(selectable(head)),
            )
            .children(rows)
            .when(more > 0, |v| {
                v.child(div().text_sm().text_color(muted).child(selectable(format!("and {more} more"))))
            })
            .children(rollout)
    }

    /// A wave's workloads (`title`): how many are ready and why the others aren't yet, then
    /// each (the worst first: `not_ready`, then the others of `all`) with tabs that count
    /// them, a filter, and `Events & logs →` when `panel`.
    fn rollout(&self, title: &str, not_ready: &[Workload], all: &[Res], panel: bool, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let mut rows: Vec<Rolled> = Vec::new();
        for w in not_ready.iter().filter(|w| w.tone == Tone::Bad) {
            rows.push(Rolled { res: w.res.clone(), tone: Tone::Bad, workload: Some(w.clone()) });
        }
        for w in not_ready.iter().filter(|w| w.tone != Tone::Bad) {
            rows.push(Rolled { res: w.res.clone(), tone: Tone::Busy, workload: Some(w.clone()) });
        }
        let mut ready: Vec<&Res> = all.iter().filter(|r| !not_ready.iter().any(|w| w.res.same(r))).collect();
        ready.sort_by(|a, b| a.name.cmp(&b.name));
        rows.extend(ready.into_iter().map(|r| Rolled { res: r.clone(), tone: Tone::Good, workload: None }));
        let count = |t: Tone| rows.iter().filter(|r| r.tone == t).count();
        let (broken, rolling, ok) = (count(Tone::Bad), count(Tone::Busy), count(Tone::Good));
        let total = rows.len();
        // Why the others aren't ready yet, by cause: `178 ContainerCreating · 51 Pending`.
        let mut causes: Vec<(String, usize)> = Vec::new();
        for w in not_ready.iter().filter(|w| w.tone != Tone::Bad) {
            if let Some(r) = w.reasons.first() {
                match causes.iter_mut().find(|(c, _)| *c == r.status) {
                    Some((_, n)) => *n += 1,
                    None => causes.push((r.status.clone(), 1)),
                }
            }
        }
        causes.sort_by_key(|c| std::cmp::Reverse(c.1));
        let cause_text: Vec<String> = causes.iter().map(|(c, n)| format!("{n} {c}")).collect();
        let overview = v_flex()
            .gap_1()
            .child(bar(
                if total == 0 { 1. } else { ok as f32 / total as f32 },
                if ok == total { theme.success } else { theme.blue },
                8.,
                cx,
            ))
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .text_size(px(LIST_PX))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(selectable(format!("{ok} of {} ready", crate::plural::count(total, "workload")))),
                    )
                    .when(broken > 0, |h| {
                        h.child(div().text_color(theme.danger).child(selectable(format!("✕ {broken} broken"))))
                    })
                    .when(rolling > 0, |h| {
                        let why = if cause_text.is_empty() {
                            String::new()
                        } else {
                            format!(": {}", cause_text.join(" · "))
                        };
                        h.child(div().text_color(theme.blue).child(selectable(format!("⧗ {rolling} rolling out{why}"))))
                    }),
            );
        let tabs = [
            ("All", None, total),
            ("✕ Broken", Some(Tone::Bad), broken),
            ("⧗ Rolling out", Some(Tone::Busy), rolling),
            ("✓ Ready", Some(Tone::Good), ok),
        ];
        let tab = if self.roll_tab < tabs.len() && (self.roll_tab == 0 || tabs[self.roll_tab].2 > 0) {
            self.roll_tab
        } else {
            0
        };
        let pick = tabs[tab].1;
        let filter = self.filter.read(cx).value().trim().to_string();
        let in_tab: Vec<&Rolled> = rows.iter().filter(|r| pick.is_none_or(|t| r.tone == t)).collect();
        let kept: Vec<&Rolled> = in_tab.iter().copied().filter(|r| words_match(&filter, &r.res.name)).collect();
        let tab_bar = h_flex().gap_1().children(tabs.iter().enumerate().filter(|(i, t)| *i == 0 || t.2 > 0).map(
            |(i, (label, _, n))| {
                Button::new(("argo-roll-tab", i))
                    .small()
                    .outline()
                    .selected(i == tab)
                    .label(format!("{label} {n}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.roll_tab = i;
                        cx.notify();
                    }))
            },
        ));
        let head = h_flex()
            .gap_2p5()
            .items_center()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(selectable(title.to_uppercase())),
            )
            .child(div().flex_1())
            .child(tab_bar)
            .child(
                div().w(px(210.)).child(
                    Input::new(&self.filter)
                        .small()
                        .prefix(Icon::new(Lucide::Search).size_3p5().text_color(muted))
                        .cleanable(true),
                ),
            )
            .child(div().text_sm().text_color(muted).child(selectable(format!("{} of {}", kept.len(), in_tab.len()))));
        let list_rows: Vec<Div> = kept.iter().enumerate().map(|(i, r)| self.rolled_row(i, r, panel, cx)).collect();
        let empty = (kept.is_empty() && !filter.is_empty()).then(|| {
            h_flex()
                .gap_2()
                .items_center()
                .py_2()
                .text_sm()
                .text_color(muted)
                .child(selectable(format!("No workload matches “{filter}”.")))
                .child(Button::new("argo-roll-clear").xsmall().outline().label("Clear the filter").on_click(
                    cx.listener(|this, _, window, cx| {
                        this.filter.update(cx, |i, cx| i.set_value("", window, cx));
                    }),
                ))
        });
        v_flex().gap_2().child(overview).child(head).children(empty).child(super::overview::scroll_list(
            v_flex().id("argo-rollout-list").children(list_rows),
            &self.roll_scroll,
            ROLLOUT_H,
            None,
            cx,
        ))
    }

    /// A workload of Rollout, as in the mockup: its mark (`!`, `⧗`, `✓`), its name in bold,
    /// its replicas ready as a bar and why the others aren't (broken: `Degraded` and the cause
    /// in red; ready: `ready`), then `Events & logs →`.
    fn rolled_row(&self, i: usize, r: &Rolled, panel: bool, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let (mark, color) = match r.tone {
            Tone::Bad => ("!", theme.danger),
            Tone::Busy => ("⧗", theme.blue),
            _ => ("✓", theme.success),
        };
        let middle = match &r.workload {
            None => h_flex().child(div().text_color(muted).child(selectable("ready"))),
            Some(w) => {
                let causes: Vec<String> = w.reasons.iter().map(sync_phases::Reason::text).collect();
                let ready = w.ready.map(|(n, m)| {
                    let share = if m == 0 { 1. } else { n as f32 / m as f32 };
                    h_flex()
                        .flex_none()
                        .gap_2()
                        .items_center()
                        .child(div().w(px(BAR_W)).child(bar(share, color, 8., cx)))
                        .child(div().child(selectable(format!("{n}/{m}"))))
                });
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .when(r.tone == Tone::Bad, |h| h.child(div().text_color(muted).child(selectable(w.health.clone()))))
                    .children(ready)
                    .child(div().min_w_0().truncate().text_color(color).child(selectable(causes.join(" · "))))
            }
        };
        h_flex()
            .gap_2()
            .items_center()
            .h(px(ROW_H))
            .text_size(px(LIST_PX))
            .child(div().w(px(18.)).flex_none().font_weight(FontWeight::BOLD).text_color(color).child(selectable(mark)))
            .child(
                div()
                    .w(px(NAME_W))
                    .flex_none()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::BOLD)
                    .child(selectable(r.res.name.clone())),
            )
            .child(div().flex_1().min_w_0().child(middle))
            .children(panel.then(|| self.panel_button(("argo-roll-panel", i), &r.res, cx)))
    }

    /// The links to what the dialog sums up: the table of every resource, the journal.
    fn footer(&self, shown: &Shown, cx: &mut Context<Self>) -> Div {
        let table = shown.has_steps.then(|| {
            Button::new("argo-sync-table").small().ghost().icon(Lucide::ListChecks).label("Every resource").on_click(
                cx.listener(|this, _, window, cx| {
                    this.on_page(window, cx, |a, _, cx| a.set_view(View::SyncStatus, cx));
                }),
            )
        });
        let journal = shown.name.clone().map(|name| {
            Button::new("argo-sync-journal").small().ghost().icon(Lucide::ScrollText).label("Journal").on_click(
                cx.listener(move |this, _, window, cx| {
                    let name = name.clone();
                    this.on_page(window, cx, move |a, window, cx| a.open_journal(Some(name), window, cx));
                }),
            )
        });
        h_flex()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .children(table)
            .children(journal)
            .child(div().flex_1())
            .child(
                Button::new("argo-sync-close")
                    .small()
                    .outline()
                    .label("Close")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
    }
}

/// A bar filled to `share` with `fill`.
fn bar(share: f32, fill: Hsla, height: f32, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .h(px(height))
        .w_full()
        .rounded_full()
        .bg(theme.muted)
        .child(div().h_full().w(relative(share.clamp(0., 1.))).rounded_full().bg(fill))
}

/// A wave's first member, which tells apart two waves whose number isn't known.
fn first_of(x: &Wave) -> String {
    x.members.first().map_or_default(|m| m.res.name.clone())
}

/// A wave's mark in its row: `✓` done, `⟳` running, `✕` failed, a ring to come (dashed for the
/// last sync's hooks), `–` not run. `live`: in a wave's row, where the one running turns (not
/// in the legend).
fn dot(state: WaveState, past: bool, live: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let color = wave_color(state, cx);
    let ring = div().size(px(20.)).flex_none().rounded_full().flex().items_center().justify_center();
    let icon = |i: Lucide| Icon::new(i).size_3().text_color(theme.background);
    match state {
        WaveState::Done => ring.bg(color).child(icon(Lucide::Check)),
        // The wave running turns in its row; the legend's mark stays still.
        WaveState::Running if live => ring.bg(color).child(turning(12., theme.background)),
        WaveState::Running => ring.bg(color).child(icon(Lucide::LoaderCircle)),
        WaveState::Failed => ring.bg(color).child(icon(Lucide::X)),
        WaveState::ToCome => ring.border_1().border_color(idle(cx)).when(past, Styled::border_dashed),
        WaveState::NotRun => {
            ring.border_1().border_color(idle(cx)).child(Icon::new(Lucide::Minus).size_3().text_color(idle(cx)))
        }
    }
}

/// `HOOK`, before a hook's name.
fn hook_chip(cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    div()
        .flex_none()
        .px_1()
        .rounded_sm()
        .border_1()
        .border_color(muted.opacity(0.5))
        .text_size(px(10.))
        .font_weight(FontWeight::BOLD)
        .text_color(muted)
        .child(selectable("HOOK"))
}

/// What a wave holds, in one line: its hooks by name, then its resources (`etcd-patroni`
/// and its kinds, `34 CronJobs`, `294 resources · 57 Deployments, 34 ConfigMaps…`); a wave
/// running says how many aren't healthy yet, one stopped what never became healthy. In a
/// narrow dialog it wraps between its parts rather than being cut mid-word at the line's edge,
/// and a part wider than the whole line ends with an ellipsis.
fn summary(x: &Wave, stuck: Option<&str>, cx: &App) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let quiet = |t: String| div().min_w_0().truncate().text_color(muted).child(selectable(t));
    let strong = |t: String| div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(selectable(t));
    let mut out = h_flex().flex_wrap().gap_x_1().items_center().overflow_hidden().text_sm();
    if x.state.idle() && x.past_only() {
        let when = if x.state == WaveState::NotRun { "Not run" } else { "Not started" };
        out = out.child(quiet(format!("{when} · last sync ran")));
    }
    let hooks: Vec<&Member> = x.hooks().collect();
    if hooks.len() > 3 {
        out = out.child(hook_chip(cx)).child(strong(crate::plural::count(hooks.len(), "hook")));
    } else {
        for (k, h) in hooks.iter().enumerate() {
            let comma = if k + 1 < hooks.len() { "," } else { "" };
            out = out
                .child(hook_chip(cx))
                .child(strong(h.res.name.clone()))
                .child(quiet(format!("{}{comma}", h.res.kind)));
        }
    }
    let res: Vec<&Member> = x.resources().collect();
    if !res.is_empty() {
        if !hooks.is_empty() {
            out = out.child(quiet("+".into()));
        }
        let kinds = x.kinds();
        let one_name = res.iter().all(|m| m.res.name == res[0].res.name);
        if one_name && res.len() > 1 {
            let ks: Vec<&str> = res.iter().map(|m| m.res.kind.as_str()).collect();
            out = out.child(strong(res[0].res.name.clone())).child(quiet(ks.join(", ")));
        } else if res.len() <= 2 {
            for (k, m) in res.iter().enumerate() {
                let comma = if k + 1 < res.len() { "," } else { "" };
                out = out.child(quiet(m.res.kind.clone())).child(strong(format!("{}{comma}", m.res.name)));
            }
        } else if let [(k, n)] = kinds.as_slice() {
            out = out.child(strong(kind_count(k, *n)));
        } else {
            let top: Vec<String> = kinds.iter().take(3).map(|(k, n)| kind_count(k, *n)).collect();
            out = out
                .child(strong(crate::plural::count(res.len(), "resource")))
                .child(quiet(format!("· {}", top.join(", "))))
                .when(kinds.len() > 3, |o| o.child(quiet(format!("+{} kinds", kinds.len() - 3))));
        }
    }
    let loud = |t: String, c: Hsla| {
        div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).text_color(c).child(selectable(t))
    };
    match x.state {
        WaveState::Running if x.members.iter().any(|m| m.wait == Some(HookWait::Deletion)) => {
            out.child(loud("· deleting its last run".into(), theme.blue))
        }
        WaveState::Running if x.waiting() > 0 && x.members.iter().filter(|m| m.waiting()).all(|m| m.hook) => {
            out.child(loud(format!("· {} running", x.waiting()), theme.blue))
        }
        WaveState::Running if x.waiting() > 0 => {
            out.child(loud(format!("· {} not healthy yet", x.waiting()), theme.blue))
        }
        WaveState::Failed => match (x.members.iter().find(|m| m.failed()), x.members.iter().find(|m| m.waiting())) {
            (Some(m), _) => out.child(loud(format!("· {} failed", m.res.name), theme.danger)),
            (None, Some(m)) => {
                let name = stuck.map_or_else(|| m.res.name.clone(), String::from);
                out.child(loud(format!("· {name} never healthy"), theme.danger))
            }
            (None, None) => out,
        },
        _ => out,
    }
}

/// The time axis over the bars: a tick every round step, about five of them.
fn axis(total: i64, time_w: f32, cx: &App) -> Div {
    let theme = cx.theme();
    let step = [5, 10, 15, 30, 60, 120, 300, 600].into_iter().find(|s| total / s <= 5).unwrap_or(1200);
    let ticks = (0..=total).step_by(step as usize).map(|s| {
        let label = if s == 0 { "0".to_string() } else { sync_phases::clock(s) };
        div()
            .absolute()
            .bottom(px(2.))
            .left(relative(s as f32 / total as f32))
            .text_xs()
            .text_color(theme.muted_foreground)
            .whitespace_nowrap()
            .child(selectable(label))
    });
    h_flex()
        .gap(px(10.))
        .child(div().w(px(DOT_W)).flex_none())
        .child(div().w(px(NUM_W)).flex_none())
        .child(div().flex_1())
        .child(
            div()
                .relative()
                .flex_none()
                .w(px(BAR_COL))
                .h(px(18.))
                .border_b_1()
                .border_color(theme.border)
                .children(ticks),
        )
        .child(div().w(px(time_w)).flex_none())
}

/// What the marks shown say.
fn legend(w: &SyncWaves, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let mark = |state: WaveState, text: &str| {
        h_flex().gap_1p5().items_center().child(dot(state, false, false, cx)).child(selectable(text.to_string()))
    };
    let has = |state: WaveState| w.waves.iter().any(|x| x.state == state);
    let marks = [
        (WaveState::Done, "healthy, next wave started"),
        (WaveState::Running, "applied, waiting to be healthy"),
        (WaveState::Failed, "where the sync stopped"),
        (WaveState::ToCome, "to come"),
        (WaveState::NotRun, "not run"),
    ];
    h_flex()
        .flex_wrap()
        .gap_x_4()
        .gap_y_1()
        .pt_2()
        .text_xs()
        .text_color(muted)
        .children(marks.into_iter().filter(|(s, _)| has(*s)).map(|(s, t)| mark(s, t)))
        .when(w.waves.iter().any(|x| x.hooks().next().is_some()), |h| {
            h.child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(hook_chip(cx))
                    .child(selectable("a Job Argo CD runs and waits for")),
            )
        })
}

/// The developer tools' example of the dialog (`RECOUVRANCE_ACT=page:argo,argo-example-sync:running`,
/// or `:failed`, `:done`): the example's first tab with a sync running in wave 0 (`PreSync`
/// and waves -5 and -3 done, two workloads rolling, one of them crash-looping, wave +10 and
/// `PostSync` to come), stopped there by a timeout, or the last one done; the journal saw it
/// from its start. `:opened` is the sync running, opened 4 minutes in with no journal: its
/// times from Argo CD's data (the hook Jobs' own times, the rest worked out). `:presync` is a
/// sync opened 87 s in while Argo CD deletes the last run of its `PreSync` hook `db-migrate`,
/// before its result lists anything.
/// With `-card` after it (`:running-card`), the same on the Overview, the dialog left closed;
/// with `-stop` (`:running-stop`), what Stop the sync says of it.
/// Nothing is read.
#[cfg(feature = "dev")]
impl ArgoView {
    pub fn demo_sync_dialog(&mut self, which: &str, window: &mut Window, cx: &mut Context<Self>) {
        use std::sync::Arc;

        use serde_json::{Value, json};

        use crate::k8s::argo::dashboard::{Cards, example};
        use crate::k8s::argo::journal::{OpTimes, Seen, Step};
        use crate::k8s::argo::sync_waves::JobTimes;

        let (which, card) = which.strip_suffix("-card").map_or((which, false), |w| (w, true));
        let (which, stop) = which.strip_suffix("-stop").map_or((which, false), |w| (w, true));
        self.demo_dashboard(cx);
        let now = Timestamp::now();
        let ago = |secs: i64| Timestamp::from_second(now.as_second() - secs).unwrap_or(now).to_string();
        let mut read = example::read(example::ENVIRONMENTS[1], now);
        // Each deployment of the history took about five minutes.
        if let Some(history) = read.app.pointer_mut("/status/history").and_then(Value::as_array_mut) {
            for (i, h) in history.iter_mut().enumerate() {
                let Some(at) = h["deployedAt"].as_str().and_then(|t| t.parse::<Timestamp>().ok()) else { continue };
                let took = 270 + 15 * i as i64;
                h["deployStartedAt"] = json!(Timestamp::from_second(at.as_second() - took).unwrap_or(at).to_string());
            }
        }
        if which == "presync" {
            read.app["status"]["operationState"] = json!({
                "phase": "Running",
                "message": "waiting for deletion of hook batch/Job/db-migrate",
                "startedAt": ago(87),
                "operation": {"initiatedBy": {"username": "dev-user"}, "sync": {}},
                "syncResult": {"resources": []},
            });
            // The Job of its last run, being deleted.
            if let Some(Ok(tree)) = &mut read.tree
                && let Some(nodes) = tree.pointer_mut("/nodes").and_then(Value::as_array_mut)
            {
                nodes.push(json!({"group": "batch", "version": "v1", "kind": "Job", "namespace": "shop",
                    "name": "db-migrate", "uid": "db-migrate-old", "createdAt": ago(3 * 3600),
                    "health": {"status": "Healthy"}}));
            }
            read.journal = Some(OpTimes::example(now.as_second(), &[], Vec::new()));
        } else if which != "done" {
            let hook = |name: &str| {
                json!({"group": "batch", "kind": "Job", "namespace": "shop", "name": name, "hookType": "PreSync",
                    "syncPhase": "PreSync", "hookPhase": "Succeeded", "status": "Synced", "message": "job completed"})
            };
            // Argo CD gives every step a `hookPhase`, resources too.
            let applied = |kind: &str, group: &str, name: &str| {
                json!({"group": group, "kind": kind, "namespace": "shop", "name": name, "status": "Synced",
                    "syncPhase": "Sync", "hookPhase": "Succeeded", "message": "configured"})
            };
            let rolling = |name: &str| {
                json!({"group": "apps", "kind": "Deployment", "namespace": "shop", "name": name, "status": "Synced",
                    "syncPhase": "Sync", "hookPhase": "Running", "message": "configured"})
            };
            let seed = json!({"group": "batch", "kind": "Job", "namespace": "shop", "name": "seed-cache",
                "hookType": "Sync", "syncPhase": "Sync", "hookPhase": "Succeeded", "status": "Synced",
                "message": "job completed"});
            let resources = json!([
                hook("db-migrate"),
                hook("refresh-secrets"),
                applied("ConfigMap", "", "shop-config"),
                applied("Service", "", "api"),
                seed,
                applied("Deployment", "apps", "api"),
                rolling("worker-crawl"),
                rolling("worker-mail"),
            ]);
            // The waves: config first, a hook that fills the cache, the workloads, CronJobs last.
            if let Some(status) = read.app.pointer_mut("/status/resources").and_then(Value::as_array_mut) {
                for r in status.iter_mut() {
                    let wave = match (r["kind"].as_str(), r["name"].as_str()) {
                        (Some("ConfigMap" | "Service"), _) => -5,
                        _ => 0,
                    };
                    r["syncWave"] = json!(wave);
                }
                status.push(json!({"group": "batch", "kind": "CronJob", "namespace": "shop", "name": "nightly-report",
                    "status": "Synced", "syncWave": 10}));
                status.push(json!({"group": "batch", "kind": "Job", "namespace": "shop", "name": "seed-cache",
                    "status": "Synced", "syncWave": -3, "hook": true}));
            }
            // When the app saw each step, from the sync's start; the last sync ran a PostSync hook.
            let steps: Vec<Step> = resources.as_array().map_or_default(|r| r.iter().map(Step::of).collect());
            let at: [(i64, i64); 8] = [(3, 20), (3, 18), (21, 24), (21, 23), (26, 61), (62, 80), (62, 62), (62, 62)];
            let notify = Step::of(&json!({"group": "batch", "kind": "Job", "namespace": "shop",
                "name": "notify-release", "hookType": "PostSync", "syncPhase": "PostSync", "hookPhase": "Succeeded"}));
            let (phase, message, started, finished) = if which == "failed" {
                ("Failed", "Operation terminated, triggered by controller sync timeout", 22 * 60, Some(7 * 60))
            } else {
                ("Running", "waiting for healthy state of apps/Deployment/worker-crawl and 1 more resources", 252, None)
            };
            read.app["status"]["operationState"] = json!({
                "phase": phase,
                "message": message,
                "startedAt": ago(started),
                "finishedAt": finished.map(ago),
                "operation": {"initiatedBy": {"username": "dev-user"}, "sync": {}},
                "syncResult": {"resources": resources},
            });
            let t0 = now.as_second() - started;
            let seen: Vec<(&Step, Seen)> = steps
                .iter()
                .zip(at)
                .map(|(st, (first, settled))| (st, Seen { first: t0 + first, settled: t0 + settled }))
                .collect();
            if which == "opened" {
                // Opened now: Argo CD's data alone, the hook Jobs' own times.
                read.journal = Some(OpTimes::example(now.as_second(), &[], vec![notify]));
                let job = |name: &str| ("batch".to_string(), "Job".to_string(), "shop".to_string(), name.to_string());
                let ran = |a: i64, b: i64| JobTimes { start: Some(t0 + a), end: Some(t0 + b) };
                read.hook_jobs = [
                    (job("db-migrate"), ran(3, 20)),
                    (job("refresh-secrets"), ran(3, 18)),
                    (job("seed-cache"), ran(26, 61)),
                ]
                .into_iter()
                .collect();
            } else {
                read.journal = Some(OpTimes::example(t0 + 2, &seen, vec![notify]));
            }
            // worker-mail rolls out: one pod of two starting.
            if let Some(Ok(tree)) = &mut read.tree
                && let Some(nodes) = tree.pointer_mut("/nodes").and_then(Value::as_array_mut)
            {
                for n in nodes.iter_mut() {
                    match (n["kind"].as_str(), n["name"].as_str()) {
                        (Some("Deployment"), Some("worker-mail")) => {
                            n["health"] = json!({"status": "Progressing",
                                "message": "Waiting for rollout to finish: 1 of 2 updated replicas are available..."});
                        }
                        (Some("Pod"), Some("worker-mail-5f2a-1")) => {
                            n["info"] = json!([{"name": "Status Reason", "value": "ContainerCreating"}]);
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Some((_, cards)) = self.dashboard.as_mut().and_then(|d| d.example.as_mut()).and_then(|t| t.get_mut(0)) {
            *cards = Arc::new(Cards::of(read, None, now));
        }
        if stop {
            // What Stop the sync says, without its buttons: the example has no Argo CD to stop.
            let cards = self
                .dashboard
                .as_ref()
                .and_then(|d| d.example.as_ref())
                .and_then(|t| t.first())
                .map(|(_, c)| c.clone());
            if let Some(c) = cards {
                window.open_dialog(cx, move |dialog, _, cx| {
                    dialog
                        .title(selectable("Stop the sync of shop-prod-acme? (example)"))
                        .w(px(640.))
                        .child(super::env_page::stop_body(c.sync_phases.as_ref(), c.sync_waves.as_ref(), cx))
                });
            }
        } else if !card {
            self.open_sync_dialog(window, cx);
        }
        cx.notify();
    }
}
