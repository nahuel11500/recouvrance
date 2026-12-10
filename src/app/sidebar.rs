//! The sidebar: pages, resource types by section, favorites, port-forwards.

use crate::ui::selectable::selectable;
use std::collections::HashMap;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::assets::IconNamed;
use gpui_kit::component::button::ButtonCustomVariant;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AppView, Route};
use crate::favorites::{Favorite, Favorites, SavedView};
use crate::k8s;
use crate::k8s::Kind;
use crate::ui::a11y::Control as _;

/// Buttons on the navy sidebar: light text, a slightly lighter hull on hover.
fn on_hull(cx: &App) -> ButtonCustomVariant {
    let t = cx.theme();
    ButtonCustomVariant::new(cx)
        .color(t.sidebar)
        .foreground(t.sidebar_foreground)
        .hover(t.sidebar_accent)
        .active(t.sidebar_accent)
        .shadow(false)
}

impl AppView {
    /// Start saved port-forwards again, finding their pods anew.
    /// Start a remembered forward again (its pod is found again by service or name).
    pub(super) fn start_saved_forward(&mut self, s: crate::settings::SavedForward, cx: &mut Context<Self>) {
        let Some(client) = self.clusters.iter().find(|c| c.0 == s.context).map(|c| c.1.clone()) else { return };
        let forwards = self.forwards.clone();
        cx.spawn(async move |_, cx| {
            // The pod's workload is worked out again (owner references, not the pod name).
            match k8s::resolve_forward_pod(client.clone(), s.namespace.clone(), s.service.clone(), s.pod.clone(), None)
                .await
            {
                Ok(pod) => {
                    forwards.update(cx, |f, cx| f.start(client, crate::settings::SavedForward { pod, ..s }, cx));
                }
                Err(e) => eprintln!("start forward {}/{}: {e:#}", s.namespace, s.pod),
            }
        })
        .detach();
    }

    pub(super) fn restore_forwards(&mut self, cx: &mut Context<Self>) {
        let contexts: Vec<String> = self.clusters.iter().map(|c| c.0.clone()).collect();
        let saved = self.forwards.read(cx).restorable(&contexts);
        for s in saved {
            // Restoring several at once does not open browser tabs.
            self.start_saved_forward(crate::settings::SavedForward { open_browser: false, ..s }, cx);
        }
    }

