//! The environment page's Overview, as its mockup was agreed (`maquettes/01-overview.html`,
//! the dashboard pattern of the `PatternFly` design system): rows of cards, each row one
//! subject.
//!
//! 1. The deployment's state: Sync (the state in one big word, one line of cause, the last
//!    sync, its progress while one runs, and History at its foot) beside Versions.
//! 2. What waits: Sync diff, alone, its changes in three columns (to update, to create, to
//!    delete), the prune verdict above them.
//! 3. What runs: Pods (a count and only the exceptions) beside Jobs (the CronJobs, those that
//!    need a look first, each with the runs the cluster still keeps).
//! 4. What breaks: Problems, alone, free to grow.
//!
//! A card says little; its details open in a dialog from its `label ↗` button. No tooltip:
//! what a card means is in its words.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::{Scrollbar, ScrollbarMode};
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::dialogs::{Detail, change_look, detail_button};
use super::list_table::Cell;
use super::versions::Model;
use super::{ArgoView, Dashboard, frame_tinted, frame_toned, run_color};
use crate::k8s::argo;
use crate::k8s::argo::components::{Change, Line};
use crate::k8s::argo::dashboard::crons::{self, CronState};
use crate::k8s::argo::dashboard::{Cards, Category, Node};
use crate::k8s::argo::diagnosis::{Res, span_text};
use crate::k8s::argo::sync_phases::{PhaseName, PhaseState, about, clock};
use crate::k8s::argo::sync_waves::WaveState;
use crate::status::Tone;
use crate::ui::ToneColor as _;
use crate::ui::glyph;
use crate::ui::selectable::selectable;

/// The Sync and Versions cards' width before they grow to share their row.
const HALF: f32 = 460.;
/// The Pods card's width; Jobs takes the rest of its row.
const PODS: f32 = 260.;
const JOBS: f32 = 560.;
/// Lines shown in each column of Sync diff before it scrolls.
const DIFF_ROWS: usize = 5;
/// A line of a Sync diff column: its name, and under it what changes.
const DIFF_ROW_H: f32 = 46.;
/// Sync diff's count of changes, in big.
const DIFF_COUNT_PX: f32 = 32.;
/// A Sync diff column's height: five lines, then it scrolls inside (a bounded card).
const COLUMN_H: f32 = DIFF_ROWS as f32 * DIFF_ROW_H;
/// CronJobs seen at once in the Jobs card, those that need a look first; the others scroll.
const JOBS_ROWS: usize = 5;
/// A CronJob's runs shown, at most (the cluster keeps a few: its history limits).
const RUNS: usize = 8;
/// A run's square.
const SQUARE: f32 = 11.;
/// A CronJob's row in the Jobs card.
const JOB_ROW_H: f32 = 32.;
/// The Pods and Jobs cards' count, in big.
const COUNT_PX: f32 = 30.;
/// The Sync card's badge, round, beside the big word.
const BADGE: f32 = 44.;
/// The Sync card's big word (`Synced`), in pixels.
const WORD_PX: f32 = 34.;
/// A key fact of the Sync card, in pixels.
const FACT_PX: f32 = 17.;
/// The label column of the Sync card's rows (Last sync, History).
const LABEL_W: f32 = 96.;
/// The History bars' height: the longest sync shown.
const BARS_H: f32 = 24.;

impl ArgoView {
    /// The Overview: its four rows of cards.
    pub(super) fn overview(&self, d: &Dashboard, c: &Cards, m: &Model, cx: &mut Context<Self>) -> AnyElement {
        let row = || h_flex().flex_wrap().items_stretch().gap_3();
        // A block, not a flex column, its rows 12 px apart: they stack the same, and a block
        // lays each row out once where a column measured it again first, everything in it
        // included (#1258).
        div()
            .pb_4()
            .when_some(c.note.as_ref(), |v, why| {
                let line = format!("Not read now ({why}): shown as the Applications list has it.");
                v.child(div().mb_3().text_xs().text_color(cx.theme().warning).child(selectable(line)))
            })
            .child(
                row()
                    .child(self.sync_card(d, c, cx).flex_grow(1.).flex_basis(px(HALF)))
                    .child(self.versions_card(c, m, cx).flex_grow(1.).flex_basis(px(HALF))),
            )
            .child(self.diff_columns(c, cx).mt_3())
            .child(
                row()
                    .mt_3()
                    .child(self.pods_card(c, cx).flex_grow(1.).flex_basis(px(PODS)))
                    .child(self.jobs_card(c, cx).flex_grow(3.).flex_basis(px(JOBS))),
            )
            .child(self.problems_panel(d, c, cx).mt_3())
            .into_any_element()
    }

