//! The environment page's action bar, under its title, and its full-width views: Resources by
//! category, Sync status (the last sync per resource), History, Details (see
//! `k8s::argo::dashboard::views`). What a sync would change is the Sync diff card's dialog.
//!
//! The bar's actions are the row menu's (`ArgoAction`, `confirm_api_action`) on the Application
//! whose tab is shown, with the same checks: a read-only server refused first, write mode when
//! sent, a rollback only with auto-sync off. Sync… opens the sync page (`sync`) with its options.
//! They sit in a box of their own, each saying on hover what it does and whether it deploys
//! anything; the views under them are tabs, so that what acts and what only shows don't look
//! alike.

use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use jiff::Timestamp;

use super::super::{ArgoView, Key, Offers};
use super::{Dashboard, card, chip, link, versions, with_tip};
use crate::details::{ArgoAction, ArgoExtra, OpenOn};
use crate::k8s;
use crate::k8s::argo::dashboard::{Cards, Category, Node, SyncRow, health_tone, sections};
use crate::k8s::argo::diagnosis::{Res, span_text};
use crate::k8s::argo::sync_phases::{PhaseName, SyncPhases};
use crate::k8s::argo::sync_waves::{Member, Stage, SyncWaves, Wave, kind_count};
use crate::k8s::argo::windows::{NextSync, Planner, SyncWindow};
use crate::k8s::argo::{environments, short_revision, steps};
use crate::status::Tone;
use crate::ui::ToneColor as _;
use crate::ui::selectable::selectable;

/// The views of the environment page, one shown at a time under the action bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui::argo) enum View {
    /// The cards.
    #[default]
    Overview,
    Resources,
    SyncStatus,
    History,
    Details,
}

/// The tabs of the Details view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui::argo) enum DetailsTab {
    #[default]
    Summary,
    Sources,
    Manifest,
}

/// What the Resources and Sync status views are filtered by.
#[derive(Clone, Debug, Default)]
pub(in crate::ui::argo) struct ViewFilters {
    pub only_problems: bool,
    pub health: Option<String>,
    pub sync_status: Option<String>,
    pub sync_health: Option<String>,
    pub sync_hook: Option<bool>,
}

/// The Resources view's columns: kind, pods, health.
const KIND_W: f32 = 170.;
const PODS_W: f32 = 120.;
const HEALTH_W: f32 = 90.;

/// A sync window as hovering the status names it: `allow 0 22 * * * for 1h (Europe/Paris),
/// manual sync allowed`.
fn window_text(w: &SyncWindow) -> String {
    let mut out = format!("{} {} for {}", if w.allow { "allow" } else { "deny" }, w.schedule, w.duration);
    if !w.time_zone.is_empty() {
        out.push_str(&format!(" ({})", w.time_zone));
    }
    if w.manual_sync {
        out.push_str(", manual sync allowed");
    }
    out
}

/// The sync windows' state as the bar says it: a status in words, its tone, and what hovering
/// it says, the project's windows that apply named (`windows`, or why they aren't known).
pub(super) fn window_status(
    next: &NextSync,
    project: &str,
    windows: Result<&[&SyncWindow], &str>,
    now: Timestamp,
) -> (String, Tone, String) {
    let (text, tone) = match next {
        NextSync::NoWindow => ("No sync window".to_string(), Tone::Done),
        NextSync::Now => ("Sync window open".to_string(), Tone::Good),
        NextSync::At(_) => (format!("Sync window closed: opens {}", next.text(now)), Tone::Busy),
        NextSync::NotSoon => (format!("Sync window closed, {}", next.text(now)), Tone::Bad),
        NextSync::Unknown(_) => ("Sync windows unknown".to_string(), Tone::Done),
    };
    let mut tip = match next {
        NextSync::NoWindow => {
            format!("No sync window of project {project} applies to this Application: a sync can start any time.")
        }
        NextSync::Now => format!("The sync windows of project {project} let a sync by hand start now."),
        NextSync::At(_) | NextSync::NotSoon => {
            format!("A sync window of project {project} denies a sync by hand now: it can sync {}.", next.text(now))
        }
        NextSync::Unknown(why) => format!("The sync windows of project {project} aren't known: {why}."),
    };
    match windows {
        Ok(list) if !list.is_empty() => {
            tip.push_str("\n\nIts windows that apply:");
            for w in list {
                tip.push_str(&format!("\n{}", window_text(w)));
            }
        }
        Err(why) if !matches!(next, NextSync::Unknown(_)) => tip.push_str(&format!("\n\n{why}")),
        _ => {}
    }
    tip.push_str("\n\nA status, not a button: Sync… says the same before it sends.");
    (text, tone, tip)
}

/// A menu entry: what it does, and under it, smaller, what that means (in place of a tooltip).
fn menu_entry_text(label: &str, what: &str, cx: &App) -> Div {
    v_flex()
        .py_0p5()
        .child(selectable(label.to_string()))
        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(selectable(what.to_string())))
}

/// A menu entry that destroys: what it does in red, and under it what that means.
fn danger_entry_text(label: &str, what: &str, cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .py_0p5()
        .child(div().text_color(theme.danger).child(selectable(label.to_string())))
        .child(div().text_xs().text_color(theme.muted_foreground).child(selectable(what.to_string())))
}

/// A time as the page says it: the local date and hour, and how long ago.
fn stamp(t: Timestamp) -> String {
    let at = t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M:%S").to_string();
    format!("{at} ({} ago)", k8s::age(t))
}

/// A choice among a few, highlighted when picked.
fn choice(id: impl Into<ElementId>, label: String, on: bool) -> Button {
    Button::new(id).xsmall().when(on, ButtonVariants::primary).when(!on, ButtonVariants::ghost).label(label)
}