    /// The port forwards, at the bottom: one row saying how many run and how many are
    /// recent, which a click opens into the list.
    pub(super) fn render_forwards(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        // The sidebar is navy in both themes: status on it takes the bright colors.
        let status = super::bright_status();
        let (muted, danger, success, border, hover) = (
            theme.sidebar_foreground.opacity(0.62),
            status.danger,
            status.success,
            theme.sidebar_border,
            theme.sidebar_accent.opacity(0.6),
        );
        let items = &self.forwards.read(cx).items;
        let contexts: Vec<String> = self.clusters.iter().map(|c| c.0.clone()).collect();
        let restorable = self.forwards.read(cx).restorable(&contexts).len();
        let recent = self.forwards.read(cx).recent(&contexts);
        let agents = self.hub.forwards();
        let (running, recent_n) = (items.len() + agents.len(), recent.len().min(8));
        // The restorable ones are among the recent ones.
        if running + recent_n == 0 {
            return div().into_any_element();
        }
        let summary = match (running, recent_n) {
            (0, r) => format!("{r} recent"),
            (n, 0) => format!("{n} running"),
            (n, r) => format!("{n} running · {r} recent"),
        };
        let open = self.forwards_open;
        let header = h_flex()
            .id("forwards-toggle")
            .gap_1p5()
            .mx_2()
            .my_1()
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(|this, _, _, cx| {
                this.forwards_open = !this.forwards_open;
                cx.notify();
            }))
            .child(Icon::new(Lucide::ArrowRightLeft).size_4())
            .child(div().flex_1().child(selectable("Port forwards")))
            .child(div().text_xs().text_color(if running > 0 { success } else { muted }).child(selectable(summary)))
            .child(
                Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronUp }).size_3().text_color(muted),
            );
        if !open {
            return v_flex().border_t_1().border_color(border).child(header).into_any_element();
        }
        let list = v_flex()
            .id("forwards-list")
            .max_h(px(280.))
            .overflow_y_scroll()
            .px_2()
            .pb_2()
            .when(restorable > 1, |d| {
                d.child(
                    div().px_2().pb_1().child(
                        Button::new("restore-forwards")
                            .xsmall()
                            .custom(on_hull(cx))
                            .icon(Lucide::ArrowRightLeft)
                            .label(format!("Restore {restorable} port-forwards"))
                            .on_click(cx.listener(|this, _, _, cx| this.restore_forwards(cx))),
                    ),
                )
            })
            .children(items.iter().map(|f| {
                let id = f.id;
                let forwards = self.forwards.clone();
                let addr = f.address().unwrap_or_else(|| "starting…".into());
                let url = f.url();
                h_flex()
                    .gap_1()
                    .px_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(selectable(format!("{addr} → {}", f.remote))),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if f.error.is_some() { danger } else { muted })
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(selectable(f.error.clone().unwrap_or_else(|| f.label.clone()))),
                            ),
                    )
                    .when_some(url, |d, url| {
                        d.child(
                            Button::new(("open-pf", id))
                                .xsmall()
                                .custom(on_hull(cx))
                                .icon(Lucide::ExternalLink)
                                .accessibility_label("Open in the browser")
                                .tooltip(format!("Open {url}"))
                                .on_click(move |_, window, cx| crate::forwards::open_url(&url, window, cx)),
                        )
                    })
                    .child(
                        Button::new(("stop-pf", id))
                            .xsmall()
                            .custom(on_hull(cx))
                            .icon(Lucide::X)
                            .accessibility_label("Stop the port-forward")
                            .on_click(move |_, _, cx| forwards.update(cx, |f, cx| f.stop(id, cx))),
                    )
            }))
            // Agents' forwards: who opened them, until when; stopped like the others.
            .children(agents.into_iter().map(|f| {
                let (id, hub) = (f.id, self.hub.clone());
                let until = f.until.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%H:%M");
                let detail = f
                    .error
                    .clone()
                    .unwrap_or_else(|| format!("{}/{} · agent {} · until {until}", f.namespace, f.target, f.agent));
                h_flex()
                    .gap_1()
                    .px_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(selectable(format!("127.0.0.1:{} → {}", f.local, f.remote))),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if f.error.is_some() { danger } else { muted })
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(selectable(detail)),
                            ),
                    )
                    .child(
                        Button::new(("stop-agent-pf", id as usize))
                            .xsmall()
                            .custom(on_hull(cx))
                            .icon(Lucide::X)
                            .accessibility_label("Stop the agent's port-forward")
                            .tooltip("Stop the agent's port-forward")
                            .on_click(move |_, _, _| {
                                hub.stop_forwards(|x| x.id == id);
                            }),
                    )
            }))
            .children(recent.into_iter().take(8).enumerate().map(|(i, saved)| {
                let target = match &saved.service {
                    Some(svc) => format!("svc/{svc}"),
                    None => crate::forwards::pod_base(&saved.pod).to_string(),
                };
                let local = saved.local.map_or_default(|p| format!("localhost:{p} → "));
                let (start, forget) = (saved.clone(), saved.clone());
                h_flex()
                    .gap_1()
                    .px_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div().text_sm().text_color(muted).child(selectable(format!("{local}{}", saved.remote))),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(selectable(format!("{}/{target}", saved.namespace))),
                            ),
                    )
                    .child(
                        Button::new(("start-pf", i))
                            .xsmall()
                            .custom(on_hull(cx))
                            .icon(Lucide::Play)
                            .accessibility_label("Forward again")
                            .tooltip("Forward again")
                            .on_click(cx.listener(move |this, _, _, cx| this.start_saved_forward(start.clone(), cx))),
                    )
                    .child(
                        Button::new(("forget-pf", i))
                            .xsmall()
                            .custom(on_hull(cx))
                            .icon(Lucide::X)
                            .accessibility_label("Forget this port-forward")
                            .tooltip("Forget it")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                crate::forwards::forget(&forget);
                                cx.notify();
                            })),
                    )
            }));
        v_flex().border_t_1().border_color(border).child(header).child(list).into_any_element()
    }

    pub(super) fn render_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Colors::of(cx);
        // A screen reader is told about every row's star button, so they are all drawn then.
        let stars = Stars { hovered: self.star_row, all: window.is_a11y_active() };
        let query = self.kind_filter.read(cx).value().to_lowercase();
        let selected = self.kind.as_ref().filter(|_| self.route().is_resources()).map(Kind::key);
        // Pages, saved views, favorites and types scroll together under the filter, which
        // finds pages as well as types.
        let mut children: Vec<AnyElement> =
            self.page_links(&query, colors, cx).into_iter().map(IntoElement::into_any_element).collect();
        if query.is_empty() {
            children.extend(self.saved_views(colors, cx));
            children.extend(self.favorite_rows(selected.as_deref(), colors, cx));
        }
        let kinds = self.kind_rows(&query, selected.as_deref(), stars, colors, cx);
        if kinds.is_empty() && !query.is_empty() {
            children.push(
                div()
                    .px_2()
                    .pt_3()
                    .text_sm()
                    .text_color(colors.muted)
                    .child(selectable(format!("No resource type matches “{query}”")))
                    .into_any_element(),
            );
        }
        children.extend(kinds);
        let theme = cx.theme();
        // The box sits on the navy hull: a darker field and the sidebar's own light text
        // (the input's light field left that inherited light text unreadable).
        let filter = Input::new(&self.kind_filter)
            .small()
            .cleanable(true)
            .prefix(Icon::new(Lucide::Search).size_3p5().text_color(colors.muted))
            .bg(theme.sidebar_accent)
            .border_color(theme.sidebar_border)
            .text_color(theme.sidebar_foreground);
        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(self.sidebar_header(cx))
            .child(div().px_2().pt_3().pb_1().child(filter))
            .child(kinds_list(children).on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                // The pointer left the list: no row keeps its star, even one that went away
                // from under it.
                if !*hovered && this.star_row.take().is_some() {
                    cx.notify();
                }
            })))
            .child(self.render_forwards(cx))
    }

    /// Logo, the connected contexts (a click manages them), back and forward.
    fn sidebar_header(&self, cx: &mut Context<Self>) -> Div {
        let context = match self.clusters.len() {
            0 if self.connecting => {
                format!("Connecting to {}…", k8s::short_names::short_name(self.context.as_deref().unwrap_or_default()))
            }
            0 => "Not connected".into(),
            1 => k8s::short_names::short_name(&self.clusters[0].0),
            n => format!("{n} contexts"),
        };
        // The full names, which the label shortens.
        let mut names: Vec<&str> = self.clusters.iter().map(|c| c.0.as_str()).collect();
        if names.is_empty() && self.connecting {
            names.extend(self.context.as_deref());
        }
        let tip = SharedString::from(if names.is_empty() {
            "Manage contexts".to_string()
        } else {
            format!("{} — click to manage contexts", names.join(" · "))
        });
        h_flex()
            .gap_2()
            .px_3()
            .pt_3()
            .child(crate::ui::logo(px(22.)))
            .child(
                div()
                    .id("sidebar-context")
                    .flex_1()
                    .min_w_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .control(Role::Button, "Manage contexts", cx.theme().sidebar_primary)
                    .aria_description(context.clone())
                    .on_click(cx.listener(|this, _, _, cx| this.navigate(Route::Contexts, cx)))
                    .hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx))
                    .child(selectable(context)),
            )
            .child(
                Button::new("back")
                    .xsmall()
                    .custom(on_hull(cx))
                    .icon(Lucide::ArrowLeft)
                    .accessibility_label("Back")
                    .tooltip(super::with_keys("Back ({alt-left|cmd-[})"))
                    .disabled(self.pos == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.go(-1, cx))),
            )
            .child(
                Button::new("forward")
                    .xsmall()
                    .custom(on_hull(cx))
                    .icon(Lucide::ArrowRight)
                    .accessibility_label("Forward")
                    .tooltip(super::with_keys("Forward ({alt-right|cmd-]})"))
                    .disabled(self.pos + 1 >= self.history.len())
                    .on_click(cx.listener(|this, _, _, cx| this.go(1, cx))),
            )
    }

    /// The pages: agents (with pending approvals), assistant, problems (with their
    /// count), the timeline, overviews, Helm and Argo CD; those whose name has `query`.
    fn page_links(&self, query: &str, colors: Colors, cx: &mut Context<Self>) -> [Stateful<Div>; 8] {
        let route = self.route();
        // The sidebar is navy in both themes: status on it takes the bright colors, and a
        // badge's count the sidebar's own color (white reads at 2.2:1 on the bright amber).
        let (status, hull) = (super::bright_status(), cx.theme().sidebar);
        let (danger, warning) = (status.danger, status.warning);
        let badge = |n: usize, color: Hsla| {
            div().px_1p5().rounded_full().text_xs().bg(color).text_color(hull).child(selectable(n.to_string()))
        };
        let pending = self.approvals.read(cx).waiting_count();
        let nav_row = |id, icon, label, on| nav_row(id, icon, label, on, query, colors);
        [
            nav_row("nav-agents", Lucide::Bot, "Agents", route.is_agents())
                .on_click(cx.listener(|this, _, _, cx| this.navigate(Route::Agents, cx)))
                .when(!self.hub.agents_enabled(), |d| {
                    d.child(div().text_xs().text_color(danger).child(selectable("off")))
                })
                .when(pending > 0, |d| d.child(badge(pending, warning))),
            nav_row("nav-assistant", Lucide::Sparkles, "Assistant", matches!(route, Route::Assistant(_)))
                .on_click(cx.listener(|this, _, window, cx| this.open_assistant(window, cx))),
            nav_row("nav-problems", Lucide::TriangleAlert, "Problems", matches!(route, Route::Problems(_)))
                .on_click(cx.listener(|this, _, window, cx| this.open_problems(window, cx)))
                .when_some(self.problems.shown(), |d, (n, critical)| {
                    d.child(badge(n, if critical { danger } else { warning }))
                })
                .when_some(self.problems.tooltip(), |d, tip| {
                    // A context of the set that isn't connected is not in the counts: said.
                    let left_out = self.conn.left_out("Not counted", &k8s::short_names::short_name);
                    d.hoverable_tooltip(move |w, cx| {
                        let text = match &left_out {
                            Some(l) => SharedString::from(format!("{}\n{l}", tip.text())),
                            None => tip.text(),
                        };
                        crate::ui::selectable::text_tip(text, w, cx)
                    })
                }),
            nav_row("nav-timeline", Lucide::ClockArrowDown, "Timeline", matches!(route, Route::Timeline(_)))
                .on_click(cx.listener(|this, _, window, cx| this.open_timeline(window, cx))),
            nav_row("nav-cluster", Lucide::Server, "Cluster overview", matches!(route, Route::Cluster(_)))
                .on_click(cx.listener(|this, _, window, cx| this.open_cluster(window, cx))),
            nav_row(
                "nav-workloads",
                Lucide::LayoutDashboard,
                "Workloads overview",
                matches!(route, Route::Workloads(_)),
            )
            .on_click(cx.listener(|this, _, window, cx| this.open_workloads(window, cx))),
            nav_row("nav-helm", Lucide::Ship, "Helm releases", matches!(route, Route::Helm(_) | Route::HelmRelease(_)))
                .on_click(cx.listener(|this, _, window, cx| this.open_helm(window, cx))),
            nav_row("nav-argo", Lucide::GitFork, "Argo CD", matches!(route, Route::Argo(_)))
                .on_click(cx.listener(|this, _, window, cx| this.open_argo(window, cx))),
        ]
    }

    /// Saved views: a click applies one, the cross removes it.
    fn saved_views(&self, colors: Colors, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let views: Vec<SavedView> = self.favorites.read(cx).views().to_vec();
        if views.is_empty() {
            return Vec::new();
        }
        let mut rows = vec![section_header("Saved views".into(), Lucide::Bookmark, colors).into_any_element()];
        for (i, v) in views.into_iter().enumerate() {
            let detail = format!(
                "{} · {}{}",
                v.kind.split('.').next().unwrap_or_default(),
                match v.namespaces.len() {
                    0 => "all namespaces".to_string(),
                    1 => v.namespaces[0].clone(),
                    n => format!("{n} namespaces"),
                },
                if v.filter.is_empty() { String::new() } else { format!(" · {}", v.filter) }
            );
            let (favs, name) = (self.favorites.clone(), v.name.clone());
            let remove = move |cx: &mut App| favs.update(cx, |f, cx| f.remove_view(&name, cx));
            let title = v.name.clone();
            rows.push(
                two_line_row(("view", i), ("unview", i), title, detail, colors, remove)
                    .on_click(cx.listener(move |this, _, window, cx| this.apply_view(&v, window, cx)))
                    .into_any_element(),
            );
        }
        rows
    }

    /// Starred kinds, then the other favorites (contexts, namespaces, Argo CD Applications,
    /// objects), on any context: one on a context that isn't connected connects it when
    /// clicked, and one whose target is gone says so.
    fn favorite_rows(&self, selected: Option<&str>, colors: Colors, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let fav_kinds: Vec<String> = self.favorites.read(cx).kinds().to_vec();
        let favorites: Vec<Favorite> = self.favorites.read(cx).all();
        if fav_kinds.is_empty() && favorites.is_empty() {
            return Vec::new();
        }
        let mut rows = vec![section_header("Favorites".into(), Lucide::Star, colors).into_any_element()];
        for (i, key) in fav_kinds.iter().enumerate() {
            let Some(kind) = k8s::find_kind(&self.kinds, key).cloned() else { continue };
            let is_selected = selected == Some(kind.key().as_str());
            rows.push(
                kind_row(
                    ("fav-kind", i),
                    kind.label.clone(),
                    false,
                    is_selected,
                    key.clone(),
                    Star::On,
                    &self.favorites,
                    colors,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.select_kind(kind.clone(), cx)))
                .into_any_element(),
            );
        }
        let standings = self.favorite_standings(&favorites, cx);
        for (i, (f, standing)) in favorites.into_iter().zip(standings).enumerate() {
            let detail = match standing.note() {
                Some(note) => format!("{} · {note}", f.what()),
                None => f.what(),
            };
            let (favs, fav) = (self.favorites.clone(), f.clone());
            let remove = move |cx: &mut App| favs.update(cx, |favs, cx| favs.toggle(fav.clone(), cx));
            let row = two_line_row(("fav-obj", i), ("unfav", i), f.title(), detail, colors, remove);
            rows.push(
                row.when(standing.gone(), |d| d.opacity(0.6))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_favorite(f.clone(), true, window, cx)))
                    .into_any_element(),
            );
        }
        rows
    }

    /// The resource types matching `query`, by section; custom resources grouped by API
    /// group (folded unless searched or opened).
    fn kind_rows(
        &self,
        query: &str,
        selected: Option<&str>,
        stars: Stars,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let fav_kinds = self.favorites.read(cx).kinds().to_vec();
        // The noise discovery keeps for lookups is never listed, even when searched for.
        let matches = |k: &Kind| {
            k8s::in_sidebar(k)
                && (query.is_empty()
                    || k.label.to_lowercase().contains(query)
                    || k.ar.kind.to_lowercase().contains(query)
                    || k.ar.group.to_lowercase().contains(query))
        };
        // How many types each section shows, and the sections folded (all open while searching).
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for k in self.kinds.iter().filter(|k| matches(k)) {
            *counts.entry(k.section).or_default() += 1;
        }
        let folded: Vec<String> =
            if query.is_empty() { crate::settings::with(|s| s.sidebar_folded.clone()) } else { Vec::new() };
        let mut rows = Vec::new();
        let mut section = "";
        let mut group = String::new();
        for (i, kind) in self.kinds.iter().enumerate() {
            if !matches(kind) {
                continue;
            }
            let shut = folded.iter().any(|f| f == kind.section);
            if kind.section != section {
                section = kind.section;
                group.clear();
                let count = counts.get(section).copied().unwrap_or_default();
                rows.push(self.section_row(i, section, count, shut, query.is_empty(), colors, cx).into_any_element());
            }
            if shut {
                continue;
            }
            let is_selected = selected == Some(kind.key().as_str());
            let k = kind.clone();
            let select = cx.listener(move |this, _, _, cx| this.select_kind(k.clone(), cx));
            let star_key = kind.kubectl_name();
            let star = stars.of(("kind", i), fav_kinds.contains(&star_key));
            let on_hover = self.star_hover(("kind", i), cx);
            let row = |indent| {
                kind_row(("kind", i), kind.label.clone(), indent, is_selected, star_key, star, &self.favorites, colors)
                    .on_hover(on_hover)
                    .on_click(select)
                    .into_any_element()
            };
            if !k8s::is_custom(kind) {
                rows.push(row(false));
                continue;
            }
            // Custom resources: one collapsible row per API group, after the built-ins
            // of their section (under "Custom" when the section has built-ins too).
            let open = !query.is_empty() || self.expanded_groups.contains(&kind.ar.group);
            if kind.ar.group != group && group.is_empty() && section != k8s::CUSTOM_SECTION {
                rows.push(
                    div()
                        .px_2()
                        .pt_1()
                        .text_xs()
                        .text_color(colors.muted.opacity(0.8))
                        .child(selectable("Custom"))
                        .into_any_element(),
                );
            }
            if kind.ar.group != group {
                group.clone_from(&kind.ar.group);
                let g = group.clone();
                rows.push(
                    tip_if_cut(h_flex().id(("group", i)), &group, colors.fits)
                        .gap_1()
                        .px_2()
                        .py(px(3.))
                        .rounded_md()
                        .text_sm()
                        .text_color(colors.fg)
                        .cursor_pointer()
                        .hover(|s| s.bg(colors.active_bg.opacity(0.6)))
                        .control(Role::Button, group.clone(), colors.brass)
                        .aria_expanded(open)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded_groups.remove(&g) {
                                this.expanded_groups.insert(g.clone());
                            }
                            cx.notify();
                        }))
                        .child(
                            Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                                .size_3()
                                .text_color(colors.muted),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(selectable(group.clone())),
                        )
                        .into_any_element(),
                );
            }
            if open {
                rows.push(row(true));
            }
        }
        rows
    }
}