    /// The sync state in one big word beside its badge, in its color; under it the key facts
    /// in a row, each an icon and a few words, a detail in small: the health, what waits in
    /// git and auto-sync; during a sync, what it deploys and who started it when; after a
    /// failure, where it stopped. Then, during a sync, how long it has run against the usual,
    /// its phases, what it waits for and what broke (`sync_lines`); else the last sync (its
    /// result, when, by whom, how long against the usual). At the foot History (how many of
    /// the last syncs succeeded, a bar each as tall as it took, `All syncs ↗`).
    fn sync_card(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let s = &c.state;
        // The environment's verdict over all its Applications (the list's): another one that
        // needs a look is named first, and when the one shown doesn't, its first reason is the
        // big word, in its color, and the card takes the environment's color (#1269).
        let culprits = self.culprits(d, Some(c));
        let shown_is_culprit = culprits.iter().any(|x| x.tab == d.tab);
        let others: Vec<_> = culprits.into_iter().filter(|x| x.tab != d.tab).collect();
        let env_word = others.first().filter(|_| !shown_is_culprit).map(|x| {
            let word = x.why.first().cloned().unwrap_or_default();
            let (icon, color) = if x.tone == Tone::Bad {
                (Lucide::CircleX, theme.danger)
            } else {
                (Lucide::TriangleAlert, theme.warning)
            };
            (word, icon, color)
        });
        let env_tone = (!others.is_empty()).then(|| self.env_verdict(d, Some(c)).1.tone);
        // The big word in the badge's color, in the mockup's colors: a sync running blue,
        // OutOfSync amber even with auto-sync off (the list leaves it grey: how a hand-synced
        // Application waits).
        let word_color = match s.sync.as_str() {
            _ if env_word.is_some() => env_word.as_ref().map_or(theme.danger, |w| w.2),
            "Sync Failed" => theme.danger,
            "Synced" => argo::sync_tone("Synced", c.summary.automated).color(cx),
            "Syncing" => theme.blue,
            _ => theme.warning,
        };
        let health_color = argo::listed_health_tone(&s.health, c.summary.automated).color(cx);
        // Calm as Argo CD sees it: objects in trouble only the tree shows have their own line
        // (`below`), not the card's color.
        let calm = s.degraded.is_empty() && s.health == "Healthy" && c.clean_is_known();
        let running = c.last_sync.as_ref().is_some_and(|l| l.running);
        let mut facts: Vec<Div> = Vec::new();
        if let Some(first) = s.degraded.first() {
            let detail = match s.degraded.len() {
                1 => first.clone(),
                n => format!("{first} and {} more", n - 1),
            };
            facts.push(key_fact(Lucide::CircleX, theme.danger, "Degraded".into(), Some(detail), muted));
        } else if let Some(below) = s.below.as_ref().filter(|_| !running) {
            // During a sync, it has its own line under the phases.
            facts.push(key_fact(Lucide::CircleX, theme.danger, below.clone(), Some("see Problems".into()), muted));
        } else if calm {
            facts.push(key_fact(Lucide::CircleCheck, theme.success, "Healthy".into(), None, muted));
        } else if s.health == "Progressing" {
            facts.push(key_fact(Lucide::LoaderCircle, theme.blue, "Progressing".into(), None, muted));
        } else {
            facts.push(key_fact(Lucide::TriangleAlert, health_color, s.health.clone(), None, muted));
        }
        // Where it stopped: its wave, what never became healthy (or failed), what didn't run.
        let stopped = c.sync_waves.as_ref().filter(|_| s.sync == "Sync Failed").and_then(|w| {
            let at = w.current().filter(|x| x.state == WaveState::Failed)?;
            let mut why: Vec<String> = Vec::new();
            if let Some(m) = at.members.iter().find(|m| m.failed()) {
                why.push(format!("{} failed", m.res.name));
            } else if let Some(name) = super::waves::stuck(at, c.sync_phases.as_ref()) {
                why.push(format!("{name} never healthy"));
            }
            let not_run: Vec<String> = w.idle().map(|x| x.name.clone()).collect();
            match not_run.len() {
                0 => {}
                1..=3 => why.push(format!("{} not run", super::waves::join_and(&not_run))),
                n => why.push(format!("{n} waves not run")),
            }
            Some((format!("Stopped in {}", at.name), (!why.is_empty()).then(|| why.join(" · "))))
        });
        if let Some((text, why)) = stopped {
            facts.push(key_fact(Lucide::TriangleAlert, theme.danger, text, why, muted));
        }
        if running {
            let deploys: Vec<String> = self
                .sync_versions()
                .iter()
                .filter(|ch| ch.changed())
                .map(|ch| format!("{} {}", ch.name, ch.after.clone().unwrap_or_default()))
                .collect();
            if !deploys.is_empty() {
                facts.push(key_fact(
                    Lucide::GitBranch,
                    theme.blue,
                    format!("Deploys {}", deploys.join(", ")),
                    None,
                    muted,
                ));
            }
            // Who started it, and when.
            if let Some(l) = &c.last_sync {
                let now = Timestamp::now();
                let mut said: Vec<String> = l.by.iter().map(|by| format!("by {by}")).collect();
                if let Some(t) = l.started {
                    said.push(format!("{} ago", span_text(now.as_second() - t.as_second())));
                }
                if !said.is_empty() {
                    facts.push(key_fact(Lucide::Minus, muted, said.join(", "), None, muted));
                }
            }
        } else {
            let waiting = if c.components.is_empty() { c.diff.total() } else { c.components.len() };
            facts.push(match waiting {
                0 => key_fact(Lucide::Check, theme.success, "Nothing waiting in git".into(), None, muted),
                1 => key_fact(Lucide::GitBranch, theme.warning, "1 change waiting in git".into(), None, muted),
                n => key_fact(Lucide::GitBranch, theme.warning, format!("{n} changes waiting in git"), None, muted),
            });
            facts.push(if c.summary.automated {
                key_fact(Lucide::RefreshCw, muted, "Auto-sync on".into(), None, muted)
            } else {
                key_fact(Lucide::Minus, muted, "Auto-sync off".into(), None, muted)
            });
        }
        let title = h_flex()
            .items_center()
            .gap_2()
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(selectable("SYNC")))
            .child(div().flex_1())
            // Degraded, OutOfSync, Missing, a sync failed or stuck, or problems listed: the
            // assistant, on the environment.
            .when(self.worth_asking(d, c), |h| {
                h.child(
                    self.ask_button("argo-dash-ask-state", d)
                        .label("Ask the Assistant")
                        .on_click(cx.listener(|this, _, _, cx| this.ask_environment(None, cx))),
                )
            })
            .when(c.last_sync.is_some(), |h| h.child(self.sync_dialog_button(running, cx)));
        // The last sync, when none runs: while one does, the phases say more.
        let last = c.last_sync.as_ref().filter(|l| !l.running).map(|l| {
            let now = Timestamp::now();
            let icon = match l.tone {
                Tone::Good => Some(Lucide::Check),
                Tone::Bad => Some(Lucide::X),
                Tone::Busy => Some(Lucide::LoaderCircle),
                _ => None,
            };
            let tone = run_color(l.tone, cx);
            let result = h_flex()
                .gap_1()
                .items_center()
                .font_weight(FontWeight::BOLD)
                .text_color(tone)
                .children(icon.map(|i| glyph(i, tone).size_4()))
                .child(selectable(l.phase.clone()));
            // When, by whom, how long: one text, its dots faded and a failed sync's time red.
            let mut rest = Dotted::default();
            if let Some(t) = l.finished.or(l.started) {
                rest.item(&format!("{} ago", span_text(now.as_second() - t.as_second())), None);
            }
            if let Some(by) = &l.by {
                rest.item(&format!("by {by}"), None);
            }
            if let Some(secs) = l.seconds(now) {
                let took = format!("took {}", clock(secs));
                rest.item(&took, (l.tone == Tone::Bad).then_some(theme.danger));
                if let Some(u) = c.history.usual {
                    rest.text.push_str(&format!(", usually ~{}", span_text(u)));
                }
            }
            if let Some((n, total)) = l.selective {
                rest.item(&format!("selective: {n} of {}", crate::plural::count(total, "resource")), None);
            }
            let value = h_flex()
                .flex_wrap()
                .items_center()
                .gap_x_2()
                .gap_y_1()
                .min_w_0()
                .text_color(muted)
                .child(result)
                .when(!rest.text.is_empty(), |h| h.child(div().min_w_0().child(rest.selectable())));
            // Argo CD says the same of every sync that went well: only another message is shown.
            let message = l.message.clone().filter(|_| l.tone != Tone::Good);
            card_row(
                "Last sync",
                v_flex().min_w_0().gap_1().child(value).when_some(message, |v, m| {
                    v.child(div().text_sm().text_color(muted).line_clamp(2).child(selectable(m)))
                }),
                cx,
            )
        });
        let (badge_icon, badge_color) = match s.sync.as_str() {
            _ if env_word.is_some() => env_word.as_ref().map_or((Lucide::CircleX, theme.danger), |w| (w.1, w.2)),
            "Sync Failed" => (Lucide::CircleX, theme.danger),
            "Syncing" => (Lucide::LoaderCircle, theme.blue),
            "Synced" if calm => (Lucide::CircleCheck, theme.success),
            "Synced" => (Lucide::TriangleAlert, c.sync_tone().color(cx)),
            _ => (Lucide::TriangleAlert, theme.warning),
        };
        let head = h_flex()
            .gap_4()
            .items_center()
            .child(
                div()
                    .flex_none()
                    .size(px(BADGE))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(badge_color.opacity(0.16))
                    .border_1()
                    .border_color(badge_color.opacity(0.35))
                    .child(if s.sync == "Syncing" && env_word.is_none() {
                        super::waves::turning(28., badge_color).into_any_element()
                    } else {
                        glyph(badge_icon, badge_color).size_7().into_any_element()
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(WORD_PX))
                    .font_weight(FontWeight::BOLD)
                    .text_color(word_color)
                    .child(selectable(env_word.as_ref().map_or_else(|| s.sync.clone(), |w| w.0.clone()))),
            );
        // Another Application that needs a look gives the card the environment's color; else a
        // sync running tints it blue, or Argo CD's own word on it does.
        let frame = match env_tone {
            Some(tone) => frame_toned(Some(tone), cx),
            None if s.sync == "Syncing" => frame_tinted(Some(theme.blue), cx),
            None => frame_toned(Some(c.sync_tone()), cx),
        };
        let others = self.culprit_lines(d, &others, cx);
        // What is above History in a block, 9 px apart: they stack the same, and a block lays
        // each out once where the card's column measured them again first (#1258). The card
        // stays a column: History keeps to its foot when the row makes it taller.
        let gap = |part: Div| part.mt(px(9.));
        let above = div()
            .child(title)
            .child(gap(head))
            .children(others.into_iter().map(gap))
            .child(gap(h_flex().flex_wrap().gap_x_6().gap_y_2().min_w_0().children(facts)))
            .children(self.phases_strip(c, cx).map(gap))
            .children(self.sync_lines(c, running, cx).into_iter().map(gap))
            .children(last.map(gap))
            // A sync that failed: where it stopped, wave by wave.
            .children(
                c.sync_waves
                    .as_ref()
                    .filter(|w| !running && w.outcome == argo::sync_phases::Outcome::Failed)
                    .map(|w| gap(super::waves::strip(w, cx))),
            );
        frame.gap(px(9.)).child(above).child(div().flex_1()).child(self.history_foot(d, c, cx))
    }