impl ArgoView {
    /// Show the view `view` of the environment page.
    pub(super) fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dashboard {
            d.view = view;
        }
        cx.notify();
    }

    fn change_view_filters(&mut self, f: impl FnOnce(&mut ViewFilters), cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dashboard {
            f(&mut d.filters);
        }
        cx.notify();
    }

    /// Confirm, then delete the Application `k` by Argo CD's API (see `confirm_api_delete`).
    fn delete_app(&mut self, k: &Key, cascade: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.find(k).cloned() else { return };
        crate::details::confirm_api_delete(&a.server, &a.app.namespace, &a.app.name, cascade, window, cx);
    }

    /// Open `res`, an object the Application `k` deployed, on the context that reaches its
    /// cluster.
    pub(super) fn open_deployed(&mut self, k: &Key, res: Res, cx: &mut Context<Self>) {
        let Some(context) = self.find(k).and_then(|a| a.on.clone()) else { return };
        cx.emit(OpenOn { context, res });
    }

    /// Open `res`, a row of a list dialog (a pod), on the cluster the Application shown deploys
    /// to: the dialogs close, its page opens.
    pub(super) fn open_from_list(&mut self, res: Res, window: &mut Window, cx: &mut Context<Self>) {
        let Some(k) = self.dashboard.as_ref().and_then(|d| d.current().cloned()) else { return };
        window.close_all_dialogs(cx);
        self.open_deployed(&k, res, cx);
    }

    /// When a sync by hand can start, under the sync windows of the Application `k`'s project.
    fn manual_sync(&self, k: &Key) -> Option<(NextSync, Timestamp)> {
        let rows = self.rows.as_ref()?;
        let a = rows.fleet.apps.iter().find(|a| a.has_key(k))?;
        let mut plan = Planner::new(rows.now);
        Some((rows.fleet.sync_window(a, &mut plan, true), rows.now))
    }

    /// Under the title, two rows that don't look alike: the actions on the Application shown,
    /// each named after what it does (a verb and its object, `…` when it asks first), then the
    /// views, as tabs. One primary action: Sync N changes… (Sync again… with nothing to sync),
    /// or Stop the sync… while one runs; Roll back… next to it, with why it can't when it
    /// can't; Refresh from git and More as menus; Open in Argo CD on the right. No tooltip: what
    /// a button does is in its words, and the menus say it under each entry.
    pub(super) fn action_bar(
        &self,
        d: &Dashboard,
        c: Option<&Cards>,
        model: Option<&versions::Model>,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let k = d.current().cloned().filter(|k| self.find(k).is_some());
        let found = k.as_ref().and_then(|k| self.find(k));
        let offers = found.map(|a| Offers::of(&a.app));
        let running = offers.is_some_and(|o| o.terminate)
            || c.is_some_and(|c| c.summary.in_progress || c.last_sync.as_ref().is_some_and(|s| s.running));
        // What a sync changes, counted as the Sync diff card counts it: one per component.
        let changes = c.map_or(0, |c| if c.components.is_empty() { c.diff.total() } else { c.components.len() });
        let (rollback_to, rollback_why, rollback_label) = match c.zip(model) {
            Some((c, m)) => Self::rollback_choice(c, m),
            None => (None, None, "Roll back to the previous release…".to_string()),
        };
        let rollback_why =
            if running { Some("A sync is running: roll back once it ends.".to_string()) } else { rollback_why };
        let window = k.as_ref().and_then(|k| self.sync_window_status(k)).map(|(text, tone, _)| {
            h_flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_1()
                .text_xs()
                .text_color(if tone == Tone::Done { muted } else { tone.color(cx) })
                .child(Icon::new(Lucide::Timer).size_4())
                .child(selectable(text))
        });
        let refresh = {
            let view = cx.entity().downgrade();
            let k = k.clone();
            Button::new("argo-dash-refresh")
                .outline()
                .icon(Lucide::RefreshCw)
                .label("Refresh from git")
                .dropdown_caret(true)
                .disabled(k.is_none())
                .dropdown_menu(move |menu: PopupMenu, _, _| {
                    let Some(k) = k.clone() else { return menu };
                    let run = |action: ArgoAction| {
                        let (view, k) = (view.clone(), k.clone());
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            let _ = view.update(cx, |this, cx| this.act(&k, action, window, cx));
                        }
                    };
                    menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            menu_entry_text(
                                "Refresh from git",
                                "Argo CD reads git again and compares. Deploys nothing.",
                                cx,
                            )
                        })
                        .on_click(run(ArgoAction::Refresh)),
                    )
                    .item(
                        PopupMenuItem::element(move |_, cx| {
                            menu_entry_text(
                                "Hard refresh from git",
                                "Same, and renders the manifests again, without cache. Deploys nothing.",
                                cx,
                            )
                        })
                        .on_click(run(ArgoAction::HardRefresh)),
                    )
                })
        };
        let more = {
            let view = cx.entity().downgrade();
            let k = k.clone();
            let destination_ns = found.filter(|a| a.on.is_some()).map_or_default(|a| a.dest.namespace.clone());
            Button::new("argo-dash-more")
                .ghost()
                .label("More")
                .dropdown_caret(true)
                .disabled(k.is_none())
                .dropdown_menu(move |menu: PopupMenu, _, _| {
                    let Some(k) = k.clone() else { return menu };
                    let delete = |cascade: bool| {
                        let (view, k) = (view.clone(), k.clone());
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            let _ = view.update(cx, |this, cx| this.delete_app(&k, cascade, window, cx));
                        }
                    };
                    let destination = {
                        let (view, k) = (view.clone(), k.clone());
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            let _ = view.update(cx, |this, cx| this.open_destination(&k, cx));
                        }
                    };
                    let ns = destination_ns.clone();
                    let go = if ns.is_empty() {
                        "Go to the destination namespace →".to_string()
                    } else {
                        format!("Go to the {ns} namespace →")
                    };
                    menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            menu_entry_text(&go, "Its resources, in recouvrance's lists.", cx)
                        })
                        .disabled(ns.is_empty())
                        .on_click(destination),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::element(|_, cx| {
                            danger_entry_text(
                                "Delete with what it deployed…",
                                "Removes the Application and its resources. Asks first.",
                                cx,
                            )
                        })
                        .on_click(delete(true)),
                    )
                    .item(
                        PopupMenuItem::element(|_, cx| {
                            danger_entry_text(
                                "Delete, keeping what it deployed…",
                                "Removes the Application only. Asks first.",
                                cx,
                            )
                        })
                        .on_click(delete(false)),
                    )
                })
        };
        let open = k.clone().map(|k| {
            Button::new("argo-dash-open")
                .ghost()
                .icon(Lucide::ExternalLink)
                .label("Open in Argo CD")
                .on_click(cx.listener(move |this, _, _, cx| this.open(&k, cx)))
        });
        // The one primary action: sync what differs, or stop the sync running.
        let primary = if running {
            Button::new("argo-dash-terminate")
                .danger()
                .icon(Lucide::CircleStop)
                .label("Stop the sync…")
                .disabled(k.is_none())
                .on_click(cx.listener(|this, _, window, cx| this.confirm_stop(window, cx)))
        } else {
            let label = match changes {
                0 => "Sync again…".to_string(),
                1 => "Sync 1 change…".to_string(),
                n => format!("Sync {n} changes…"),
            };
            Button::new("argo-dash-sync")
                .when(changes > 0, ButtonVariants::primary)
                .when(changes == 0, Button::outline)
                .icon(Lucide::GitBranch)
                .label(label)
                .disabled(k.is_none())
                .on_click(cx.listener(|this, _, window, cx| this.open_sync_popup(window, cx)))
        };
        let rollback = Button::new("argo-dash-rollback")
            .outline()
            .icon(Lucide::Undo2)
            .label(rollback_label)
            .disabled(rollback_to.is_none() || running || k.is_none() || d.example.is_some())
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(id) = rollback_to {
                    this.confirm_rollback(id, window, cx);
                }
            }));
        let actions = h_flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(primary)
            .child(rollback)
            .child(div().w(px(1.)).h(px(20.)).bg(theme.border))
            .child(refresh)
            .child(more)
            .children(window);
        // Why Roll back… can't be clicked, said under it rather than on hover.
        let actions = v_flex().gap_0p5().child(actions).when_some(rollback_why.filter(|_| k.is_some()), |v, why| {
            v.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .text_xs()
                    .text_color(muted)
                    .child(Icon::new(Lucide::Info).size_3p5())
                    .child(selectable(why)),
            )
        });
        let counted = |label: &str, n: Option<usize>| match n {
            Some(n) if n > 0 => format!("{label} ({n})"),
            _ => label.to_string(),
        };
        let troubled = c.map(|c| c.nodes.iter().filter(|n| n.in_trouble()).count());
        let resources = match (c.map(|c| c.nodes.len()), troubled) {
            (Some(n), Some(bad)) if bad > 0 => format!("Resources ({n}, {bad} in trouble)"),
            (n, _) => counted("Resources", n),
        };
        // History and the last sync per resource open as dialogs from the Overview's cards.
        let views: [(String, Lucide, View); 3] = [
            ("Overview".into(), Lucide::LayoutDashboard, View::Overview),
            (resources, Lucide::Boxes, View::Resources),
            ("Details".into(), Lucide::Info, View::Details),
        ];
        let selected = views.iter().position(|(_, _, v)| *v == d.view).unwrap_or(0);
        let picked: Vec<View> = views.iter().map(|(_, _, v)| *v).collect();
        let entity = cx.entity().downgrade();
        let tabs = TabBar::new("argo-dash-views")
            .underline()
            .selected_index(selected)
            // `icon` would replace the label: the icon goes before it.
            .children(
                views.into_iter().map(|(label, icon, _)| Tab::new().prefix(Icon::new(icon).size_3p5()).label(label)),
            )
            .on_click(move |ix, _, cx| {
                let Some(&view) = picked.get(*ix) else { return };
                let _ = entity.update(cx, |this, cx| this.set_view(view, cx));
            });
        // The views, then Open in Argo CD at the right of their row (it leaves the app).
        v_flex().gap_2().child(actions).child(h_flex().items_end().child(div().flex_1().child(tabs)).children(open))
    }

    /// Confirm, then stop the sync running on the Application shown (Argo CD's terminate-op).
    /// Its dialog says where the sync is (its waves), what stays as it is (what was applied,
    /// the rollouts Kubernetes goes on with, what a running hook did), what won't happen (the
    /// waves not reached, a retry), and what then. Its buttons: Keep syncing, and Stop the sync in red;
    /// a production environment's name typed first.
    fn confirm_stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.dashboard else { return };
        let Some(k) = d.current().cloned() else { return };
        let Some(a) = self.find(&k).cloned() else { return };
        let (phases, waves) = match d.shown() {
            Some(Ok(c)) => (c.sync_phases.clone(), c.sync_waves.clone()),
            _ => (None, None),
        };
        let deploys: Vec<String> = self
            .sync_versions()
            .iter()
            .filter(|c| c.changed())
            .map(|c| format!("{} {}", c.name, c.after.clone().unwrap_or_else(|| "none".into())))
            .collect();
        let mut said = Vec::new();
        if let Some(p) = &phases {
            if let Some(t) = p.started {
                said.push(format!("Started {} ago", k8s::age(t)));
            }
            if let Some(by) = &p.by {
                said.push(format!("by {by}"));
            }
        }
        if !deploys.is_empty() {
            said.push(format!("deploys {}", deploys.join(", ")));
        }
        let note = if said.is_empty() { "Argo CD stops the sync running.".to_string() } else { said.join(" · ") };
        let title = format!("Stop the sync of {}?", d.title);
        let typed = environments::is_production(&d.kind).then(|| d.title.clone());
        let body: Rc<dyn Fn(&App) -> AnyElement> =
            Rc::new(move |cx: &App| stop_body(phases.as_ref(), waves.as_ref(), cx));
        let extra = ArgoExtra {
            title: Some(title),
            note: Some(note),
            body: Some(body),
            typed,
            ok: Some("Stop the sync".into()),
            cancel: Some("Keep syncing".into()),
            danger: true,
        };
        crate::details::confirm_api_action_with(
            &a.server,
            &a.app.namespace,
            &a.app.name,
            ArgoAction::Terminate,
            extra,
            window,
            cx,
        );
    }

    /// The state of the sync windows of the Application `k`'s project, as a status in words,
    /// its tone, and what hovering it says (the windows that apply, named).
    fn sync_window_status(&self, k: &Key) -> Option<(String, Tone, String)> {
        let rows = self.rows.as_ref()?;
        let a = rows.fleet.apps.iter().find(|a| a.has_key(k))?;
        let (next, now) = self.manual_sync(k)?;
        let windows = rows.fleet.windows_of(a);
        Some(window_status(&next, &a.app.project, windows.as_deref().map_err(String::as_str), now))
    }

    /// The view picked, full width; the cards for the Overview.
    pub(super) fn view_body(
        &self,
        d: &Dashboard,
        c: &Cards,
        m: &versions::Model,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match d.view {
            View::Overview => self.overview(d, c, m, cx),
            View::Resources => self.resources_view(d, c, cx),
            View::SyncStatus => self.sync_status_view(d, c, cx),
            View::History => self.history_view(d, c, m, cx),
            View::Details => self.details_view(d, c, cx),
        }
    }

    // MARK: Resources

    /// The resources in one list, full width, by category: the categories with resources in
    /// trouble first, each folded or unfolded by a click on its header (its count, and how many
    /// are in trouble), the worst first in each; a row says its health, kind, name whole and
    /// pods. Filtered by name or kind, by those in trouble, and by health. A click opens one on
    /// its cluster.
    fn resources_view(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let f = &d.filters;
        let kept: Vec<&Node> =
            c.nodes.iter().filter(|n| n.keeps(&self.res_query, f.only_problems, f.health.as_deref())).collect();
        let troubled = c.nodes.iter().filter(|n| n.in_trouble()).count();
        let mut healths: Vec<String> = c.nodes.iter().filter_map(|n| n.health.clone()).collect();
        healths.sort();
        healths.dedup();
        let k = d.current().cloned();
        let reaches = k.as_ref().and_then(|k| self.find(k)).and_then(|a| a.on.clone());
        let sections = sections(&kept);
        let fold_key = |cat: Category| format!("res-fold-{}", cat.title());
        let all_folded = !sections.is_empty() && sections.iter().all(|s| d.is_open(&fold_key(s.category)));
        let keys: Vec<String> = sections.iter().map(|s| fold_key(s.category)).collect();
        let fold_all = (sections.len() > 1).then(|| {
            link("argo-res-fold-all", if all_folded { "Unfold all" } else { "Fold all" }, cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(d) = &mut this.dashboard {
                        for key in &keys {
                            if all_folded {
                                d.open.remove(key);
                            } else {
                                d.open.insert(key.clone());
                            }
                        }
                    }
                    cx.notify();
                },
            ))
        });
        let filters = h_flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().w(px(260.)).child(Input::new(&self.res_search).small().cleanable(true)))
            .child(
                Button::new("argo-res-problems")
                    .small()
                    .when(f.only_problems, ButtonVariants::primary)
                    .when(!f.only_problems, Button::outline)
                    .label(format!("Only problems ({troubled})"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.change_view_filters(|f| f.only_problems = !f.only_problems, cx);
                    })),
            )
            .children(healths.into_iter().enumerate().map(|(i, h)| {
                let on = f.health.as_deref() == Some(h.as_str());
                let picked = h.clone();
                Button::new(("argo-res-health", i))
                    .small()
                    .when(on, ButtonVariants::primary)
                    .when(!on, Button::outline)
                    .label(h)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let picked = picked.clone();
                        this.change_view_filters(
                            |f| f.health = if f.health.as_ref() == Some(&picked) { None } else { Some(picked) },
                            cx,
                        );
                    }))
            }))
            .child(div().text_xs().text_color(muted).child(selectable(format!(
                "{} shown of {}",
                kept.len(),
                c.nodes.len()
            ))))
            .child(div().flex_1())
            .children(fold_all);
        let source = if c.problems.from_tree {
            match &reaches {
                Some(ctx) => format!("From Argo CD's resource tree. A click opens a resource on {ctx}."),
                None => "From Argo CD's resource tree. No context of your kubeconfig reaches its cluster.".to_string(),
            }
        } else {
            "From the Application's status (its resource tree wasn't read): pods unknown.".to_string()
        };
        let mut at = 0usize;
        let blocks: Vec<Div> = sections
            .iter()
            .enumerate()
            .map(|(si, s)| {
                let key = fold_key(s.category);
                let folded = d.is_open(&key);
                let header = h_flex()
                    .id(("argo-res-section", si))
                    .gap_2()
                    .items_center()
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .rounded_md()
                    .hover(|h| h.bg(theme.secondary))
                    .child(div().flex_none().w(px(12.)).text_xs().text_color(muted).child(selectable(if folded {
                        "▸"
                    } else {
                        "▾"
                    })))
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(selectable(s.category.title())))
                    .child(div().text_xs().text_color(muted).child(selectable(s.nodes.len().to_string())))
                    .when(s.troubled > 0, |h| h.child(chip(&format!("{} in trouble", s.troubled), Tone::Bad, cx)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_part(key.clone(), cx)));
                let rows: Vec<Stateful<Div>> = if folded {
                    Vec::new()
                } else {
                    s.nodes
                        .iter()
                        .map(|n| {
                            at += 1;
                            self.node_row(at, n, k.as_ref(), reaches.is_some(), cx)
                        })
                        .collect()
                };
                v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(if s.troubled > 0 { theme.danger.opacity(0.4) } else { theme.border })
                    .p_1()
                    .child(header)
                    .children(rows)
            })
            .collect();
        v_flex()
            .gap_2()
            .pb_4()
            .child(filters)
            .child(div().text_xs().text_color(muted).child(selectable(source)))
            .when(kept.is_empty(), |v| {
                v.child(div().p_2().text_sm().text_color(muted).child(selectable(if c.nodes.is_empty() {
                    "Argo CD lists no resource of it."
                } else {
                    "No resource matches the filters."
                })))
            })
            .children(blocks)
            .into_any_element()
    }

    /// One resource, in columns: its health's dot, its kind, its name whole (it wraps rather
    /// than being cut), its pods and its health; what Argo CD says of it under it when it isn't
    /// healthy.
    fn node_row(&self, i: usize, n: &Node, k: Option<&Key>, reaches: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let mut tip = vec![n.res.label()];
        tip.push(format!("Health: {}", n.health.as_deref().unwrap_or("none")));
        if let Some((p, _)) = &n.problem {
            tip.push(format!("Problems: {p}"));
        }
        if let Some(m) = &n.message {
            tip.push(m.clone());
        }
        tip.extend(n.pods_tip());
        if reaches {
            tip.push("Click to open it on its cluster".into());
        }
        let pods = n.pods_summary().map(|(text, tone)| div().text_color(tone.color(cx)).child(selectable(text)));
        let (state, tone) = n.state();
        let state = state.unwrap_or_default().to_string();
        let message = n.message.clone().filter(|_| matches!(tone, Tone::Bad | Tone::Busy));
        let (k, res) = (k.cloned(), n.res.clone());
        with_tip(("argo-res", i), tip.join("\n"))
            .flex()
            .flex_col()
            .px_2()
            .py_0p5()
            .rounded_md()
            .when(n.in_trouble(), |h| h.bg(theme.danger.opacity(0.08)))
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .child(div().flex_none().mt(px(5.)).size(px(8.)).rounded_full().bg(tone.color(cx)))
                    .child(
                        div()
                            .flex_none()
                            .w(px(KIND_W))
                            .truncate()
                            .text_xs()
                            .mt(px(2.))
                            .text_color(muted)
                            .child(selectable(n.res.kind.clone())),
                    )
                    .child(div().flex_1().min_w_0().child(selectable(n.res.name.clone())))
                    .child(div().flex_none().w(px(PODS_W)).text_xs().mt(px(2.)).children(pods))
                    .child(
                        div()
                            .flex_none()
                            .w(px(HEALTH_W))
                            .text_xs()
                            .mt(px(2.))
                            .text_color(tone.color(cx))
                            .child(selectable(state)),
                    ),
            )
            .when_some(message, |v, m| {
                v.child(div().pl(px(8. + KIND_W + 16.)).text_xs().text_color(muted).child(selectable(m)))
            })
            .when(reaches, |h| {
                h.cursor_pointer().hover(|s| s.bg(theme.secondary)).on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(k) = &k {
                        this.open_deployed(k, res.clone(), cx);
                    }
                }))
            })
    }

    // MARK: Sync status

    /// The last operation: what, its phase and message whole, when, how long, its revision and
    /// who started it; then its result per resource, in the order Argo CD runs them, filtered by
    /// status, health and hook.
    fn sync_status_view(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let Some(op) = &c.operation else {
            return div().p_2().text_sm().text_color(muted).child(selectable("No sync yet.")).into_any_element();
        };
        let now = Timestamp::now();
        let fact = |label: &str, value: String| {
            h_flex()
                .gap_2()
                .text_sm()
                .child(div().w(px(110.)).flex_none().text_color(muted).child(selectable(label.to_string())))
                .child(div().min_w_0().child(selectable(value)))
        };
        let duration = op.started.map(|s| {
            let end = op.finished.unwrap_or(now);
            let secs = (end.as_second() - s.as_second()).max(0);
            if op.finished.is_some() { span_text(secs) } else { format!("{} so far", span_text(secs)) }
        });
        let journal = self.journal_link("argo-dash-journal-status", d, cx);
        let header = card("Operation", Some(op.tone), cx)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .text_color(op.tone.color(cx))
                            .child(selectable(op.phase.clone())),
                    )
                    .child(div().text_sm().child(selectable(op.kind.clone()))),
            )
            .when_some(op.message.clone(), |v, m| v.child(fact("Message", m)))
            .when_some(op.started, |v, t| v.child(fact("Started", stamp(t))))
            .when_some(duration, |v, t| v.child(fact("Duration", t)))
            .when_some(op.finished, |v, t| v.child(fact("Finished", stamp(t))))
            .when_some(op.revision.clone(), |v, r| v.child(fact("Revision", short_revision(&r))))
            .when_some(op.by.clone(), |v, by| v.child(fact("Initiated by", by)))
            .when_some(op.retries, |v, n| v.child(fact("Retried", crate::plural::count(n as usize, "time"))))
            .children(journal.map(|j| h_flex().child(j)));
        let f = &d.filters;
        let rows: Vec<&SyncRow> = c
            .sync_rows
            .iter()
            .filter(|r| r.keeps(f.sync_status.as_deref(), f.sync_health.as_deref(), f.sync_hook))
            .collect();
        let values = |get: fn(&SyncRow) -> String| {
            let mut v: Vec<String> = c.sync_rows.iter().map(get).filter(|s| !s.is_empty()).collect();
            v.sort();
            v.dedup();
            v
        };
        let statuses = values(|r| r.step.result().to_string());
        let healths = values(|r| r.health.clone().unwrap_or_else(|| "None".into()));
        let picker = |id: &'static str,
                      label: &'static str,
                      values: Vec<String>,
                      current: Option<String>,
                      set: fn(&mut ViewFilters, Option<String>),
                      cx: &mut Context<Self>| {
            h_flex()
                .gap_1()
                .flex_wrap()
                .child(div().w(px(56.)).text_xs().text_color(muted).child(selectable(label)))
                .child(
                    choice((id, 0usize), "All".into(), current.is_none())
                        .on_click(cx.listener(move |this, _, _, cx| this.change_view_filters(|f| set(f, None), cx))),
                )
                .children(values.into_iter().enumerate().map(|(i, v)| {
                    let on = current.as_deref() == Some(v.as_str());
                    let picked = v.clone();
                    choice((id, i + 1), v, on).on_click(cx.listener(move |this, _, _, cx| {
                        let picked = picked.clone();
                        this.change_view_filters(|f| set(f, Some(picked)), cx);
                    }))
                }))
        };
        let hook = |id: usize, label: &str, value: Option<bool>, cx: &mut Context<Self>| {
            choice(("argo-sync-f-hook", id), label.to_string(), f.sync_hook == value)
                .on_click(cx.listener(move |this, _, _, cx| this.change_view_filters(|f| f.sync_hook = value, cx)))
        };
        let filters = v_flex()
            .gap_1()
            .child(picker(
                "argo-sync-f-status",
                "Status",
                statuses,
                f.sync_status.clone(),
                |f, v| f.sync_status = v,
                cx,
            ))
            .child(picker("argo-sync-f-health", "Health", healths, f.sync_health.clone(), |f, v| f.sync_health = v, cx))
            .child(
                h_flex()
                    .gap_1()
                    .child(div().w(px(56.)).text_xs().text_color(muted).child(selectable("Hook")))
                    .child(hook(0, "All", None, cx))
                    .child(hook(1, "Hooks", Some(true), cx))
                    .child(hook(2, "Not hooks", Some(false), cx)),
            );
        v_flex()
            .gap_2()
            .pb_4()
            .child(header)
            .child(filters)
            .child(div().text_xs().text_color(muted).child(selectable(format!(
                "{} shown of {} · in the order Argo CD runs them: phase, wave, hooks first",
                rows.len(),
                crate::plural::count(c.sync_rows.len(), "resource")
            ))))
            .child(sync_table(&rows, ROWS_SHOWN, cx))
            .into_any_element()
    }

    // MARK: History

    /// The history full width, its list unfolded, with the Versions card (its rollback).
    fn history_view(&self, d: &Dashboard, c: &Cards, m: &versions::Model, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_3()
            .pb_4()
            .child(self.history_card(d, c, cx))
            .when_some(d.compare.as_ref(), |v, cmp| v.child(self.compare_view(cmp, cx)))
            .child(self.versions_card(c, m, cx))
            .into_any_element()
    }

    // MARK: Details

    /// The Application's details: Summary, Sources, Manifest.
    fn details_view(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let det = &c.details;
        let tab = |id: &'static str, label: &'static str, t: DetailsTab, cx: &mut Context<Self>| {
            choice(id, label.to_string(), d.details_tab == t).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(d) = &mut this.dashboard {
                    d.details_tab = t;
                }
                cx.notify();
            }))
        };
        let tabs = h_flex()
            .gap_1()
            .child(tab("argo-det-summary", "Summary", DetailsTab::Summary, cx))
            .child(tab("argo-det-sources", "Sources", DetailsTab::Sources, cx))
            .child(tab("argo-det-manifest", "Manifest", DetailsTab::Manifest, cx));
        let row = |label: &str, value: AnyElement| {
            h_flex()
                .gap_3()
                .items_start()
                .py_0p5()
                .text_sm()
                .child(div().w(px(140.)).flex_none().text_color(muted).child(selectable(label.to_string())))
                .child(div().flex_1().min_w_0().child(value))
        };
        let text = |s: String| selectable(s).into_any_element();
        let body: AnyElement = match d.details_tab {
            DetailsTab::Summary => {
                let pairs = |list: &[(String, String)]| {
                    v_flex()
                        .gap_0p5()
                        .children(list.iter().map(|(k, v)| div().text_xs().child(selectable(format!("{k}={v}")))))
                        .into_any_element()
                };
                let annotations = if d.is_open("annotations") {
                    v_flex()
                        .gap_0p5()
                        .child(pairs(&det.annotations))
                        .child(self.toggle_link("annotations-fold", "annotations", "hide", d, cx))
                        .into_any_element()
                } else {
                    let label = format!("{} (show)", crate::plural::count(det.annotations.len(), "annotation"));
                    h_flex().child(self.toggle_link("annotations", "annotations", &label, d, cx)).into_any_element()
                };
                let cluster = match (det.cluster.is_empty(), det.server.is_empty()) {
                    (false, false) => format!("{} ({})", det.cluster, det.server),
                    (false, true) => det.cluster.clone(),
                    _ => det.server.clone(),
                };
                let status = match &det.revision {
                    Some(r) => format!("{} to {r}", det.sync),
                    None => det.sync.clone(),
                };
                let health = match &det.health_message {
                    Some(m) => format!("{} · {m}", det.health),
                    None => det.health.clone(),
                };
                let urls = v_flex()
                    .gap_0p5()
                    .children(det.urls.iter().enumerate().map(|(i, u)| {
                        let url = u.clone();
                        link(("argo-det-url", i), u, cx).on_click(move |_, _, cx| cx.open_url(&url))
                    }))
                    .into_any_element();
                let images = v_flex()
                    .gap_0p5()
                    .children(det.images.iter().map(|i| {
                        div().text_xs().font_family(theme.mono_font_family.clone()).child(selectable(i.clone()))
                    }))
                    .into_any_element();
                let namespace = det.namespace.clone();
                let copy_ns = with_tip("argo-det-ns", "Click to copy".into())
                    .cursor_pointer()
                    .child(selectable(namespace.clone()))
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(namespace.clone())))
                    .into_any_element();
                let or_none = |v: &[String]| if v.is_empty() { "none".to_string() } else { v.join(", ") };
                v_flex()
                    .child(row("Project", text(det.project.clone())))
                    .child(row("Labels", if det.labels.is_empty() { text("none".into()) } else { pairs(&det.labels) }))
                    .child(row("Annotations", annotations))
                    .child(row("Cluster", text(cluster)))
                    .child(row("Namespace", copy_ns))
                    .child(row("Created", text(det.created.map_or_else(|| "unknown".into(), stamp))))
                    .child(row("Auto-sync", text(det.auto_sync.clone())))
                    .child(row("Sync options", text(or_none(&det.sync_options))))
                    .child(row("Retry", text(det.retry.clone().unwrap_or_else(|| "off".into()))))
                    .child(row("Status", text(status)))
                    .child(row("Health", text(health)))
                    .child(row("Links", if det.urls.is_empty() { text("none".into()) } else { urls }))
                    .child(row("Images", if det.images.is_empty() { text("none".into()) } else { images }))
                    .into_any_element()
            }
            DetailsTab::Sources => v_flex()
                .gap_1()
                .when(det.sources.is_empty(), |v| {
                    v.child(div().text_sm().text_color(muted).child(selectable("No source read.")))
                })
                .children(det.sources.iter().enumerate().map(|(i, s)| {
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(div().w(px(24.)).text_color(muted).child(selectable(format!("{}", i + 1))))
                        .child(div().min_w_0().font_family(theme.mono_font_family.clone()).child(selectable(s.clone())))
                }))
                .into_any_element(),
            DetailsTab::Manifest => {
                let yaml = det.manifest.clone();
                v_flex()
                    .gap_1()
                    .child(h_flex().child(link("argo-det-copy", "copy", cx).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(yaml.clone()));
                    })))
                    .child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(theme.muted)
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .children(det.manifest.lines().map(|l| div().child(selectable(l.to_string())))),
                    )
                    .into_any_element()
            }
        };
        v_flex()
            .gap_2()
            .pb_4()
            .child(tabs)
            .when(c.note.is_some(), |v| {
                v.child(div().text_xs().text_color(theme.warning).child(selectable(
                    "From the Applications list's copy: some details aren't known until it is read again.",
                )))
            })
            .child(frame_full(cx).child(body))
            .into_any_element()
    }
}