impl AppView {
    /// Keeps [`AppView::star_row`] on the type row under the pointer.
    fn star_hover(&self, id: RowId, cx: &mut Context<Self>) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(move |this, hovered: &bool, _, cx| {
            let now = hovered_row(this.star_row, id, *hovered);
            if now != this.star_row {
                this.star_row = now;
                cx.notify();
            }
        })
    }

    /// A section's header: its name and how many types it holds; a click folds or opens it
    /// (kept in settings.json), except while searching.
    #[allow(clippy::too_many_arguments)]
    fn section_row(
        &self,
        i: usize,
        section: &'static str,
        count: usize,
        shut: bool,
        foldable: bool,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        section_header(section.into(), section_icon(section), colors)
            .id(("section", i))
            .rounded_md()
            .child(div().flex_1())
            .child(div().font_weight(FontWeight::NORMAL).text_color(colors.muted).child(selectable(count.to_string())))
            .when(foldable, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(colors.active_bg.opacity(0.6)))
                    .control(Role::Button, section, colors.brass)
                    .aria_expanded(!shut)
                    .child(
                        Icon::new(if shut { IconName::ChevronRight } else { IconName::ChevronDown })
                            .size_3()
                            .text_color(colors.muted),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        crate::settings::update(|s| {
                            if s.sidebar_folded.iter().any(|f| f == section) {
                                s.sidebar_folded.retain(|f| f != section);
                            } else {
                                s.sidebar_folded.push(section.to_string());
                            }
                        });
                        cx.notify();
                    }))
            })
    }
}