    /// While a sync runs, under its phases: what it waits for (`Waiting for worker-crawl and
    /// 10 more to be healthy · 11 workloads rolling out`), and in red a workload that broke
    /// with `Events & logs →` (else what is in trouble, `see Problems`).
    fn sync_lines(&self, c: &Cards, running: bool, cx: &mut Context<Self>) -> Vec<Div> {
        let Some(p) = c.sync_phases.as_ref().filter(|_| running) else { return Vec::new() };
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let line = |icon: Lucide, color: Hsla| {
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_x_1()
                .gap_y_0p5()
                .min_w_0()
                .text_base()
                .text_color(color)
                .child(glyph(icon, color).size_4().flex_none())
        };
        let bold = |text: String| div().font_weight(FontWeight::BOLD).child(selectable(text));
        let rollout = p.phases.iter().find(|x| x.name == PhaseName::Rollout);
        let mut out = Vec::new();
        if let Some(w) = &p.waiting {
            let healthy = w.what.contains("healthy");
            let more = if healthy { (w.more > 0).then(|| format!("and {} more", w.more)) } else { w.more_text() };
            let to = if healthy {
                "to be healthy"
            } else if w.what.contains("deletion") {
                "to be deleted"
            } else {
                "to complete"
            };
            // How many workloads roll out, while Rollout runs (in trouble or not).
            let rolling = rollout
                .filter(|x| matches!(x.state, PhaseState::Running | PhaseState::Problem))
                .map_or(0, |x| x.workloads.iter().filter(|w| w.tone != Tone::Good).count());
            // In which wave: `Wave 0 · waiting for…`.
            let wave = c.sync_waves.as_ref().and_then(|x| x.current()).map(|x| super::waves::capital(&x.name));
            out.push(
                line(Lucide::Timer, theme.blue)
                    .children(wave.map(|x| div().font_weight(FontWeight::SEMIBOLD).child(selectable(format!("{x} ·")))))
                    .child(selectable(if c.sync_waves.as_ref().is_some_and(|x| x.current.is_some()) {
                        "waiting for"
                    } else {
                        "Waiting for"
                    }))
                    .child(bold(w.res.name.clone()))
                    .children(more)
                    .child(selectable(to))
                    .when(rolling > 0, |h| {
                        h.child(selectable(format!("· {} rolling out", crate::plural::count(rolling, "workload"))))
                    }),
            );
        }
        if let Some(w) = rollout.and_then(|x| x.workloads.iter().find(|w| w.tone == Tone::Bad)) {
            let res = w.res.clone();
            out.push(
                line(Lucide::TriangleAlert, theme.danger)
                    .child(bold(w.res.name.clone()))
                    .children(w.reasons.first().map(|r| format!("· {}", r.text())))
                    .child(div().flex_1())
                    .child(
                        Button::new("argo-dash-sync-broke")
                            .xsmall()
                            .outline()
                            .label("Events & logs →")
                            .on_click(cx.listener(move |this, _, window, cx| this.open_panel(res.clone(), window, cx))),
                    ),
            );
        } else if let Some(below) = &c.state.below {
            out.push(
                line(Lucide::TriangleAlert, theme.danger)
                    .child(bold(below.clone()))
                    .child(div().text_color(muted).child(selectable("see Problems"))),
            );
        }
        out
    }

