//! The environment page's details, each in a dialog over the overview: opened the same way
//! everywhere (a bordered `All changes ↗` button), titled, centered, closed by its close button or
//! Escape, and the overview left as it was. Nothing unfolds elsewhere on the page.
//!
//! A dialog is drawn from the page's state each time it is drawn, so a read that lands while
//! it is open (a sync running is read every few seconds) shows in it at once.
//!
//! - **Sync diff**: the prune verdict first, then one line per component (`components`),
//!   changed, added, removed, each with its resources and their YAML diff on demand.
//! - **Problems** and **Pods**: every problem, one line each; the pods in trouble.
//! - **History**: the deployments, two of them compared.
//!
//! The prune verdict's banner (`prune_banner`) is also the sync page's, next to its Prune box.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::ArgoView;
use super::list_table::{Cell, Col, ListTable, list_table};
use super::{Dashboard, chip, run_color};
use crate::k8s::argo::components::{self, Change, Line};
use crate::k8s::argo::dashboard::crons::CronState;
use crate::k8s::argo::dashboard::{Cards, Problem};
use crate::k8s::argo::prune::Verdict;
use crate::status::Tone;
use crate::ui::ToneColor as _;
use crate::ui::selectable::selectable;

/// A dialog's width, at most (a narrow window shrinks it).
const WIDTH: f32 = 880.;
/// The width of the dialogs that hold a table (Problems, Pods, CronJobs) and of History: a
/// dense list, the larger dialog (Carbon's dialog sizes).
const WIDE: f32 = 1100.;
/// Changes listed once each under the Sync diff's components, at most.
const EVERY_CHANGE: usize = 30;
/// The fold of the Sync diff dialog's list of every change.
const EVERY_PART: &str = "diff-every";
/// Names said in a line, at most.
const NAMES: usize = 4;

/// A detail of the environment page, shown in a dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::argo) enum Detail {
    SyncDiff,
    Problems,
    Pods,
    Jobs,
    History,
}

impl Detail {
    fn title(self) -> &'static str {
        match self {
            Self::SyncDiff => "Sync diff",
            Self::Problems => "Problems",
            Self::Pods => "Pods",
            Self::Jobs => "CronJobs",
            Self::History => "History",
        }
    }
}

/// Whether every word of `filter` is in `text`, ignoring case (an empty filter keeps all).
pub(super) fn words_match(filter: &str, text: &str) -> bool {
    let text = text.to_lowercase();
    filter.split_whitespace().all(|w| text.contains(&w.to_lowercase()))
}

/// A state's icon, by its tone.
pub(super) fn tone_icon(t: Tone) -> Lucide {
    match t {
        Tone::Bad => Lucide::CircleX,
        Tone::Busy => Lucide::RotateCw,
        Tone::Good => Lucide::CircleCheck,
        Tone::Done => Lucide::Info,
    }
}

/// The button that opens a detail: bordered, `label ↗`, the same everywhere.
pub(super) fn detail_button(id: impl Into<ElementId>, label: &str) -> Button {
    Button::new(id).xsmall().outline().label(format!("{label} ↗"))
}

/// Some names, the first few, then how many more.
fn some_names(names: &[String], more: usize) -> String {
    let mut out: Vec<String> = names.iter().take(NAMES).cloned().collect();
    let more = more + names.len().saturating_sub(NAMES);
    if more > 0 {
        out.push(format!("+{more} more"));
    }
    out.join(", ")
}

/// The prune verdict, a low-contrast banner with an icon (Atlassian's section message): grey
/// not needed, green recommended, and when a prune would delete data, its own color (violet,
/// apart from the changes' amber, green and red) so it reads as a warning about data, not as a
/// change. `compact`: its first line only; else every line and the advice, said on the banner
/// (no tooltip).
pub(in crate::ui::argo) fn prune_banner(
    id: impl Into<ElementId>,
    v: &Verdict,
    compact: bool,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let (accent, icon) = match v {
        Verdict::NotNeeded => (theme.muted_foreground, Lucide::Info),
        Verdict::Recommended(_) => (theme.success, Lucide::CircleCheck),
        Verdict::DataLost { .. } => (theme.magenta, Lucide::TriangleAlert),
    };
    let lines = v.lines();
    let shown: Vec<String> = if compact { lines.into_iter().take(1).collect() } else { lines };
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_start()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_l_2()
        .border_color(accent.opacity(0.6))
        .bg(accent.opacity(0.10))
        .text_color(theme.foreground)
        .child(div().flex_none().mt_0p5().child(Icon::new(icon).size_4().text_color(accent)))
        .child(
            v_flex()
                .min_w_0()
                .gap_0p5()
                .child(div().text_base().font_weight(FontWeight::BOLD).text_color(accent).child(selectable(v.title())))
                .children(
                    shown.into_iter().map(|l| div().text_sm().when(compact, Styled::truncate).child(selectable(l))),
                )
                .when(!compact, |v2| {
                    v2.child(
                        div().text_sm().text_color(theme.muted_foreground).child(selectable(v.advice().to_string())),
                    )
                }),
        )
}