/// A type row: its kind of row (a favorite or a type) and its index.
pub(super) type RowId = (&'static str, usize);

/// The row under the pointer once it entered (`hovered`) or left the row `id`: a row left
/// that isn't the one noted (the pointer already entered the next) changes nothing.
fn hovered_row(now: Option<RowId>, id: RowId, hovered: bool) -> Option<RowId> {
    if hovered { Some(id) } else { now.filter(|r| *r != id) }
}

/// Which type rows draw their star.
#[derive(Clone, Copy)]
struct Stars {
    /// The row under the pointer.
    hovered: Option<RowId>,
    /// Every row (a screen reader reads them).
    all: bool,
}

impl Stars {
    fn of(self, id: RowId, starred: bool) -> Star {
        match starred {
            true => Star::On,
            false if self.all || self.hovered == Some(id) => Star::Off,
            false => Star::Hidden,
        }
    }
}

/// A type row's star.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Star {
    /// Starred: drawn, yellow.
    On,
    /// Not starred, drawn: it shows while the row is hovered.
    Off,
    /// Not starred and not drawn: only its room is kept, so the label is cut at the same place.
    Hidden,
}

/// The sidebar's colors, and how many characters of a row's label fit.
#[derive(Clone, Copy)]
struct Colors {
    /// Characters a row's label shows before it is cut (a little under, to be safe).
    fits: usize,
    fg: Hsla,
    muted: Hsla,
    active_bg: Hsla,
    /// The selected type is marked with a brass bar, like a fitting on the hull.
    brass: Hsla,
}