    /// While a sync runs: how long it has run against the usual, as a bar and in words
    /// (`4 min 12 s · usually ~5 min`), then its waves (`waves::strip`).
    fn phases_strip(&self, c: &Cards, cx: &mut Context<Self>) -> Option<Div> {
        let p = c.sync_phases.as_ref()?;
        if !c.last_sync.as_ref().is_some_and(|l| l.running) {
            return None;
        }
        let theme = cx.theme().clone();
        let now = Timestamp::now();
        let bar = p.elapsed(now).map(|took| {
            let share = p.share(now).unwrap_or(0.5);
            v_flex()
                .gap_1p5()
                .child(
                    div()
                        .h(px(10.))
                        .w_full()
                        .rounded(px(5.))
                        .bg(theme.secondary)
                        .child(div().h_full().w(relative(share)).rounded(px(5.)).bg(theme.blue)),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .child(selectable(clock(took))),
                        )
                        .children(p.usual.map(|u| format!("· usually {}", about(u)))),
                )
        });
        Some(v_flex().gap_3().children(bar).children(c.sync_waves.as_ref().map(|w| super::waves::strip(w, cx))))
    }

    /// History at the Sync card's foot: the last deployments and the failed syncs known among
    /// them (`8 deployments · 2 failed seen by this app`: Argo CD keeps only successes), a bar
    /// each (oldest on the left, as tall as it took, a failed one red), and `All syncs ↗` for
    /// the History dialog. No success rate: the failures Argo CD forgot can't be counted.
    fn history_foot(&self, _d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let h = &c.history;
        if h.dots.is_empty() {
            return card_row("History", div().text_color(muted).child(selectable("No deployment yet.")), cx);
        }
        let all = detail_button("argo-dash-history", "All syncs")
            .on_click(cx.listener(|this, _, window, cx| this.open_detail(Detail::History, window, cx)));
        // A bar per sync, as tall as it took against the longest shown (full when Argo CD
        // doesn't say); a failed one red and outlined, not by color alone.
        let longest = h.dots.iter().filter_map(|x| x.took).max().unwrap_or(0).max(1);
        // The sync running, last, in blue: as tall as it has run so far.
        let so_far = c
            .sync_phases
            .as_ref()
            .filter(|_| c.last_sync.as_ref().is_some_and(|l| l.running))
            .and_then(|p| p.elapsed(Timestamp::now()));
        let running_bar = so_far.map(|t| {
            div().w(px(9.)).h(relative((t as f32 / longest as f32).clamp(0.12, 1.))).rounded_t_sm().bg(theme.blue)
        });
        let bars = h_flex()
            .h(px(BARS_H))
            .items_end()
            .gap_1()
            .flex_none()
            .children(h.dots.iter().map(|dot| {
                let share = dot.took.map_or(1., |t| (t as f32 / longest as f32).max(0.12));
                let bar = div().w(px(9.)).h(relative(share)).rounded_t_sm();
                if dot.ok {
                    bar.bg(theme.success)
                } else {
                    bar.border_1().border_color(theme.danger).bg(theme.danger.opacity(0.3))
                }
            }))
            .children(running_bar);
        card_row(
            "History",
            h_flex()
                .w_full()
                .items_center()
                .gap_3()
                // The deployments Argo CD keeps (successes only), and the failed syncs known:
                // its last operation, and those this app saw (Argo CD forgets them).
                .child(
                    h_flex()
                        .items_baseline()
                        .gap_1p5()
                        .flex_wrap()
                        .child(
                            div().text_2xl().font_weight(FontWeight::BOLD).child(selectable(h.succeeded.to_string())),
                        )
                        .child(div().text_color(muted).child(selectable(if h.succeeded == 1 {
                            "deployment"
                        } else {
                            "deployments"
                        })))
                        .when(h.failed > 0, |v| {
                            v.child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.danger)
                                    .child(selectable(format!("· {} failed", h.failed))),
                            )
                            .when(h.seen_failed > 0, |v| {
                                let seen = if h.seen_failed == h.failed {
                                    "seen by this app".to_string()
                                } else {
                                    format!("({} seen by this app)", h.seen_failed)
                                };
                                v.child(div().text_sm().text_color(muted).child(selectable(seen)))
                            })
                        }),
                )
                .child(div().flex_1())
                .child(bars)
                .child(all),
            cx,
        )
    }

    /// What a sync would change, by component, in three columns: to update (an image, a
    /// setting), to create, to delete (needs Prune). Its count in big, the prune verdict above
    /// the columns, `All changes ↗` for the Sync diff dialog. With nothing to sync, one line.
    fn diff_columns(&self, c: &Cards, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let total = c.diff.total();
        let all = detail_button("argo-dash-diff", "All changes")
            .on_click(cx.listener(|this, _, window, cx| this.open_detail(Detail::SyncDiff, window, cx)));
        let title = |cx: &App| {
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().muted_foreground)
                        .child(selectable("SYNC DIFF")),
                )
                .child(div().flex_1())
        };
        // A list's copy holds no resources: what differs isn't known, only that something does.
        if total == 0 && c.note.is_some() && c.summary.sync != "Synced" {
            return frame_toned(None, cx).child(title(cx)).child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(selectable(format!("{}: what differs wasn't read.", c.summary.sync))),
            );
        }
        if total == 0 && c.components.is_empty() {
            return frame_toned(None, cx).child(title(cx)).child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.success)
                            .child(selectable("In sync")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(selectable("Nothing to sync: the cluster matches git.")),
                    ),
            );
        }
        let lines = &c.components;
        let update: Vec<_> = lines.iter().filter(|l| matches!(l.change, Change::Image | Change::Changed)).collect();
        let create: Vec<_> = lines.iter().filter(|l| l.change == Change::Added).collect();
        let delete: Vec<_> = lines.iter().filter(|l| l.change == Change::Removed).collect();
        let n = lines.len().max(if lines.is_empty() { total } else { 0 });
        // Where each column is scrolled (the dashboard keeps it; a new one while none shows).
        let handles: [ScrollHandle; 3] =
            self.dashboard.as_ref().map_or_else(Default::default, |d| d.scrolls.diff.clone());
        let column = |sign: &str,
                      name: &str,
                      tone: Hsla,
                      rows: &[&Line],
                      extra: Option<&str>,
                      handle: &ScrollHandle,
                      cx: &App| {
            let theme = cx.theme();
            v_flex()
                .flex_1()
                .flex_basis(px(0.))
                .min_w(px(220.))
                .gap_1()
                .pt_2()
                .border_t_2()
                .border_color(tone)
                .child(
                    h_flex()
                        .items_baseline()
                        .gap(px(6.))
                        .text_color(tone)
                        .font_weight(FontWeight::BOLD)
                        .child(
                            div()
                                .w(px(16.))
                                .flex_none()
                                .text_lg()
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .font_family(theme.mono_font_family.clone())
                                .child(selectable(sign.to_string())),
                        )
                        .child(div().text_sm().child(selectable(name.to_uppercase())))
                        .child(div().text_base().child(selectable(rows.len().to_string())))
                        .when_some(extra, |h, e| {
                            h.child(
                                div().text_sm().font_weight(FontWeight::SEMIBOLD).child(selectable(format!("· {e}"))),
                            )
                        }),
                )
                .when(rows.is_empty(), |v| {
                    v.child(div().text_sm().text_color(theme.muted_foreground).child(selectable("Nothing")))
                })
                .when(!rows.is_empty(), |v| {
                    v.child(scroll_list(
                        v_flex().id(SharedString::from(format!("argo-dash-diff-col-{name}"))).children(
                            rows.iter().enumerate().map(|(i, l)| {
                                change_row(l, cx)
                                    .flex_none()
                                    .py_1()
                                    .when(i > 0, |d| d.border_t_1().border_color(theme.border))
                            }),
                        ),
                        handle,
                        COLUMN_H,
                        (rows.len() > DIFF_ROWS).then_some(DIFF_ROW_H),
                        cx,
                    ))
                })
        };
        let counts = [
            (update.len(), "~", "to update", theme.warning),
            (create.len(), "+", "to create", theme.success),
            (delete.len(), "−", "to delete", theme.danger),
        ];
        // `~ 2 to update · + 1 to create · − 3 to delete`, each in its color.
        let mut summary = Vec::new();
        for (k, sign, word, color) in counts.iter().filter(|(k, ..)| *k > 0) {
            if !summary.is_empty() {
                summary.push(div().text_color(muted).child(selectable("·")));
            }
            summary.push(
                div().text_color(*color).font_weight(FontWeight::BOLD).child(selectable(format!("{sign} {k} {word}"))),
            );
        }
        frame_toned(None, cx)
            .gap(px(10.))
            .child(title(cx).child(all))
            .child(
                h_flex()
                    .items_center()
                    .gap_4()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .items_baseline()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(px(DIFF_COUNT_PX))
                                    .font_weight(FontWeight::BOLD)
                                    .line_height(relative(1.))
                                    .text_color(theme.warning)
                                    .child(selectable(n.to_string())),
                            )
                            .child(div().text_base().text_color(muted).child(selectable(if n == 1 {
                                "change"
                            } else {
                                "changes"
                            }))),
                    )
                    .child(
                        states_bar(
                            &[
                                (update.len(), theme.warning),
                                (create.len(), theme.success),
                                (delete.len(), theme.danger),
                            ],
                            cx,
                        )
                        .flex_none()
                        .w(px(150.))
                        .h(px(8.)),
                    )
                    .child(h_flex().gap_1p5().text_sm().children(summary)),
            )
            // The prune verdict is the dialog's, at its top: none on the Overview.
            .when(!lines.is_empty(), |v| {
                v.child(
                    h_flex()
                        .items_start()
                        .flex_wrap()
                        .gap(px(18.))
                        .child(column("~", "To update", theme.warning, &update, None, &handles[0], cx))
                        .child(column("+", "To create", theme.success, &create, None, &handles[1], cx))
                        .child(column(
                            "−",
                            "To delete",
                            theme.danger,
                            &delete,
                            (!delete.is_empty()).then_some("needs Prune"),
                            &handles[2],
                            cx,
                        )),
                )
            })
            .when(lines.is_empty(), |v| v.child(div().text_sm().text_color(muted).child(selectable(c.diff.text()))))
    }

    /// The pods: their count in big beside a check, then only the exceptions, each a button
    /// to the Pods dialog (`⚠ 5 in trouble ↗`, `◌ 2 starting ↗`); at the bottom, one bar of
    /// their states.
    fn pods_card(&self, c: &Cards, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let pods = &c.problems.pods;
        let all = pods.len();
        let (bad, starting) = c.problems.pod_counts();
        // Running, and those run to completion: nothing to look at.
        let good = all - bad - starting;
        let open = detail_button("argo-dash-pods", "All pods")
            .on_click(cx.listener(|this, _, window, cx| this.open_detail_tab(Detail::Pods, 0, window, cx)));
        let frame = frame_toned(None, cx).px_4().py_3().gap(px(10.)).child(head("Pods", open, cx));
        if !c.problems.from_tree {
            return frame.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(selectable("The pods weren't read: the resource tree couldn't be.")),
            );
        }
        let exception =
            |id: &'static str, icon: Lucide, color: Hsla, label: String, tab: usize, cx: &mut Context<Self>| {
                exception_button(id, icon, color, label, cx).on_click(
                    cx.listener(move |this, _, window, cx| this.open_detail_tab(Detail::Pods, tab, window, cx)),
                )
            };
        let exceptions = [
            (bad > 0).then(|| {
                exception("argo-dash-pods-bad", Lucide::TriangleAlert, theme.danger, format!("{bad} in trouble"), 1, cx)
            }),
            (starting > 0).then(|| {
                exception(
                    "argo-dash-pods-starting",
                    Lucide::LoaderCircle,
                    theme.blue,
                    format!("{starting} starting"),
                    2,
                    cx,
                )
            }),
        ];
        let calm = bad == 0 && starting == 0;
        frame
            .child(big_count(all, if all == 1 { "pod" } else { "pods" }, calm.then_some("all running"), cx))
            .when(!calm, |v| v.child(v_flex().items_start().gap(px(6.)).children(exceptions.into_iter().flatten())))
            .when(all > 0, |v| {
                v.child(
                    div()
                        .mt_auto()
                        .pt_1()
                        .child(states_bar(&[(good, theme.success), (starting, theme.blue), (bad, theme.danger)], cx)),
                )
            })
    }

    /// The CronJobs: how many in big beside a check, those to look at counted (`⊗ 3 failed`,
    /// `⚠ 1 late`, `◌ 1 running`, `– 1 suspended`); then a row each, five seen at once and
    /// the others under them as it scrolls: those to look at first, with what is wrong in a
    /// few words, then the others by when they run next. Under them, how many are fine and
    /// which runs next. `All jobs ↗` opens them in the Jobs dialog.
    fn jobs_card(&self, c: &Cards, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let open = detail_button("argo-dash-jobs", "All jobs")
            .on_click(cx.listener(|this, _, window, cx| this.open_detail_tab(Detail::Jobs, 0, window, cx)));
        let frame = frame_toned(None, cx).px_4().py_3().gap(px(10.)).child(head("Jobs", open, cx));
        let sorted = crons(c);
        if sorted.is_empty() {
            return frame.child(div().text_sm().text_color(muted).child(selectable("No CronJob.")));
        }
        let count = |s: CronState| sorted.iter().filter(|(_, x)| *x == s).count();
        // Each count opens the Jobs dialog: on Failed for the failed ones, else on those that
        // need attention.
        let counts: Vec<_> = [CronState::Failed, CronState::Late, CronState::Running, CronState::Suspended]
            .into_iter()
            .filter_map(|s| {
                let (icon, color) = cron_look(s, cx);
                let n = count(s);
                let tab = if s == CronState::Failed { 1 } else { 2 };
                (n > 0).then(|| {
                    h_flex()
                        .id(SharedString::from(format!("argo-dash-jobs-count-{s:?}")))
                        .self_center()
                        .ml_3()
                        .gap_1()
                        .text_color(color)
                        .font_weight(FontWeight::BOLD)
                        .cursor_pointer()
                        .hover(Styled::underline)
                        .child(glyph(icon, color).size_4())
                        .child(selectable(format!("{n} {}", state_word(s))))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.open_detail_tab(Detail::Jobs, tab, window, cx)),
                        )
                })
            })
            .collect();
        let fine = count(CronState::Fine);
        let watch = sorted.len() - fine;
        let now = Timestamp::now();
        let next = crons::next_run(&c.crons)
            .map(|(name, t)| format!(" Next: {name} {}.", crons::when(t, now, &TimeZone::system())));
        let others = match (fine, watch == 0) {
            (0, _) => String::new(),
            (n, true) => format!("All {}: last run OK.", crate::plural::count(n, "CronJob")),
            (n, false) => format!("The other {}: last run OK.", crate::plural::count(n, "CronJob")),
        };
        let foot = format!("{others}{}", next.unwrap_or_default());
        frame
            .child(
                h_flex()
                    .items_baseline()
                    .gap_2()
                    .flex_wrap()
                    .child(big_count(sorted.len(), if sorted.len() == 1 { "CronJob" } else { "CronJobs" }, None, cx))
                    .children(counts),
            )
            .children(self.dashboard.as_ref().map(|d| d.scrolls.jobs.clone()).map(|handle| {
                let rows = v_flex()
                    .id("argo-dash-jobs-rows")
                    .children(sorted.iter().enumerate().map(|(i, (n, s))| self.cron_row(i, c, n, *s, cx)));
                // Rows of one height: all of them fit, or the list scrolls.
                if sorted.len() > JOBS_ROWS {
                    scroll_list(rows, &handle, JOBS_ROWS as f32 * JOB_ROW_H, Some(JOB_ROW_H), cx)
                } else {
                    unscrolled(rows)
                }
            }))
            .when(!foot.trim().is_empty(), |v| {
                v.child(div().mt_auto().text_sm().text_color(muted).child(selectable(foot.trim().to_string())))
            })
    }

    /// One CronJob: its state's icon and its name, its schedule, its last runs (a square
    /// each, oldest on the left: green done, red crossed failed, blue running, an amber
    /// dashed one for a run it missed), what is wrong in a few words in its color: a row of
    /// the Jobs card (the CronJobs dialog has a table, `cron_cells`).
    pub(super) fn cron_row(&self, i: usize, c: &Cards, n: &Node, state: CronState, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let runs = runs(c, n);
        let spec = c.crons.get(&(n.res.namespace.clone(), n.res.name.clone()));
        let (icon, color) = cron_look(state, cx);
        let square = |t: Tone| run_square(t, cx);
        let missed = (state == CronState::Late).then(|| missed_square(cx));
        let words = crons::words(state, n, &runs, spec, Timestamp::now(), &TimeZone::system());
        h_flex()
            .gap(px(14.))
            .items_center()
            .flex_none()
            .h(px(JOB_ROW_H))
            .when(i > 0, |h| h.border_t_1().border_color(theme.border))
            .child(
                h_flex()
                    .flex_basis(px(0.))
                    .flex_grow(1.3)
                    .min_w_0()
                    .gap(px(7.))
                    .child(glyph(icon, color).size_4().flex_none())
                    .child(
                        div().min_w_0().truncate().font_weight(FontWeight::BOLD).child(selectable(n.res.name.clone())),
                    ),
            )
            .child(
                div()
                    .flex_basis(px(0.))
                    .flex_grow(1.)
                    .min_w_0()
                    .truncate()
                    .text_color(muted)
                    .child(selectable(spec.map_or_else(String::new, |s| s.schedule.clone()))),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w(px((RUNS + 1) as f32 * (SQUARE + 3.)))
                    .gap(px(3.))
                    .children(runs.iter().map(|r| square(r.tone)))
                    .children(missed),
            )
            .child(
                div()
                    .flex_basis(px(0.))
                    .flex_grow(1.5)
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .when(state != CronState::Fine, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .text_color(if state == CronState::Fine { muted } else { color })
                    .child(selectable(words)),
            )
    }
}