/// The result per resource of a sync, one row each in the order given (at most `max`, then how
/// many more): its wave, kind, namespace, name (whole), status, health, hook and message
/// (whole). A step running is tinted, one that failed more: the Sync status view, and the sync
/// page while it follows a sync.
pub(in crate::ui::argo) fn sync_table(rows: &[&SyncRow], max: usize, cx: &App) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let cell = |w: f32| div().w(px(w)).flex_none().min_w_0().truncate();
    let head = h_flex()
        .gap_2()
        .px_2()
        .py_1()
        .text_xs()
        .text_color(muted)
        .border_b_1()
        .border_color(theme.border)
        .child(cell(44.).child(selectable("Wave")))
        .child(cell(140.).child(selectable("Kind")))
        .child(cell(130.).child(selectable("Namespace")))
        .child(div().flex_1().min_w(px(140.)).child(selectable("Name")))
        .child(cell(100.).child(selectable("Status")))
        .child(cell(96.).child(selectable("Health")))
        .child(cell(80.).child(selectable("Hook")))
        .child(div().flex_1().min_w(px(160.)).child(selectable("Message")));
    let more = rows.len().saturating_sub(max);
    let table = rows.iter().take(max).map(|r| {
        let st = &r.step;
        let tone = steps::tone(st);
        let health = r.health.clone().unwrap_or_else(|| "None".into());
        let hook = if r.hook { st.hook_type.clone() } else { String::new() };
        h_flex()
            .gap_2()
            .px_2()
            .py_0p5()
            .items_start()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .when(tone == Tone::Bad, |h| h.bg(theme.danger.opacity(0.08)))
            .when(tone == Tone::Busy, |h| h.bg(theme.warning.opacity(0.08)))
            .child(cell(44.).text_color(muted).child(selectable(r.wave.to_string())))
            .child(cell(140.).child(selectable(st.kind.clone())))
            .child(cell(130.).text_color(muted).child(selectable(st.namespace.clone())))
            .child(div().flex_1().min_w(px(140.)).child(selectable(st.name.clone())))
            .child(cell(100.).child(chip(steps::result_text(st), tone, cx)))
            .child(cell(96.).child(chip(&health, health_tone(r.health.as_deref()), cx)))
            .child(cell(80.).text_xs().text_color(muted).child(selectable(hook)))
            .child(div().flex_1().min_w(px(160.)).text_xs().child(selectable(st.message.clone())))
    });
    v_flex().child(head).children(table).when(more > 0, |v| {
        v.child(
            div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(muted)
                .child(selectable(format!("… {}", crate::plural::count(more, "more resource")))),
        )
    })
}