impl Colors {
    fn of(cx: &App) -> Self {
        let theme = cx.theme();
        // About 7.5 px a character at the sidebar's text size; the row's padding and star
        // take the rest.
        let width = crate::settings::with(crate::settings::sidebar_width_in);
        let fits = ((width - 56.) / (7.5 * crate::app::zoom(cx))).max(0.) as usize;
        Self {
            fits,
            fg: theme.sidebar_foreground,
            muted: theme.sidebar_foreground.opacity(0.62),
            active_bg: theme.sidebar_accent,
            brass: theme.sidebar_primary,
        }
    }
}

/// The whole text in a tooltip, when `text` is longer than the `fits` characters shown.
fn tip_if_cut(row: Stateful<Div>, text: &str, fits: usize) -> Stateful<Div> {
    if text.chars().count() <= fits {
        return row;
    }
    let text = SharedString::from(text.to_string());
    row.hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(text.clone(), w, cx))
}

/// A section's name in small capitals, brighter than the details under it.
fn section_header(label: SharedString, icon: Lucide, colors: Colors) -> Div {
    h_flex()
        .gap_1p5()
        .mt_3()
        .py_1()
        .px_2()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.fg.opacity(0.8))
        .child(Icon::new(icon).size_3p5())
        .child(selectable(label.to_uppercase()))
}