/// The CronJobs of the tree, each with where it stands, worst first (failed, late, running,
/// suspended...) by name, then those that are fine by when they run next.
pub(super) fn crons(c: &Cards) -> Vec<(&Node, CronState)> {
    let spec = |n: &Node| c.crons.get(&(n.res.namespace.clone(), n.res.name.clone()));
    let mut out: Vec<(&Node, CronState)> = c
        .nodes
        .iter()
        .filter(|n| n.category == Category::Jobs && n.res.kind == "CronJob")
        .map(|n| (n, CronState::of(n, spec(n))))
        .collect();
    // Those that are fine by their next run (one that doesn't say last); the others by name.
    let next = |n: &Node, s: CronState| {
        if s == CronState::Fine { spec(n).and_then(|x| x.next).map_or(i64::MAX, Timestamp::as_second) } else { 0 }
    };
    out.sort_by(|(a, x), (b, y)| (x, next(a, *x), &a.res.name).cmp(&(y, next(b, *y), &b.res.name)));
    out
}

/// A run of a CronJob, a square in its color: green done, red crossed failed, blue running.
pub(super) fn run_square(t: Tone, cx: &App) -> Div {
    let theme = cx.theme();
    let fill = match t {
        Tone::Good => theme.success,
        Tone::Bad => theme.danger,
        Tone::Busy => theme.blue,
        Tone::Done => theme.muted_foreground,
    };
    div()
        .flex_none()
        .size(px(SQUARE))
        .rounded_sm()
        .bg(fill)
        .flex()
        .items_center()
        .justify_center()
        .when(t == Tone::Bad, |d| d.child(glyph(Lucide::X, crate::app::card_bg(cx)).size_2()))
}