impl ArgoView {
    /// Show the Sync diff details' fields or YAML side by side (`yaml`), or flip their noise.
    fn set_diff_look(&mut self, yaml: Option<bool>, flip_noise: bool, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dashboard {
            if let Some(yaml) = yaml {
                d.diff_yaml = yaml;
            }
            if flip_noise {
                d.diff_noise = !d.diff_noise;
            }
        }
        cx.notify();
    }

    /// What changes in a component, resource by resource (Terraform's plan): each resource's
    /// kind and name with what happens to it (`~ 2 fields`, `+ create`, `− delete`), then its
    /// fields one line each, or its YAML side by side (`In the cluster` | `After the sync`,
    /// Codefresh's diff); the noise (checksums, version labels recomputed) hidden but counted,
    /// with `Show them`.
    fn component_resources(&self, l: &Line, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let smart = c.smart.as_ref().map(|s| &s.diff);
        let git = match &c.git_diff {
            Some(Ok(g)) => g.changed.as_slice(),
            _ => &[],
        };
        let toggle = |id: &'static str, label: &str, on: bool, yaml: bool, cx: &mut Context<Self>| {
            Button::new(id)
                .xsmall()
                .when(on, ButtonVariants::primary)
                .when(!on, ButtonVariants::ghost)
                .label(label.to_string())
                .on_click(cx.listener(move |this, _, _, cx| this.set_diff_look(Some(yaml), false, cx)))
        };
        let head = h_flex()
            .gap_2()
            .items_center()
            .pt_2()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(selectable("WHAT CHANGES")),
            )
            .child(toggle("argo-diff-fields", "Fields", !d.diff_yaml, false, cx))
            .child(toggle("argo-diff-yaml", "YAML side by side", d.diff_yaml, true, cx));
        let mut noise_rules: Vec<&'static str> = Vec::new();
        let mut noise = 0;
        let mut out = v_flex().gap_2().child(head);
        for key in &l.resources {
            let r = smart.and_then(|s| s.resources.iter().find(|r| r.key == *key));
            let from_git = git.iter().find(|g| {
                (&g.res.group, &g.res.kind, &g.res.namespace, &g.res.name)
                    == (&key.group, &key.kind, &key.namespace, &key.name)
            });
            if let Some(r) = r {
                noise += r.noise.len();
                for n in &r.noise {
                    if !noise_rules.contains(&n.rule) {
                        noise_rules.push(n.rule);
                    }
                }
            }
            let (tag, tag_color) = match l.change {
                Change::Added => ("+ create".to_string(), theme.success),
                Change::Removed => ("− delete".to_string(), theme.danger),
                _ => {
                    let n = r.map_or(0, |r| r.facts.len());
                    (format!("~ {}", crate::plural::count(n.max(1), "field")), theme.warning)
                }
            };
            let title = h_flex()
                .gap_2()
                .items_center()
                .text_sm()
                .child(div().text_color(muted).child(selectable(key.kind.clone())))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable(key.name.clone())))
                .child(
                    div()
                        .text_xs()
                        .px_1p5()
                        .rounded_md()
                        .bg(tag_color.opacity(0.14))
                        .text_color(tag_color)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(selectable(tag)),
                );
            let lines: Option<&[crate::history::DiffLine]> =
                r.map(|r| r.lines(d.diff_noise)).or(from_git.map(|g| g.lines.as_slice()));
            let body = if d.diff_yaml {
                lines
                    .map(|lines| super::lines_block(lines, ("In the cluster", "After the sync"), cx).into_any_element())
            } else {
                let facts: Vec<String> = match (r, from_git) {
                    (Some(r), _) => r.facts.iter().map(crate::smartdiff::Fact::text).collect(),
                    (None, Some(g)) => vec![g.change.text().to_string()],
                    (None, None) => Vec::new(),
                };
                let noise_lines: Vec<String> = r
                    .filter(|_| d.diff_noise)
                    .map_or_default(|r| r.noise.iter().map(|n| format!("{} (recomputed)", n.rule)).collect());
                Some(
                    v_flex()
                        .pl_3()
                        .gap_0p5()
                        .font_family(mono.clone())
                        .text_xs()
                        .children(facts.into_iter().map(|f| {
                            h_flex()
                                .gap_1()
                                .child(div().text_color(tag_color).child(selectable(match l.change {
                                    Change::Added => "+",
                                    Change::Removed => "−",
                                    _ => "~",
                                })))
                                .child(selectable(f))
                        }))
                        .children(
                            noise_lines
                                .into_iter()
                                .map(|n| div().text_color(muted).child(selectable(format!("~ {n}")))),
                        )
                        .into_any_element(),
                )
            };
            out = out.child(v_flex().gap_1().child(title).children(body));
        }
        if noise > 0 {
            let label = if d.diff_noise { "Hide them" } else { "Show them" };
            out = out.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(muted)
                    .child(Icon::new(Lucide::Info).size_3p5())
                    .child(div().flex_1().child(selectable(format!(
                        "{} hidden: recomputed automatically ({}).",
                        crate::plural::count(noise, "change"),
                        noise_rules.join(", ")
                    ))))
                    .child(
                        Button::new("argo-diff-noise")
                            .xsmall()
                            .ghost()
                            .label(label)
                            .on_click(cx.listener(|this, _, _, cx| this.set_diff_look(None, true, cx))),
                    ),
            );
        }
        out
    }
}