/// A page link at the top of the sidebar, hidden when its name doesn't have `query`.
fn nav_row(
    id: &'static str,
    icon: Lucide,
    label: &'static str,
    on: bool,
    query: &str,
    colors: Colors,
) -> Stateful<Div> {
    // A row the filter hides is no tab stop either: gpui still registers a hidden element's focus.
    let shown = label.to_lowercase().contains(query);
    h_flex()
        .id(id)
        .when(!shown, Styled::hidden)
        .when(shown, |d| d.control(Role::Link, label, colors.brass).aria_selected(on))
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(on, |d| d.bg(colors.active_bg))
        .hover(|s| s.bg(colors.active_bg.opacity(0.6)))
        .child(Icon::new(icon).size_4())
        .child(div().flex_1().child(selectable(label)))
}

/// A resource type's row, with its star (shown on hover unless starred).
#[allow(clippy::too_many_arguments)]
fn kind_row(
    id: (&'static str, usize),
    label: String,
    indent: bool,
    is_selected: bool,
    star_key: String,
    star: Star,
    favs: &Entity<Favorites>,
    colors: Colors,
) -> Stateful<Div> {
    let starred = star == Star::On;
    let row = tip_if_cut(h_flex().id(id), &label, colors.fits.saturating_sub(if indent { 3 } else { 0 }));
    row.debug_selector(|| format!("row-{}-{}", id.0, id.1))
        .px_2()
        .when(indent, Styled::pl_5)
        .py(px(3.))
        .rounded_md()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.fg)
        .cursor_pointer()
        .border_l_2()
        .border_color(if is_selected { colors.brass } else { transparent_black() })
        .when(is_selected, |d| d.bg(colors.active_bg))
        .hover(|s| s.bg(colors.active_bg.opacity(0.6)))
        .control(Role::Link, label.clone(), colors.brass)
        .aria_selected(is_selected)
        .child(
            div()
                .debug_selector(|| format!("label-{}-{}", id.0, id.1))
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(selectable(label)),
        )
        .map(|row| match star {
            // Its room only: the label is cut at the same place.
            Star::Hidden => row.child(div().flex_shrink_0().size_3()),
            Star::On | Star::Off => {
                let group = SharedString::from(format!("{}-{}", id.0, id.1));
                let favs = favs.clone();
                row.group(group.clone()).child(
                    // Named for screen readers; the keyboard stars the type on screen with `*`.
                    div()
                        .id(SharedString::from(format!("star-{group}")))
                        .debug_selector(|| format!("star-{group}"))
                        .role(Role::Button)
                        .aria_label(if starred { "Remove from favorites" } else { "Add to favorites" })
                        .when(!starred, |d| d.opacity(0.).group_hover(group.clone(), |s| s.opacity(0.5)))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            favs.update(cx, |f, cx| f.toggle_kind(star_key.clone(), cx));
                        })
                        .child(if starred {
                            glyph(IconName::StarFill, yellow())
                        } else {
                            glyph(Lucide::Star, colors.fg)
                        }),
                )
            }
        })
}

/// The pages, favorites and types under the filter, scrolling together. A block, not a flex
/// column: its rows stack the same, and a block's layout costs less on every frame (#1250).
fn kinds_list(rows: Vec<AnyElement>) -> Stateful<Div> {
    div().id("kinds").flex_1().min_h_0().overflow_y_scroll().px_2().pb_4().children(rows)
}

/// An icon drawn at 12 px in `color`, as `Icon::new(name).size_3()` draws it, as a plain
/// `svg` element: `Icon` is a component, which costs an id and a render of its own on every
/// frame, and the sidebar draws one per row (#1250).
fn glyph(name: impl IconNamed, color: Hsla) -> Svg {
    svg().path(name.path()).flex_shrink_0().size_3().text_color(color)
}

/// A saved view or a favorite object: its name over a detail line, and a cross (on
/// hover) that removes it.
fn two_line_row(
    id: (&'static str, usize),
    remove_id: (&'static str, usize),
    title: String,
    detail: String,
    colors: Colors,
    remove: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    let line = || div().overflow_hidden().text_ellipsis().whitespace_nowrap();
    tip_if_cut(h_flex().id(id), &title, colors.fits)
        .group(id.0)
        .px_2()
        .py(px(3.))
        .gap_1()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .hover(|s| s.bg(colors.active_bg.opacity(0.6)))
        .control(Role::Link, title.clone(), colors.brass)
        .aria_description(detail.clone())
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(line().font_weight(FontWeight::MEDIUM).child(selectable(title)))
                .child(line().text_xs().text_color(colors.muted).child(selectable(detail))),
        )
        .child(
            div()
                .id(remove_id)
                .role(Role::Button)
                .aria_label("Remove")
                .opacity(0.)
                .group_hover(id.0, |s| s.opacity(0.6))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    remove(cx);
                })
                .child(Icon::new(Lucide::X).size_3()),
        )
}