/// A run a CronJob missed: an amber dashed square.
pub(super) fn missed_square(cx: &App) -> Div {
    div().flex_none().size(px(SQUARE)).rounded_sm().border_2().border_dashed().border_color(cx.theme().warning)
}

/// The one way to look into a CronJob in `state`: its last run that failed (`Last run's logs
/// →`), the one running (`Logs →`), else itself (`Events →`); nothing when it is fine.
fn look_into(state: CronState, n: &Node, runs: &[&Node]) -> Option<(Res, &'static str)> {
    match state {
        CronState::Failed => {
            runs.iter().rev().find(|r| r.tone == Tone::Bad).map(|r| (r.res.clone(), "Last run's logs →"))
        }
        CronState::Running => runs.iter().rev().find(|r| r.tone == Tone::Busy).map(|r| (r.res.clone(), "Logs →")),
        _ => None,
    }
    .or_else(|| (state != CronState::Fine).then(|| (n.res.clone(), "Events →")))
}

/// A CronJob as a row of the CronJobs dialog's table: its state's icon and its name, its
/// schedule, its runs, what is wrong in a few words, and the way to look into it.
pub(super) fn cron_cells(c: &Cards, n: &Node, state: CronState, cx: &App) -> Vec<Cell> {
    let theme = cx.theme();
    let runs = runs(c, n);
    let spec = c.crons.get(&(n.res.namespace.clone(), n.res.name.clone()));
    let (icon, color) = cron_look(state, cx);
    let words = crons::words(state, n, &runs, spec, Timestamp::now(), &TimeZone::system());
    let fine = state == CronState::Fine;
    vec![
        Cell::Mark { icon, color, text: n.res.name.clone().into(), text_color: Some(theme.foreground), bold: true },
        Cell::muted(spec.map_or_else(String::new, |s| s.schedule.clone())),
        Cell::Runs { tones: runs.iter().map(|r| r.tone).collect(), missed: state == CronState::Late },
        Cell::Text { text: words.into(), mono: false, muted: fine, bold: !fine, color: (!fine).then_some(color) },
        look_into(state, n, &runs).map_or(Cell::Empty, |(res, label)| Cell::Open { label: label.into(), res }),
    ]
}

/// A CronJob state's icon and color: failed red, late amber, running blue, the others grey
/// (fine green).
fn cron_look(state: CronState, cx: &App) -> (Lucide, Hsla) {
    let theme = cx.theme();
    match state {
        CronState::Failed => (Lucide::CircleX, theme.danger),
        CronState::Late => (Lucide::TriangleAlert, theme.warning),
        CronState::Running => (Lucide::LoaderCircle, theme.blue),
        CronState::Suspended => (Lucide::Minus, theme.muted_foreground),
        CronState::Other => (Lucide::Info, theme.muted_foreground),
        CronState::Fine => (Lucide::CircleCheck, theme.success),
    }
}