/// Resources listed in a sync's table, at most.
const ROWS_SHOWN: usize = 500;

/// A box full width.
fn frame_full(cx: &App) -> Div {
    super::frame(cx).w_full()
}

/// What the Stop the sync dialog shows under its note: where the sync is (its waves), what
/// stays as it is, what won't happen (each wave not reached), and what then. From Argo CD's
/// code: a terminate deletes the hooks still running, leaves what was applied, runs no later
/// wave and doesn't retry; Kubernetes goes on with the rollouts already applied.
pub(super) fn stop_body(phases: Option<&SyncPhases>, waves: Option<&SyncWaves>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let heading = |text: &str| {
        div()
            .pt_2()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(muted)
            .child(selectable(text.to_uppercase()))
    };
    let point = |warn: bool, bold: String, rest: String| {
        h_flex()
            .gap_1p5()
            .items_start()
            .text_sm()
            .child(div().flex_none().text_color(if warn { theme.warning } else { muted }).child(selectable(if warn {
                "⚠"
            } else {
                "–"
            })))
            .child(
                h_flex()
                    .min_w_0()
                    .flex_wrap()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable(bold)))
                    .child(div().child(selectable(rest))),
            )
    };
    let Some(p) = phases else {
        return v_flex()
            .gap_1()
            .child(heading("Stays as it is"))
            .child(point(true, "What was applied stays".into(), "and nothing is rolled back.".into()))
            .child(point(
                true,
                "Workloads rolling out keep rolling out:".into(),
                "Kubernetes does it, not Argo CD.".into(),
            ))
            .into_any_element();
    };
    let phase = |name: PhaseName| p.phases.iter().find(|x| x.name == name);
    let applied = waves.map_or_else(|| phase(PhaseName::Sync).map_or(0, |x| x.synced), SyncWaves::applied);
    let rolling = phase(PhaseName::Rollout).map_or(0, |x| x.workloads.iter().filter(|w| w.tone != Tone::Good).count());
    let running_hooks: Vec<String> = match waves {
        Some(w) => w.waves.iter().flat_map(Wave::hooks).filter(|m| m.waiting()).map(|m| m.res.name.clone()).collect(),
        None => p
            .phases
            .iter()
            .flat_map(|x| x.hooks.iter())
            .filter(|h| h.status == "Running")
            .map(|h| h.res.name.clone())
            .collect(),
    };
    // Where it is: in which wave, what it waits for; what is done, what is to come.
    let place = waves.and_then(|w| {
        let c = w.current()?;
        let at = w.place().filter(|(_, n)| *n > 1).map_or_default(|(i, n)| format!(", {i} of {n}"));
        let waiting = c.waiting();
        let what = if waiting > 0 {
            format!("waiting for {} to be healthy.", crate::plural::count(waiting, "resource"))
        } else {
            "Argo CD is applying it.".to_string()
        };
        Some(format!("In {}{at}: {what}", c.name))
    });
    let running_text = if running_hooks.is_empty() { "none".to_string() } else { running_hooks.join(", ") };
    let idle: Vec<&Wave> = waves.map_or_default(|w| w.idle().collect());
    let mut won_t: Vec<Div> = Vec::new();
    if idle.len() > 3 {
        let resources: usize = idle.iter().map(|x| x.resources().count()).sum();
        won_t.push(point(
            false,
            format!("The {} waves not reached:", idle.len()),
            format!(
                "{} keep their previous version, and their hooks don't run.",
                crate::plural::count(resources, "resource")
            ),
        ));
    } else {
        for x in &idle {
            let (bold, rest) = wont_run(x);
            won_t.push(point(false, bold, rest));
        }
    }
    won_t.push(point(
        false,
        "No retry:".into(),
        "Argo CD marks the sync Failed (“Operation terminated”) and doesn't try it again by itself.".into(),
    ));
    v_flex()
        .gap_1()
        .child(heading("Where it is now"))
        .children(waves.map(|w| super::waves::strip(w, cx)))
        .children(place.map(|t| div().text_sm().child(selectable(t))))
        .child(div().text_sm().text_color(muted).child(selectable(format!("Hooks running now: {running_text}."))))
        .child(heading("Stays as it is"))
        .child(point(
            true,
            format!("The {} already applied stay,", crate::plural::count(applied, "resource")),
            "new images included. Nothing is rolled back.".into(),
        ))
        .when(rolling > 0, |v| {
            v.child(point(
                true,
                format!("The {} rolling out keep rolling out:", crate::plural::count(rolling, "workload")),
                "Kubernetes does it, not Argo CD. Stopping Argo CD doesn't stop them.".into(),
            ))
        })
        .child(point(
            false,
            "A hook still running is deleted;".into(),
            "what it already did stays.".into(),
        ))
        .child(heading("Won't happen"))
        .children(won_t)
        .child(
            div()
                .pt_2()
                .text_sm()
                .text_color(muted)
                .child(selectable("Then: Sync again to finish (every hook runs again, a migration included), or Roll back to the previous release.")),
        )
        .into_any_element()
}