pub(super) fn section_icon(section: &str) -> Lucide {
    match section {
        "Cluster" => Lucide::Server,
        "Workloads" => Lucide::Boxes,
        "Networking" => Lucide::Network,
        "Configuration" => Lucide::SlidersHorizontal,
        "Storage" => Lucide::Database,
        "Access Control" => Lucide::Shield,
        "Administration" => Lucide::Settings,
        "Data" => Lucide::Cylinder,
        "Observability" => Lucide::Activity,
        "Delivery" => Lucide::GitBranch,
        "Cloud" => Lucide::Cloud,
        _ => Lucide::Puzzle,
    }
}

#[cfg(all(test, feature = "dev"))]
mod tests {
    use gpui_kit::assets::IconName as Lucide;
    use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
    // Not `gpui_kit::*`: its `test` macro would shadow the `#[test]` that `#[gpui_kit::test]` expands to.
    use gpui_kit::{
        AnyElement, AppContext as _, Bounds, Context, Entity, InteractiveElement as _, IntoElement, Modifiers,
        ParentElement as _, Pixels, Render, StatefulInteractiveElement as _, Styled as _, TestAppContext,
        VisualTestContext, Window, div, point, px, rgb, yellow,
    };

    use gpui_kit::prelude::FluentBuilder as _;

    use super::{Colors, RowId, Stars, glyph, hovered_row, kind_row, kinds_list, section_header};
    use crate::favorites::Favorites;

    /// Rows as the sidebar lists them: a section's header (its top margin), then types (a
    /// label beside a star), a second section; `block` in the sidebar's list, else in the
    /// flex column it was before.
    struct List {
        block: bool,
    }

    fn colors() -> Colors {
        let c: gpui_kit::Hsla = rgb(0x00dd_eeff).into();
        Colors { fits: 30, fg: c, muted: c, active_bg: c, brass: c }
    }