/// Where a difference comes from: git moved since the last sync, or the cluster changed.
fn git_sentence(c: &Cards) -> Option<String> {
    let deployed = c.summary.history.first().map(|h| h.revision.clone()).filter(|r| !r.is_empty());
    match (&deployed, &c.summary.revision) {
        (Some(dep), Some(now)) if dep == now => {
            Some(format!("Git unchanged since the last sync ({now}): what differs was changed in the cluster."))
        }
        (Some(dep), Some(now)) => Some(format!("Git moved since the last sync: {dep} deployed, {now} now.")),
        _ => None,
    }
}

/// A component's icon and tone: an image or a setting changed, added, removed.
pub(super) fn change_look(c: Change) -> (Lucide, Tone) {
    match c {
        Change::Image => (Lucide::ArrowUpDown, Tone::Busy),
        Change::Changed => (Lucide::SlidersHorizontal, Tone::Busy),
        Change::Added => (Lucide::Plus, Tone::Good),
        Change::Removed => (Lucide::Trash, Tone::Bad),
    }
}

impl ArgoView {
    /// Open `detail` in a dialog over the page. What was unfolded in a dialog before starts
    /// folded.
    pub(in crate::ui::argo) fn open_detail(&mut self, detail: Detail, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &mut self.dashboard else { return };
        d.sync_open.clear();
        d.diff_focus = None;
        if detail != Detail::SyncDiff {
            d.diff_tab = 0;
        }
        // The tables, once: the widths given to their columns stay. Their defaults fit the
        // dialog (`WIDE`), the names widest; drag a header's edge for more.
        let argo = cx.entity().downgrade();
        if detail == Detail::Pods && d.pods_table.is_none() {
            let columns = vec![
                Col("pod", "Pod", 450.),
                Col("status", "Status", 165.),
                Col("ready", "Ready", 60.),
                Col("restarts", "Restarts", 80.),
                Col("node", "Node", 150.),
                Col("started", "Started", 110.),
            ];
            d.pods_table = Some(ListTable::state(columns, argo.clone(), window, cx));
        }
        if detail == Detail::Jobs && d.jobs_table.is_none() {
            let columns = vec![
                Col("cronjob", "CronJob", 300.),
                Col("schedule", "Schedule", 190.),
                Col("runs", "Runs", 130.),
                Col("state", "State", 260.),
                Col("look", "", 150.),
            ];
            d.jobs_table = Some(ListTable::state(columns, argo, window, cx));
        }
        d.list_filter = matches!(detail, Detail::Problems | Detail::Pods | Detail::Jobs).then(|| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name"));
            input.update(cx, |i, cx| i.focus(window, cx));
            input
        });
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let body =
                view.update(cx, |this, cx| this.detail_body(detail, cx)).unwrap_or_else(|_| div().into_any_element());
            let extra = view.update(cx, |this, cx| this.detail_footer(detail, cx)).ok().flatten();
            let close = Button::new("argo-detail-close")
                .outline()
                .label("Close")
                .on_click(|_, window, cx| window.close_dialog(cx));
            // The tables (problems, pods, CronJobs) and History: the larger dialog.
            let width = if matches!(detail, Detail::Problems | Detail::History | Detail::Pods | Detail::Jobs) {
                WIDE
            } else {
                WIDTH
            };
            dialog
                .title(selectable(detail.title()))
                .w(px(width))
                .child(body)
                .footer(h_flex().w_full().gap_2().items_center().children(extra).child(div().flex_1()).child(close))
        });
    }

    /// What a dialog's foot says besides `Close`: History's pair picked, `From #195 (1 d ago)
    /// to #196 (running now)`, and `Compare #195 → #196`.
    fn detail_footer(&self, detail: Detail, cx: &mut Context<Self>) -> Option<AnyElement> {
        if detail != Detail::History {
            return None;
        }
        let d = self.dashboard.as_ref()?;
        if d.compare.is_some() {
            return None;
        }
        let Some(Ok(c)) = d.shown() else { return None };
        let ids: Vec<i64> = c.history.entries.iter().map(|e| e.id).collect();
        let (from, to) = d.range.or_else(|| super::default_range(&ids))?;
        let newest = ids.last().copied();
        let when = |id: i64| {
            if Some(id) == newest {
                return "running now".to_string();
            }
            c.history.dots.iter().find(|x| x.id == Some(id)).and_then(|x| x.at).map_or_default(|t| {
                format!(
                    "{} ago",
                    crate::k8s::argo::diagnosis::span_text(jiff::Timestamp::now().as_second() - t.as_second())
                )
            })
        };
        let muted = cx.theme().muted_foreground;
        Some(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().text_sm().text_color(muted).child(selectable(format!(
                    "From #{from} ({}) to #{to} ({})",
                    when(from),
                    when(to)
                ))))
                .child(
                    Button::new("argo-history-compare")
                        .primary()
                        .label(format!("Compare #{from} → #{to}"))
                        .disabled(from == to)
                        .on_click(cx.listener(move |this, _, _, cx| this.open_compare(from, to, cx))),
                )
                .into_any_element(),
        )
    }

    /// What the dialog of `detail` shows, from the page as it is now.
    fn detail_body(&self, detail: Detail, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note =
            |text: &str| div().text_sm().text_color(muted).child(selectable(text.to_string())).into_any_element();
        let Some(d) = &self.dashboard else { return note("The environment page was closed.") };
        let c = match d.shown() {
            None => return note("Reading the Application…"),
            Some(Err(e)) => return note(&e),
            Some(Ok(c)) => c,
        };
        match detail {
            Detail::SyncDiff => self.sync_diff_body(d, &c, cx),
            Detail::Problems => self.problems_body(d, &c, cx),
            Detail::Pods => self.pods_body(d, &c, cx),
            Detail::Jobs => self.jobs_body(d, &c, cx),
            Detail::History => self.history_body(d, &c, cx),
        }
    }

    // MARK: Sync diff

    /// Show the Sync diff dialog's tab `tab`, or the details of the component `focus` in its
    /// place (None: back to the list).
    fn set_diff_view(&mut self, tab: Option<usize>, focus: Option<usize>, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dashboard {
            if let Some(tab) = tab {
                d.diff_tab = tab;
            }
            d.diff_focus = focus;
        }
        cx.notify();
    }

    /// The prune verdict (on All and To delete), tabs by action (to update, to create, to
    /// delete), then one line per component; `details →` shows its resources in the dialog's
    /// place, with a way back (one dialog, never a second over it). The noise left out in a
    /// sentence.
    fn sync_diff_body(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        if c.diff.total() == 0 && c.components.is_empty() {
            return div()
                .text_sm()
                .text_color(muted)
                .child(selectable("Nothing to sync: the cluster matches git."))
                .into_any_element();
        }
        if let Some(i) = d.diff_focus.filter(|i| *i < c.components.len()) {
            return self.component_focus(i, d, c, cx);
        }
        let smart = c.smart.as_ref();
        let git = git_sentence(c);
        let source = match (smart, &c.git_diff) {
            (Some(_), _) => "From Argo CD's managed resources: the cluster against what a sync would leave.",
            (None, Some(Ok(_))) => "From Argo CD's diff.",
            _ => "From the Application's status: what differs in each resource isn't known.",
        };
        // Tabs by action, each with its count; the prune verdict where deletions show.
        let of_tab = |l: &Line, tab: usize| match tab {
            1 => matches!(l.change, Change::Image | Change::Changed),
            2 => l.change == Change::Added,
            3 => l.change == Change::Removed,
            _ => true,
        };
        let counts: Vec<usize> = (0..4).map(|tab| c.components.iter().filter(|l| of_tab(l, tab)).count()).collect();
        let tab = if d.diff_tab < 4 && (d.diff_tab == 0 || counts[d.diff_tab] > 0) { d.diff_tab } else { 0 };
        let labels = ["All", "~ To update", "+ To create", "− To delete"];
        let tabs = h_flex().gap_1p5().children((0..4).filter(|t| *t == 0 || counts[*t] > 0).map(|t| {
            Button::new(("argo-diff-tab", t))
                .small()
                .outline()
                .selected(t == tab)
                .label(format!("{} {}", labels[t], counts[t]))
                .on_click(cx.listener(move |this, _, _, cx| this.set_diff_view(Some(t), None, cx)))
        }));
        let rows: Vec<Div> = c
            .components
            .iter()
            .enumerate()
            .filter(|(_, l)| of_tab(l, tab))
            .map(|(i, l)| self.component_row(i, l, cx))
            .collect();
        let noise = smart.and_then(|s| components::noise_sentence(&s.diff));
        let hooks = smart.filter(|s| s.hooks > 0).map(|s| {
            format!(
                "{} left out: they run during a sync rather than being kept in sync.",
                crate::plural::count(s.hooks, "hook")
            )
        });
        let unexplained = smart.filter(|s| !s.unexplained.is_empty()).map(|s| {
            let names: Vec<String> = s.unexplained.iter().map(|k| k.name.clone()).collect();
            format!(
                "Argo CD says these differ where no change shows (its normalization, or noise only): {}",
                some_names(&names, 0)
            )
        });
        // Every change once with where (a field added on 36 Deployments is one line), the tags
        // whole: folded under the lines, a link unfolds it.
        let every = (!c.changes.is_empty()).then(|| {
            let open = d.is_open(EVERY_PART);
            let shown = c.changes.len().min(EVERY_CHANGE);
            let label = format!("Every change once, tags whole ({})", c.changes.len());
            v_flex()
                .gap_1()
                .pt_1()
                .child(self.toggle_link("argo-diff-every", EVERY_PART, &label, d, cx).text_sm())
                .when(open, |v| {
                    v.children(c.changes.iter().take(shown).map(|g| {
                        div().text_sm().font_family(theme.mono_font_family.clone()).child(selectable(g.text.clone()))
                    }))
                    .when(c.changes.len() > shown, |v| {
                        v.child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child(selectable(format!("+{} more", c.changes.len() - shown))),
                        )
                    })
                })
        });
        let more = (c.diff.more > 0).then(|| {
            format!("{} more differ past those Argo CD listed.", crate::plural::count(c.diff.more, "resource"))
        });
        // Nothing to prune is said in a line; a prune to weigh, whole.
        let calm_prune = c.prune == Verdict::NotNeeded;
        v_flex()
            .gap_2p5()
            .when(!c.components.is_empty(), |v| v.child(tabs))
            .when(tab == 0 || tab == 3, |v| v.child(prune_banner("argo-diff-prune", &c.prune, calm_prune, cx)))
            .children(git.map(|g| div().text_sm().text_color(muted).child(selectable(g))))
            .child(v_flex().gap_2().children(rows))
            .when(tab == 0, |v| v.children(every))
            .children(
                [noise, hooks, unexplained, more, Some(source.to_string())]
                    .into_iter()
                    .flatten()
                    .map(|t| div().text_sm().text_color(muted).child(selectable(t))),
            )
            .into_any_element()
    }

    /// A component's line, as in the mockup: a band of its color on the left, its icon, its
    /// name in big, what changes in pills (`v26.12.3 → v26.12.5`), `requires pruning` when
    /// removed, one line under it (an image's workloads counted, then named as far as they
    /// fit), and `details →` to show its resources in the dialog's place.
    fn component_row(&self, i: usize, l: &Line, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let (icon, tone) = change_look(l.change);
        let color = tone.color(cx);
        let toggle = Button::new(("argo-diff-details", i))
            .small()
            .outline()
            .label("details →")
            .on_click(cx.listener(move |this, _, _, cx| this.set_diff_view(None, Some(i), cx)));
        let pill = |text: &str| {
            div()
                .flex_none()
                .px_1p5()
                .rounded_md()
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
                .text_sm()
                .font_family(theme.mono_font_family.clone())
                .child(selectable(text.to_string()))
        };
        // `a → b` in two pills; anything else in one.
        let what: Vec<Div> = match l.what.as_deref().map(|w| w.split_once(" → ")) {
            Some(Some((from, to))) => vec![pill(from), div().text_color(muted).child(selectable("→")), pill(to)],
            Some(None) => l.what.as_deref().map(pill).into_iter().collect(),
            None => Vec::new(),
        };
        let pruning = (l.change == Change::Removed).then(|| chip("requires pruning", Tone::Bad, cx));
        let under = if l.change == Change::Image && !l.detail.is_empty() {
            let n = l.detail.split(", ").count();
            format!("{}: {}", crate::plural::count(n, "workload"), l.detail)
        } else {
            l.detail.clone()
        };
        let under = [Some(under), l.also.clone()].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>();
        let under = under.join(" · ");
        h_flex()
            .gap_3()
            .items_center()
            .pl_3()
            .pr_3()
            .py_2p5()
            .rounded_lg()
            .border_l_4()
            .border_color(color)
            .bg(color.opacity(0.09))
            .child(
                div()
                    .flex_none()
                    .size(px(30.))
                    .rounded_full()
                    .bg(theme.background)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size_4().text_color(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(div().text_lg().font_weight(FontWeight::BOLD).child(selectable(l.name.clone())))
                            .children(what)
                            .children(pruning),
                    )
                    .when(!under.is_empty(), |v| {
                        v.child(div().text_sm().text_color(muted).truncate().child(selectable(under)))
                    }),
            )
            .child(toggle)
    }

    /// One component's details in the Sync diff dialog's place: a way back to the list (its
    /// tab kept), where it is (`2 of 6`) with Previous and Next; what changes and why (git
    /// moved, or the cluster changed); the prune verdict when it is deleted; then its resources,
    /// each with what changes in it and its YAML side by side on demand.
    fn component_focus(&self, i: usize, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let n = c.components.len();
        let l = &c.components[i];
        let (icon, tone) = change_look(l.change);
        let color = tone.color(cx);
        let action = match l.change {
            Change::Image | Change::Changed => "to update",
            Change::Added => "to create",
            Change::Removed => "to delete · needs Prune",
        };
        let back = Button::new("argo-diff-back")
            .xsmall()
            .outline()
            .icon(Lucide::ArrowLeft)
            .label("All changes")
            .on_click(cx.listener(|this, _, _, cx| this.set_diff_view(None, None, cx)));
        let prev = Button::new("argo-diff-prev")
            .xsmall()
            .ghost()
            .icon(Lucide::ChevronLeft)
            .label("Previous")
            .disabled(i == 0)
            .on_click(cx.listener(move |this, _, _, cx| this.set_diff_view(None, i.checked_sub(1), cx)));
        let next = Button::new("argo-diff-next")
            .xsmall()
            .ghost()
            .label("Next")
            .icon(Lucide::ChevronRight)
            .disabled(i + 1 >= n)
            .on_click(cx.listener(move |this, _, _, cx| this.set_diff_view(None, (i + 1 < n).then_some(i + 1), cx)));
        let nav = h_flex()
            .gap_2()
            .items_center()
            .pb_2()
            .border_b_1()
            .border_color(theme.border)
            .child(back)
            .child(div().text_sm().text_color(muted).child(selectable("Sync diff ›")))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(selectable(l.name.clone())))
            .child(div().flex_1())
            .child(div().text_xs().text_color(muted).child(selectable(format!("{} of {n}", i + 1))))
            .child(prev)
            .child(next);
        let head = h_flex()
            .gap_3()
            .items_center()
            .child(
                div()
                    .flex_none()
                    .size(px(32.))
                    .rounded_full()
                    .bg(color.opacity(0.15))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size_4().text_color(color)),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(div().text_lg().font_weight(FontWeight::BOLD).child(selectable(l.name.clone())))
                            .children(l.what.clone().map(|w| {
                                div().text_sm().font_family(theme.mono_font_family.clone()).child(selectable(w))
                            })),
                    )
                    .child(div().text_xs().text_color(muted).child(selectable(format!(
                        "{action} · {}",
                        crate::plural::count(l.resources.len(), "resource")
                    )))),
            );
        let heading = |text: &str| {
            div()
                .pt_2()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(selectable(text.to_uppercase()))
        };
        let why = match l.change {
            Change::Removed => {
                Some("No longer in git, still in the cluster. Only a sync with Prune deletes it.".to_string())
            }
            Change::Added => Some("In git, not in the cluster yet.".to_string()),
            _ => git_sentence(c),
        };
        v_flex()
            .gap_1()
            .child(nav)
            .child(head)
            .when(l.change == Change::Removed && matches!(c.prune, Verdict::DataLost { .. }), |v| {
                v.child(prune_banner("argo-diff-focus-prune", &c.prune, false, cx))
            })
            .when_some(why, |v, w| v.child(heading("Why")).child(div().text_sm().child(selectable(w))))
            .child(self.component_resources(l, d, c, cx))
            .into_any_element()
    }

    // MARK: Problems, pods, history

    /// Open the Problems or Pods dialog on its tab `tab` (a count of the Overview opens its own).
    pub(super) fn open_detail_tab(&mut self, detail: Detail, tab: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dashboard {
            match detail {
                Detail::Problems => d.problems_tab = tab,
                Detail::Pods => d.pods_tab = tab,
                Detail::Jobs => d.jobs_tab = tab,
                _ => {}
            }
        }
        self.open_detail(detail, window, cx);
    }

    /// Show the tab `tab` of the list dialog `which` (Problems, Pods or Jobs).
    fn set_detail_tab(&mut self, which: Detail, tab: usize, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dashboard {
            match which {
                Detail::Pods => d.pods_tab = tab,
                Detail::Jobs => d.jobs_tab = tab,
                _ => d.problems_tab = tab,
            }
        }
        cx.notify();
    }

    /// Tabs that filter a dialog's list, each with its count; those with none left out.
    /// A list dialog's tabs, as in the mockup: a button each with its count, the one picked
    /// outlined. The first `keep` always show; the others only when they hold something.
    fn detail_tabs(
        &self,
        which: Detail,
        picked: usize,
        tabs: &[(String, usize)],
        keep: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex().gap_1p5().children(tabs.iter().enumerate().filter(|(i, (_, n))| *i < keep || *n > 0).map(
            |(i, (label, n))| {
                Button::new(SharedString::from(format!("argo-detail-tab-{which:?}-{i}")))
                    .small()
                    .outline()
                    .selected(i == picked)
                    .label(format!("{label} {n}"))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_detail_tab(which, i, cx)))
            },
        ))
    }

    /// What the list dialog's filter holds (empty when it has none).
    fn filter_text(&self, cx: &App) -> String {
        self.dashboard
            .as_ref()
            .and_then(|d| d.list_filter.as_ref())
            .map_or_default(|f| f.read(cx).value().trim().to_string())
    }

    /// The list dialog's bar under its title: its tabs, `Filter by name` (✕ to clear it) and
    /// how many rows it shows of how many.
    fn list_bar(&self, tabs: Div, shown: usize, total: usize, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let input = self.dashboard.as_ref().and_then(|d| d.list_filter.clone());
        h_flex()
            .gap_2()
            .items_center()
            .child(tabs)
            .child(div().flex_1())
            .children(input.map(|i| div().w(px(240.)).child(Input::new(&i).small().cleanable(true))))
            .child(div().text_sm().text_color(muted).child(selectable(format!("{shown} of {total}"))))
    }

    /// What a list dialog says when its filter keeps nothing: `No pod matches “…”.` and a way
    /// to clear it.
    fn no_match(&self, noun: &str, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let text = self.filter_text(cx);
        h_flex()
            .gap_2()
            .items_center()
            .py_2()
            .text_sm()
            .text_color(muted)
            .child(selectable(format!("No {noun} matches “{text}”.")))
            .child(Button::new("argo-list-clear").xsmall().outline().label("Clear the filter").on_click(cx.listener(
                |this, _, window, cx| {
                    if let Some(f) = this.dashboard.as_ref().and_then(|d| d.list_filter.clone()) {
                        f.update(cx, |i, cx| i.set_value("", window, cx));
                    }
                },
            )))
    }

    /// Every problem, the worst first, one line each, filtered by its severity tab (all,
    /// broken, warnings), with the assistant asked about them.
    fn problems_body(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> AnyElement {
        let p = &c.problems;
        let muted = cx.theme().muted_foreground;
        if p.rows.is_empty() {
            return div()
                .text_sm()
                .text_color(muted)
                .child(selectable("No pod or resource in trouble."))
                .into_any_element();
        }
        let broken = p.rows.iter().filter(|r| r.tone == Tone::Bad).count();
        let tabs = [
            ("All".to_string(), p.rows.len()),
            ("✕ Broken".to_string(), broken),
            ("⚠ Warnings".to_string(), p.rows.len() - broken),
        ];
        let picked = if d.problems_tab < tabs.len() && (d.problems_tab == 0 || tabs[d.problems_tab].1 > 0) {
            d.problems_tab
        } else {
            0
        };
        let keep = move |r: &Problem| match picked {
            1 => r.tone == Tone::Bad,
            2 => r.tone != Tone::Bad,
            _ => true,
        };
        let tab_bar = self.detail_tabs(Detail::Problems, picked, &tabs, 1, cx);
        let k = d.current().cloned();
        let reaches = k.as_ref().and_then(|k| self.find(k)).is_some_and(|a| a.on.is_some());
        let ask = self.ask_button("argo-problems-ask-all", d).label("Ask the Assistant").on_click(cx.listener(
            |this, _, window, cx| {
                window.close_dialog(cx);
                this.ask_environment(None, cx);
            },
        ));
        let filter = self.filter_text(cx);
        let words = |r: &Problem| words_match(&filter, &format!("{} {} {}", r.res.name, r.res.kind, r.status));
        let groups: Vec<_> = super::group_problems(&p.rows)
            .into_iter()
            .filter(|(_, r, also)| keep(r) || also.iter().any(|o| keep(o)))
            .collect();
        let tab_total = groups.len();
        let groups: Vec<_> =
            groups.into_iter().filter(|(_, r, also)| words(r) || also.iter().any(|o| words(o))).collect();
        let shown = groups.len();
        let bar = self.list_bar(tab_bar, shown, tab_total, cx).child(ask);
        v_flex()
            .gap_1()
            .child(bar)
            .child(Self::problems_head(true, cx))
            .when(shown == 0 && !filter.is_empty(), |v| v.child(self.no_match("problem", cx)))
            .children(groups.into_iter().map(|(i, r, also)| self.problem_row(d, i, r, &also, reaches, true, cx)))
            .child(div().pt_1().text_sm().text_color(muted).child(selectable(
                "Most severe first. Events & logs opens its events and its pods' logs beside the list.",
            )))
            .into_any_element()
    }

    /// Every pod, in a table: those in trouble first, then those starting, then the others by
    /// name. A click on a pod opens its page in the app, on the cluster the Application deploys
    /// to (its events and logs are there). `Go to the Pods page →` below.
    fn pods_body(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> AnyElement {
        let p = &c.problems;
        let k = d.current().cloned();
        let app = k.as_ref().and_then(|k| self.find(k));
        // A context reaches its cluster: a pod opens there, its namespace too when it has one.
        let opens = app.is_some_and(|a| a.on.is_some());
        let reaches = opens && app.is_some_and(|a| !a.dest.namespace.is_empty());
        let mut pods: Vec<&crate::k8s::argo::dashboard::Pod> = p.pods.iter().collect();
        pods.sort_by_key(|pod| {
            let rank = match pod.tone {
                Tone::Bad => 0,
                Tone::Busy => 1,
                _ => 2,
            };
            (rank, pod.res.name.clone())
        });
        let (bad, starting) = p.pod_counts();
        let tabs =
            [("All".to_string(), pods.len()), ("⚠ In trouble".to_string(), bad), ("⟳ Starting".to_string(), starting)];
        let picked = match d.pods_tab {
            1 => 1,
            2 if starting > 0 => 2,
            _ => 0,
        };
        pods.retain(|pod| match picked {
            1 => pod.trouble,
            2 => pod.starting,
            _ => true,
        });
        let tab_total = pods.len();
        let filter = self.filter_text(cx);
        pods.retain(|pod| words_match(&filter, &format!("{} {}", pod.res.name, pod.status)));
        // In trouble always shows: that none is, said; Starting when some are.
        let tab_bar = self.detail_tabs(Detail::Pods, picked, &tabs, 2, cx);
        let bar = self.list_bar(tab_bar, pods.len(), tab_total, cx);
        let now = jiff::Timestamp::now();
        // A row each, in a table whose columns the mouse can widen.
        let rows: Vec<Vec<Cell>> = pods
            .iter()
            .map(|pod| {
                let started = pod
                    .created
                    .as_deref()
                    .and_then(|t| t.parse::<jiff::Timestamp>().ok())
                    .map(|t| crate::k8s::argo::diagnosis::span_text(now.as_second() - t.as_second()));
                vec![
                    Cell::mono(pod.res.name.clone()),
                    Cell::Mark {
                        icon: tone_icon(pod.tone),
                        color: run_color(pod.tone, cx),
                        text: pod.status.clone().into(),
                        text_color: None,
                        bold: false,
                    },
                    Cell::text(pod.ready.clone().unwrap_or_default()),
                    Cell::text(pod.restarts.clone().unwrap_or_default()),
                    Cell::muted(pod.node.clone().unwrap_or_default()),
                    Cell::muted(started.unwrap_or_default()),
                ]
            })
            .collect();
        let pod_opens = pods.iter().map(|pod| opens.then(|| pod.res.clone())).collect();
        let table = d.pods_table.clone().map(|state| list_table(&state, rows, pod_opens, cx));
        let shown = pods.len();
        let go = reaches.then(|| {
            Button::new("argo-pods-namespace")
                .xsmall()
                .outline()
                .icon(Lucide::LayoutGrid)
                .label("Go to the Pods page →")
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.close_dialog(cx);
                    if let Some(k) = &k {
                        this.open_destination(k, cx);
                    }
                }))
        });
        v_flex()
            .gap_2()
            .child(bar)
            .when(shown == 0 && !filter.is_empty(), |v| v.child(self.no_match("pod", cx)))
            .when(tab_total == 0 && picked == 1, |v| {
                v.child(
                    div()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(selectable("No pod in trouble: none failing, none starting for more than 5 minutes.")),
                )
            })
            .when(shown > 0, |v| v.children(table))
            .children(go.map(|g| h_flex().pt_1().child(g)))
            .into_any_element()
    }

    /// Every CronJob in the card's order (those that need a look first, then the others by
    /// when they run next): its schedule, its runs, its state, and the one way to look into it.
    /// Tabs: All, Failed (always there, to see at once that none failed), Needs attention
    /// (failed, late, running, suspended; when some are).
    fn jobs_body(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut crons = super::overview::crons(c);
        let failed = crons.iter().filter(|(_, s)| *s == CronState::Failed).count();
        let attention = crons.iter().filter(|(_, s)| *s != CronState::Fine).count();
        let tabs = [
            ("All".to_string(), crons.len()),
            ("✕ Failed".to_string(), failed),
            ("Needs attention".to_string(), attention),
        ];
        let picked = match d.jobs_tab {
            1 => 1,
            2 if attention > 0 => 2,
            _ => 0,
        };
        match picked {
            1 => crons.retain(|(_, s)| *s == CronState::Failed),
            2 => crons.retain(|(_, s)| *s != CronState::Fine),
            _ => {}
        }
        let tab_total = crons.len();
        let filter = self.filter_text(cx);
        crons.retain(|(n, _)| words_match(&filter, &n.res.name));
        let tab_bar = self.detail_tabs(Detail::Jobs, picked, &tabs, 2, cx);
        let bar = self.list_bar(tab_bar, crons.len(), tab_total, cx);
        let shown = crons.len();
        v_flex()
            .gap_1()
            .child(bar)
            .when(shown == 0 && !filter.is_empty(), |v| v.child(self.no_match("CronJob", cx)))
            .when(tab_total == 0, |v| {
                let none = if picked == 1 { "No CronJob failed: their last runs went through." } else { "No CronJob." };
                v.child(div().py_2().text_sm().text_color(muted).child(selectable(none)))
            })
            .when(shown > 0, |v| {
                let rows = crons.iter().map(|(n, s)| super::overview::cron_cells(c, n, *s, cx)).collect();
                v.children(d.jobs_table.clone().map(|state| list_table(&state, rows, Vec::new(), cx)))
            })
            .child(
                div()
                    .pt_1()
                    .text_sm()
                    .text_color(muted)
                    .child(selectable("Runs: the Jobs the cluster still keeps (by default the last 3 that succeeded and the last that failed), oldest on the left.")),
            )
            .into_any_element()
    }

    /// The deployments, newest first, each compared with the one before or picked to compare
    /// with another; the comparison under them.
    fn history_body(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> AnyElement {
        // The comparison takes the list's place, with a way back (one dialog, never a second).
        if let Some(cmp) = d.compare.as_ref() {
            let muted = cx.theme().muted_foreground;
            let back = Button::new("argo-history-back")
                .xsmall()
                .outline()
                .icon(Lucide::ArrowLeft)
                .label("History")
                .on_click(cx.listener(|this, _, _, cx| this.close_compare_view(cx)));
            return v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .pb_2()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(back)
                        .child(div().text_sm().text_color(muted).child(selectable("Compare ›")))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(selectable(format!("#{} → #{}", cmp.from, cmp.to))),
                        ),
                )
                .child(self.compare_view(cmp, cx))
                .into_any_element();
        }
        v_flex().gap_0().children(self.history_rows(d, c, cx)).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::some_names;

    #[test]
    fn names_are_cut_short() {
        let names: Vec<String> = ["a", "b", "c", "d", "e"].map(String::from).to_vec();
        assert_eq!(some_names(&names, 0), "a, b, c, d, +1 more");
        assert_eq!(some_names(&names[..2], 3), "a, b, +3 more");
    }
}