/// What won't happen of a wave not reached, in two parts (the first in bold): `Wave +10:`, `the
/// 34 CronJobs keep their previous version.`; `The PostSync hooks:`, `notify, restore.`
fn wont_run(x: &Wave) -> (String, String) {
    let hooks: Vec<String> = x.hooks().map(|m| m.res.name.clone()).collect();
    let resources: Vec<&Member> = x.resources().collect();
    if x.stage != Stage::Sync && resources.is_empty() {
        let names = if hooks.is_empty() { "they don't run.".to_string() } else { format!("{}.", hooks.join(", ")) };
        return (format!("The {} hooks:", x.stage.title()), names);
    }
    let mut parts: Vec<String> = Vec::new();
    match (resources.as_slice(), x.kinds().as_slice()) {
        ([], _) => {}
        ([one], _) => parts.push(format!("{} {} keeps its previous version", one.res.kind, one.res.name)),
        (_, [(k, n)]) => parts.push(format!("the {} keep their previous version", kind_count(k, *n))),
        (all, _) => {
            parts.push(format!("its {} keep their previous version", crate::plural::count(all.len(), "resource")));
        }
    }
    match hooks.as_slice() {
        [] => {}
        [one] => parts.push(format!("the hook {one} doesn't run")),
        many => parts.push(format!("the hooks {} don't run", many.join(", "))),
    }
    (format!("{}:", super::waves::capital(&x.name)), format!("{}.", parts.join("; ")))
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::window_status;
    use crate::k8s::argo::windows::{NextSync, SyncWindow};
    use crate::status::Tone;

    fn window(allow: bool) -> SyncWindow {
        SyncWindow {
            allow,
            schedule: "0 22 * * *".into(),
            duration: "1h".into(),
            applications: vec!["*".into()],
            namespaces: Vec::new(),
            clusters: Vec::new(),
            manual_sync: false,
            time_zone: "Europe/Paris".into(),
            and_operator: false,
        }
    }

    /// The status names the project's windows on hover, and never reads as a button's label.
    #[test]
    fn the_sync_windows_state_names_its_windows() {
        let now = Timestamp::from_second(1_700_000_000).unwrap();
        let w = window(true);
        let (text, tone, tip) = window_status(&NextSync::Now, "shop", Ok(&[&w]), now);
        assert_eq!((text.as_str(), tone), ("Sync window open", Tone::Good));
        assert!(tip.contains("project shop"), "{tip}");
        assert!(tip.contains("allow 0 22 * * * for 1h (Europe/Paris)"), "{tip}");
        let (text, tone, tip) = window_status(&NextSync::NoWindow, "shop", Ok(&[]), now);
        assert_eq!((text.as_str(), tone), ("No sync window", Tone::Done));
        assert!(tip.contains("any time"), "{tip}");
        let later = NextSync::At(Timestamp::from_second(1_700_003_600).unwrap());
        let (text, tone, _) = window_status(&later, "shop", Ok(&[&window(false)]), now);
        assert_eq!(tone, Tone::Busy);
        assert!(text.starts_with("Sync window closed: opens in "), "{text}");
        let (text, _, tip) = window_status(&NextSync::Unknown("not read yet".into()), "shop", Err("not read yet"), now);
        assert_eq!(text, "Sync windows unknown");
        assert!(tip.contains("not read yet"));
    }
}