    fn rows() -> Vec<AnyElement> {
        let row = |i: usize, label: &'static str| {
            h_flex()
                .debug_selector(move || format!("row-{i}"))
                .px_2()
                .py(px(3.))
                .text_sm()
                .border_l_2()
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
                .child(div().child(glyph(Lucide::Star, colors().fg)))
                .into_any_element()
        };
        let header = |i: usize, name: &'static str| {
            section_header(name.into(), Lucide::Server, colors())
                .debug_selector(move || format!("row-{i}"))
                .into_any_element()
        };
        vec![
            header(0, "Cluster"),
            row(1, "Nodes"),
            row(2, "Namespaces with a name longer than the sidebar is wide, cut short"),
            header(3, "Workloads"),
            row(4, "Pods"),
        ]
    }

    impl Render for List {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let list = if self.block {
                kinds_list(rows())
            } else {
                v_flex().id("kinds").flex_1().min_h_0().overflow_y_scroll().px_2().pb_4().children(rows())
            };
            v_flex().w(px(260.)).h(px(400.)).child(list)
        }
    }

    fn drawn(cx: &mut TestAppContext, block: bool) -> Vec<Bounds<Pixels>> {
        let (_, cx) = cx.add_window_view(|_, _| List { block });
        cx.update(|window, cx| drop(window.draw(cx)));
        ["row-0", "row-1", "row-2", "row-3", "row-4"]
            .into_iter()
            .map(|name| cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is drawn")))
            .collect()
    }

    #[gpui_kit::test]
    fn the_types_list_lays_its_rows_out_as_the_flex_column_did(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (block, column) = (drawn(cx, true), drawn(cx, false));
        assert_eq!(block, column);
        // And they stack: each row below the one before, the list's width.
        for pair in block.windows(2) {
            assert!(pair[1].top() >= pair[0].bottom(), "{pair:?}");
            assert_eq!(pair[0].size.width, pair[1].size.width);
        }
    }

    struct StarIcons {
        plain: bool,
    }

    impl Render for StarIcons {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let fg = colors().fg;
            let star = |i: usize, e: AnyElement| div().debug_selector(move || format!("star-{i}")).child(e);
            h_flex().text_sm().text_color(fg).map(|d| {
                if self.plain {
                    d.child(star(0, glyph(Lucide::Star, fg).into_any_element()))
                        .child(star(1, glyph(IconName::StarFill, yellow()).into_any_element()))
                } else {
                    d.child(star(0, Icon::new(Lucide::Star).size_3().into_any_element()))
                        .child(star(1, Icon::new(IconName::StarFill).size_3().text_color(yellow()).into_any_element()))
                }
            })
        }
    }

    #[gpui_kit::test]
    fn a_rows_star_takes_the_place_the_icon_took(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut at = |plain| {
            let (_, cx) = cx.add_window_view(|_, _| StarIcons { plain });
            cx.update(|window, cx| drop(window.draw(cx)));
            ["star-0", "star-1"].map(|name| cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is drawn")))
        };
        let (plain, icon) = (at(true), at(false));
        assert_eq!(plain, icon);
        assert_eq!(plain[0].size.width, px(12.));
    }

    /// Type rows as the sidebar draws them, the pointer tracked as `AppView` tracks it;
    /// `all` as when a screen reader reads the window.
    struct TypeRows {
        hovered: Option<RowId>,
        all: bool,
        favs: Entity<Favorites>,
    }

    const TYPES: [&str; 3] = ["nodes", "pods", "a type whose name is longer than the sidebar is wide"];

    impl Render for TypeRows {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let stars = Stars { hovered: self.hovered, all: self.all };
            let starred = self.favs.read(cx).kinds().to_vec();
            let rows = TYPES.iter().enumerate().map(|(i, key)| {
                let id = ("kind", i);
                let star = stars.of(id, starred.iter().any(|k| k == key));
                kind_row(id, (*key).to_string(), false, false, (*key).to_string(), star, &self.favs, colors()).on_hover(
                    cx.listener(move |this, hovered: &bool, _, cx| {
                        this.hovered = hovered_row(this.hovered, id, *hovered);
                        cx.notify();
                    }),
                )
            });
            v_flex().w(px(260.)).children(rows)
        }
    }

    /// The rows in a window, "nodes" starred.
    fn type_rows(cx: &mut TestAppContext, all: bool) -> (Entity<Favorites>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let dir = std::env::temp_dir().join(format!("recouvrance-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let favs = cx.new(|_| Favorites::load_at(dir.join("favorites.json")));
        favs.update(cx, |f, cx| f.toggle_kind("nodes".into(), cx));
        let shown = favs.clone();
        let (_, cx) = cx.add_window_view(move |_, cx| {
            cx.observe(&shown, |_, _, cx| cx.notify()).detach();
            TypeRows { hovered: None, all, favs: shown }
        });
        cx.update(|window, cx| drop(window.draw(cx)));
        (favs, cx)
    }

    /// The rows whose star is drawn.
    fn stars(cx: &mut VisualTestContext) -> Vec<usize> {
        cx.update(|window, cx| drop(window.draw(cx)));
        (0..TYPES.len()).filter(|i| cx.debug_bounds(format!("star-kind-{i}").leak()).is_some()).collect()
    }

    fn hover(cx: &mut VisualTestContext, row: usize) {
        let at = cx.debug_bounds(format!("row-kind-{row}").leak()).expect("drawn").center();
        cx.simulate_mouse_move(at, None, Modifiers::default());
        cx.run_until_parked();
    }

    fn label(cx: &mut VisualTestContext, row: usize) -> Bounds<Pixels> {
        cx.update(|window, cx| drop(window.draw(cx)));
        cx.debug_bounds(format!("label-kind-{row}").leak()).expect("drawn")
    }

    /// A starred type's star is always drawn, another's only while its row is hovered; the
    /// label is cut at the same place either way.
    #[gpui_kit::test]
    fn only_a_starred_or_hovered_rows_star_is_drawn(cx: &mut TestAppContext) {
        let (_, cx) = type_rows(cx, false);
        assert_eq!(stars(cx), [0]);
        let cut = label(cx, 2);
        hover(cx, 1);
        assert_eq!(stars(cx), [0, 1]);
        hover(cx, 2);
        assert_eq!(stars(cx), [0, 2]);
        assert_eq!(label(cx, 2), cut, "the star drawn takes the room kept for it");
        hover(cx, 0);
        assert_eq!(stars(cx), [0]);
        cx.simulate_mouse_move(point(px(5.), px(2000.)), None, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(stars(cx), [0]);
    }

    /// A click on a hovered row's star stars the type, which keeps its star once the pointer
    /// left; a click on it again takes it off.
    #[gpui_kit::test]
    fn a_click_on_a_hovered_rows_star_stars_it(cx: &mut TestAppContext) {
        let (favs, cx) = type_rows(cx, false);
        hover(cx, 1);
        stars(cx);
        let star = cx.debug_bounds("star-kind-1").expect("drawn while hovered").center();
        cx.simulate_click(star, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(favs.read_with(cx, |f, _| f.kinds().to_vec()), ["nodes", "pods"]);
        cx.simulate_mouse_move(point(px(5.), px(2000.)), None, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(stars(cx), [0, 1]);
        cx.simulate_click(star, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(favs.read_with(cx, |f, _| f.kinds().to_vec()), ["nodes"]);
    }

    /// A screen reader is told of every row's star button, hovered or not.
    #[gpui_kit::test]
    fn with_a_screen_reader_every_star_is_drawn(cx: &mut TestAppContext) {
        let (_, cx) = type_rows(cx, true);
        assert_eq!(stars(cx), [0, 1, 2]);
    }

    /// The pointer enters the next row before it leaves the last: the next keeps its star.
    #[test]
    fn leaving_a_row_after_entering_the_next_keeps_the_next() {
        let (a, b) = (("kind", 1), ("kind", 2));
        assert_eq!(hovered_row(None, a, true), Some(a));
        assert_eq!(hovered_row(Some(a), b, true), Some(b));
        assert_eq!(hovered_row(Some(b), a, false), Some(b));
        assert_eq!(hovered_row(Some(b), b, false), None);
    }
}