/// How the Jobs card counts CronJobs in `state`: `3 failed`, `1 late`...
fn state_word(state: CronState) -> &'static str {
    match state {
        CronState::Failed => "failed",
        CronState::Late => "late",
        CronState::Running => "running",
        CronState::Suspended => "suspended",
        CronState::Other => "to look at",
        CronState::Fine => "fine",
    }
}

/// A card's title in small capitals on the left, its button on the right.
fn head(title: &str, button: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().muted_foreground)
                .child(selectable(title.to_uppercase())),
        )
        .child(div().flex_1())
        .child(button)
}

/// A count in big, its noun, a green check beside them, and with `calm` a few words after it
/// (`77 pods ✓ all running`).
fn big_count(n: usize, noun: &str, calm: Option<&str>, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .items_baseline()
        .gap_2()
        .child(
            div()
                .text_size(px(COUNT_PX))
                .font_weight(FontWeight::BOLD)
                .line_height(relative(1.))
                .child(selectable(n.to_string())),
        )
        .child(div().text_base().text_color(theme.muted_foreground).child(selectable(noun.to_string())))
        .child(
            h_flex()
                .self_center()
                .ml_1p5()
                .gap_1()
                .text_color(theme.success)
                .font_weight(FontWeight::SEMIBOLD)
                .child(glyph(Lucide::CircleCheck, theme.success).size_5())
                .children(calm.map(str::to_string)),
        )
}

/// A button for one exception of a card, outlined in its color: its icon, how many and what
/// (`5 in trouble`), and `↗`.
fn exception_button(id: &'static str, icon: Lucide, color: Hsla, label: String, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    h_flex()
        .id(id)
        .flex_none()
        .items_center()
        .gap_1p5()
        .h(px(26.))
        .px_2p5()
        .rounded(px(7.))
        .border_1()
        .border_color(theme.border.blend(color.opacity(0.5)))
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .cursor_pointer()
        .hover(|s| s.bg(color.opacity(0.08)))
        .child(glyph(icon, color).size_3p5())
        .child(selectable(label))
        .child(div().text_xs().opacity(0.8).child(selectable("↗")))
}

/// The runs the cluster still keeps of the CronJob `cron` (its Jobs, oldest first), the last
/// `RUNS` of them, as worked out with the cards (`Cards::cron_runs`).
pub(super) fn runs<'a>(c: &'a Cards, cron: &Node) -> Vec<&'a Node> {
    let key = (cron.res.namespace.clone(), cron.res.name.clone());
    let all = c.cron_runs.get(&key).map_or(&[][..], Vec::as_slice);
    all[all.len().saturating_sub(RUNS)..].iter().filter_map(|&i| c.nodes.get(i)).collect()
}

/// Items on one line of text, a faded dot before each (`· 6 h ago  ·  by autosync`), any in a
/// color of its own: what a row of small texts, each with its own layout, said (#1258). Two
/// spaces each side of a dot: the gap the row had.
#[derive(Default)]
struct Dotted {
    text: String,
    highlights: Vec<(std::ops::Range<usize>, HighlightStyle)>,
}

impl Dotted {
    fn item(&mut self, item: &str, color: Option<Hsla>) {
        if !self.text.is_empty() {
            self.text.push_str("  ");
        }
        let dot = self.text.len();
        self.text.push('·');
        self.highlights.push((dot..self.text.len(), HighlightStyle { fade_out: Some(0.5), ..Default::default() }));
        self.text.push_str("  ");
        let start = self.text.len();
        self.text.push_str(item);
        if let Some(color) = color {
            self.highlights.push((start..self.text.len(), HighlightStyle { color: Some(color), ..Default::default() }));
        }
    }

    fn selectable(self) -> crate::ui::selectable::Selectable {
        selectable(self.text).with_highlights(self.highlights)
    }
}

/// A key fact of the Sync card: an icon and a few words in their color, a detail in small
/// (`Degraded` `worker-crawl and 1 more`).
fn key_fact(icon: Lucide, color: Hsla, text: String, detail: Option<String>, muted: Hsla) -> Div {
    h_flex()
        .gap_2()
        .items_center()
        .min_w_0()
        .max_w_full()
        .text_size(px(FACT_PX))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(glyph(icon, color).size_4().flex_none())
        .child(div().min_w_0().truncate().child(selectable(text)))
        .children(detail.map(|d| {
            div().min_w_0().truncate().text_sm().font_weight(FontWeight::NORMAL).text_color(muted).child(selectable(d))
        }))
}

/// A row of the Sync card under a thin line: its label in a column on the left, its value.
fn card_row(label: &str, value: impl IntoElement, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .items_center()
        .gap_3()
        .pt_2()
        .border_t_1()
        .border_color(theme.foreground.opacity(0.1))
        .child(
            div()
                .w(px(LABEL_W))
                .flex_none()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(selectable(label.to_uppercase())),
        )
        .child(div().flex_1().min_w_0().child(value))
}

/// A list that scrolls inside a card, `max` high: its scrollbar always shown (else nothing
/// says there is more), and with `fade` its last line fading out, `fade` high. `handle` keeps
/// where it is scrolled from frame to frame.
pub(super) fn scroll_list(list: Stateful<Div>, handle: &ScrollHandle, max: f32, fade: Option<f32>, cx: &App) -> Div {
    div()
        .relative()
        .child(list.max_h(px(max)).pr_3().overflow_y_scroll().track_scroll(handle))
        .children(fade.map(|h| fade_below(h, cx)))
        .child(Scrollbar::vertical(handle).mode(ScrollbarMode::Always))
}

/// A list `scroll_list` would show whole, where it stands in it: with the room its scrollbar
/// takes, but no scroll container or scrollbar, which would cost on every frame and never
/// show (#1258).
fn unscrolled(list: Stateful<Div>) -> Div {
    div().child(list.pr_3())
}

/// Over the bottom of a list that scrolls, `height` high: its last line fades out, to say
/// there is more below.
pub(super) fn fade_below(height: f32, cx: &App) -> Div {
    let card = crate::app::card_bg(cx);
    div().absolute().left_0().right_0().bottom_0().h(px(height)).bg(linear_gradient(
        180.,
        linear_color_stop(card.opacity(0.), 0.),
        linear_color_stop(card, 1.),
    ))
}

/// The whole width split by counts, each part in its color, a thin gap between them (the
/// pods running, starting, in trouble; what a sync changes, narrower).
fn states_bar(parts: &[(usize, Hsla)], cx: &App) -> Div {
    let shown: Vec<_> = parts.iter().filter(|(n, _)| *n > 0).collect();
    let last = shown.len().saturating_sub(1);
    // Rounded at both ends: the parts at the ends are, a clip wouldn't round them.
    h_flex().w_full().h(px(10.)).gap(px(2.)).rounded(px(5.)).bg(cx.theme().secondary).children(
        shown.iter().enumerate().map(|(i, (n, color))| {
            div()
                .h_full()
                .flex_basis(px(0.))
                .flex_grow(*n as f32)
                .bg(*color)
                .when(i == 0, |d| d.rounded_l(px(5.)))
                .when(i == last, |d| d.rounded_r(px(5.)))
        }),
    )
}

/// One change of the Sync diff: its round icon, the component's name in bold, and under it
/// what changes (`v26.12.1 → v26.12.2`) and where (`webserver, worker-crawl`). The Overview's
/// columns and the Sync popup show the same rows.
pub(super) fn change_row(l: &Line, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let (icon, tone) = change_look(l.change);
    let color = tone.color(cx);
    let under = [l.what.clone().unwrap_or_default(), l.detail.clone(), l.also.clone().unwrap_or_default()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    h_flex()
        .gap(px(9.))
        .items_center()
        .min_w_0()
        .child(
            div()
                .flex_none()
                .size(px(26.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(color.opacity(0.14))
                .child(glyph(icon, color).size_3p5()),
        )
        .child(
            v_flex()
                .min_w_0()
                .child(div().font_weight(FontWeight::BOLD).truncate().child(selectable(l.name.clone())))
                .when(!under.is_empty(), |v| {
                    v.child(div().text_sm().text_color(muted).truncate().child(selectable(under)))
                }),
        )
}

#[cfg(test)]
mod tests {
    use gpui_kit::{HighlightStyle, red};

    use super::Dotted;

    #[test]
    fn dotted_items_fade_their_dots_and_color_only_their_own_words() {
        let mut d = Dotted::default();
        d.item("6 h ago", None);
        d.item("took 1 s", Some(red()));
        assert_eq!(d.text, "·  6 h ago  ·  took 1 s");
        let faded = HighlightStyle { fade_out: Some(0.5), ..Default::default() };
        let red = HighlightStyle { color: Some(red()), ..Default::default() };
        let parts: Vec<(&str, HighlightStyle)> = d.highlights.iter().map(|(r, h)| (&d.text[r.clone()], *h)).collect();
        assert_eq!(parts, [("·", faded), ("·", faded), ("took 1 s", red)]);
    }
}

#[cfg(all(test, feature = "dev"))]
mod layout_tests {
    use gpui_kit::component::{h_flex, v_flex};
    // Not `gpui_kit::*`: its `test` macro would shadow the `#[test]` that `#[gpui_kit::test]` expands to.
    use gpui_kit::{
        Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, ScrollHandle,
        Styled as _, TestAppContext, Window, div, px,
    };

    use super::super::frame_tinted;
    use super::{scroll_list, unscrolled};

    /// The Overview's rows as a block (`block`), or in the flex column they were in before,
    /// with a card of each kind: one that keeps its foot down as the Sync card does (its top
    /// part a block or a column too), others plain.
    struct Overview {
        block: bool,
    }

    fn mark(name: &'static str) -> gpui_kit::Div {
        div().debug_selector(move || name.to_string())
    }

    impl Render for Overview {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let block = self.block;
            let text = |s: &'static str| div().child(s);
            // A card whose foot stays at its bottom, its parts 9 px apart.
            let parts = [text("SYNC"), text("Synced"), text("Healthy · Nothing waiting in git"), text("Last sync")];
            let top = if block {
                div().children(parts.into_iter().enumerate().map(|(i, p)| if i > 0 { p.mt(px(9.)) } else { p }))
            } else {
                v_flex().gap(px(9.)).children(parts)
            };
            let sync = if block {
                frame_tinted(None, cx).gap(px(9.)).child(top).child(div().flex_1()).child(mark("foot").child("History"))
            } else {
                // Before: every part a child of the card's column.
                frame_tinted(None, cx)
                    .gap(px(9.))
                    .child(text("SYNC"))
                    .child(text("Synced"))
                    .child(text("Healthy · Nothing waiting in git"))
                    .child(text("Last sync"))
                    .child(div().flex_1())
                    .child(mark("foot").child("History"))
            };
            let tall = frame_tinted(None, cx).children((0..12).map(|_| text("a line of the Versions card")));
            let row = |a: gpui_kit::Div, b: gpui_kit::Div| {
                h_flex()
                    .flex_wrap()
                    .items_stretch()
                    .gap_3()
                    .child(a.flex_grow(1.).flex_basis(px(260.)))
                    .child(b.flex_grow(1.).flex_basis(px(260.)))
            };
            let note = mark("note").text_xs().child("Not read now");
            let first = mark("row1").child(row(sync, tall));
            let diff = mark("diff").child(frame_tinted(None, cx).child(text("SYNC DIFF")));
            let second =
                mark("row2").child(row(frame_tinted(None, cx).child("PODS"), frame_tinted(None, cx).child("JOBS")));
            let problems = mark("problems").child(frame_tinted(None, cx).child("PROBLEMS"));
            let page = if block {
                div()
                    .pb_4()
                    .child(note.mb_3())
                    .child(first)
                    .child(diff.mt_3())
                    .child(second.mt_3())
                    .child(problems.mt_3())
            } else {
                v_flex().gap_3().pb_4().child(note).child(first).child(diff).child(second).child(problems)
            };
            div().w(px(700.)).child(page)
        }
    }

    fn drawn(cx: &mut TestAppContext, block: bool) -> Vec<Bounds<Pixels>> {
        let (_, cx) = cx.add_window_view(|_, _| Overview { block });
        cx.update(|window, cx| drop(window.draw(cx)));
        ["note", "row1", "diff", "row2", "problems", "foot"]
            .map(|m| cx.debug_bounds(m).unwrap_or_else(|| panic!("{m} is drawn")))
            .to_vec()
    }

    #[gpui_kit::test]
    fn the_overview_as_a_block_lays_its_rows_out_as_the_flex_column_did(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (block, column) = (drawn(cx, true), drawn(cx, false));
        assert_eq!(block, column);
        // The Sync card's foot is pushed down by its taller neighbour: the card still stretches.
        let (row, foot) = (block[1], block[5]);
        assert!(row.bottom() - foot.bottom() < px(20.), "{row:?} {foot:?}");
    }

    /// A list that fits, scrolling or not.
    struct List {
        scrolls: bool,
        handle: ScrollHandle,
    }

    impl Render for List {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let rows = v_flex()
                .id("rows")
                .children((0..3).map(|i| mark(["r0", "r1", "r2"][i]).h(px(32.)).flex_none().child("a CronJob")));
            div().w(px(400.)).child(if self.scrolls {
                scroll_list(rows, &self.handle, 5. * 32., None, cx)
            } else {
                unscrolled(rows)
            })
        }
    }

    #[gpui_kit::test]
    fn a_list_that_fits_takes_the_place_it_took_scrolling(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut at = |scrolls| {
            let (_, cx) = cx.add_window_view(|_, _| List { scrolls, handle: ScrollHandle::new() });
            cx.update(|window, cx| drop(window.draw(cx)));
            ["r0", "r1", "r2"].map(|m| cx.debug_bounds(m).expect("drawn"))
        };
        assert_eq!(at(false), at(true));
    }
}
