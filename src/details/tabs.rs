//! Rendering of the detail tabs: overview, containers, ports, YAML, events, and the page itself.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Editor;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{DetailPanel, DetailTab, container_names, writes_enabled};
use crate::k8s;
use crate::ui::ToneColor as _;
use crate::ui::selectable::{copy_menu, selectable};

impl DetailPanel {
    pub(super) fn render_overview(&self, cx: &mut Context<Self>) -> AnyElement {
        match (&self.object, &self.yaml_error) {
            (Some(value), _) if self.obj.kind.is("", "Service") => v_flex()
                .size_full()
                .gap_3()
                .child(self.render_service_ports(value, cx))
                .child(div().flex_1().min_h_0().child(self.overview_body(value, cx)))
                .into_any_element(),
            (Some(value), _) if self.data_editor.is_some() => v_flex()
                .id("data-editor")
                .size_full()
                .overflow_y_scroll()
                .gap_3()
                .children(self.data_editor.clone())
                .child(crate::overview::render(&self.ctx(value, cx), cx))
                .into_any_element(),
            (Some(value), _) => {
                let body = self.overview_body(value, cx);
                if !self.obj.kind.is("", "Secret") {
                    return body;
                }
                v_flex()
                    .size_full()
                    .gap_2()
                    .child(
                        h_flex().px_2().child(
                            Button::new("reveal-all")
                                .xsmall()
                                .ghost()
                                .icon(if self.reveal_secrets { Lucide::EyeOff } else { Lucide::Eye })
                                .label(if self.reveal_secrets { "Hide values" } else { "Reveal all" })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.set_yaml_view(!this.reveal_secrets, this.show_managed, window, cx);
                                })),
                        ),
                    )
                    .child(div().flex_1().min_h_0().child(body))
                    .into_any_element()
            }
            (None, Some(err)) => error_box(err.clone(), cx).into_any_element(),
            (None, None) => {
                div().text_color(cx.theme().muted_foreground).child(selectable("Loading…")).into_any_element()
            }
        }
    }

    /// The overview, as a list on pages with a pods table: only the rows on screen are laid out.
    fn overview_body(&self, value: &serde_json::Value, cx: &mut Context<Self>) -> AnyElement {
        let ctx = self.ctx(value, cx);
        let Some(rows) = crate::overview::list_rows(&ctx) else {
            return crate::overview::render(&ctx, cx);
        };
        let state = &self.overview_list;
        let (old, new) = (state.item_count(), rows + 2);
        if old < 2 {
            state.reset(new);
        } else if new > old {
            // Rows come and go: add or drop them at the end of the table, so the page
            // does not jump back to the top.
            state.splice(old - 1..old - 1, new - old);
        } else if new < old {
            state.splice(new - 1..old - 1, 0);
        }
        let panel = cx.entity().downgrade();
        list(self.overview_list.clone(), move |ix, _, cx| {
            let Some(entity) = panel.upgrade() else { return div().into_any_element() };
            let this = entity.read(cx);
            let Some(value) = &this.object else { return div().into_any_element() };
            crate::overview::item(&this.ctx_for(value, panel.clone()), ix, cx)
        })
        .size_full()
        .into_any_element()
    }

    pub(super) fn render_container(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(value) = &self.object else {
            return div().into_any_element();
        };
        let Some(name) = container_names(value).get(ix).map(|(name, _)| name.clone()) else {
            return div().into_any_element();
        };
        let (n1, n2) = (name.clone(), name.clone());
        v_flex()
            .size_full()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .px_2()
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(selectable("Files")))
                    .child(
                        Button::new("file-down")
                            .xsmall()
                            .outline()
                            .icon(Lucide::Download)
                            .label("Download…")
                            .tooltip("Copy a file or folder out of the container to ~/Downloads (kubectl cp)")
                            .on_click(cx.listener(move |this, _, w, cx| this.download_dialog(n1.clone(), w, cx))),
                    )
                    .child(
                        Button::new("file-up")
                            .xsmall()
                            .outline()
                            .icon(Lucide::Upload)
                            .label("Upload…")
                            .tooltip("Copy a local file into the container (kubectl cp)")
                            .on_click(cx.listener(move |this, _, w, cx| this.upload_pick(n2.clone(), w, cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(crate::overview::container(&self.ctx(value, cx), &name, cx)))
            .into_any_element()
    }

    /// Service ports, forwarded to a ready pod behind the Service.
    pub(super) fn render_service_ports(&self, svc: &serde_json::Value, cx: &mut Context<Self>) -> AnyElement {
        let ports = svc.pointer("/spec/ports").and_then(|p| p.as_array()).cloned().unwrap_or_default();
        if ports.is_empty() {
            return div().into_any_element();
        }
        let ready_pod = self.related.pods.iter().find(|p| k8s::pod_ready(p));
        let muted = cx.theme().muted_foreground;
        let Some(pod) = ready_pod.cloned() else {
            return div()
                .px_2()
                .text_xs()
                .text_color(muted)
                .child(selectable(if self.related.pods.is_empty() {
                    "Port forward: no pods behind this Service"
                } else {
                    "Port forward: no ready pod"
                }))
                .into_any_element();
        };
        let pod_name = pod.pointer("/metadata/name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        // targetPort may be a number or a container port name.
        let resolve = |sp: &serde_json::Value, port: i64| -> Option<u16> {
            let target = &sp["targetPort"];
            if let Some(n) = target.as_i64() {
                return u16::try_from(n).ok();
            }
            let Some(name) = target.as_str() else { return u16::try_from(port).ok() };
            k8s::named_target_port(&pod, name, sp).and_then(|n| u16::try_from(n).ok())
        };
        let ns = self.obj.namespace.clone().unwrap_or_default();
        h_flex()
            .px_2()
            .gap_2()
            .flex_wrap()
            .child(div().text_xs().text_color(muted).child(selectable(format!("Port forward (via {pod_name})"))))
            .children(ports.iter().enumerate().filter_map(|(i, p)| {
                let port = p["port"].as_i64()?;
                let remote = resolve(p, port)?;
                let label = match p["name"].as_str() {
                    Some(n) => format!("{n}:{port}"),
                    None => port.to_string(),
                };
                let (client, forwards) = (self.client.clone(), self.forwards.clone());
                let saved = crate::settings::SavedForward {
                    context: self.context.clone(),
                    namespace: ns.clone(),
                    service: Some(self.obj.name.clone()),
                    pod: pod_name.clone(),
                    remote,
                    local: None,
                    address: None,
                    https: remote == 443 || remote == 8443,
                    open_browser: crate::forwards::opens_browser(remote, p["name"].as_str()),
                };
                let opts = saved.clone();
                Some(
                    h_flex()
                        .child(
                            Button::new(("svc-pf", i))
                                .xsmall()
                                .outline()
                                .icon(Lucide::ArrowRightLeft)
                                .label(label)
                                .on_click(move |_, _, cx| {
                                    forwards.update(cx, |f, cx| f.start(client.clone(), saved.clone(), cx));
                                }),
                        )
                        .child(
                            Button::new(("svc-pf-opt", i))
                                .xsmall()
                                .ghost()
                                .icon(Lucide::Settings2)
                                .accessibility_label("Forward with options")
                                .tooltip("Forward with options: local port, address, https, open in browser")
                                .on_click(
                                    cx.listener(move |this, _, w, cx| this.pf_options_dialog(opts.clone(), w, cx)),
                                ),
                        ),
                )
            }))
            .into_any_element()
    }

    /// Forward a port of this pod: right away, or after the options dialog.
    pub fn forward_port(
        &mut self,
        port: u16,
        name: Option<&str>,
        options: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = crate::settings::SavedForward {
            context: self.context.clone(),
            namespace: self.obj.namespace.clone().unwrap_or_default(),
            service: None,
            pod: self.obj.name.clone(),
            remote: port,
            local: None,
            address: None,
            https: port == 443 || port == 8443,
            open_browser: crate::forwards::opens_browser(port, name),
        };
        if options {
            self.pf_options_dialog(saved, window, cx);
        } else {
            let client = self.client.clone();
            self.forwards.update(cx, |f, cx| f.start(client, saved, cx));
        }
    }

    /// Show Secret values or managedFields (or not). The YAML editor is reloaded
    /// for that, so unsaved edits there are only thrown away after asking.
    pub(super) fn set_yaml_view(&mut self, reveal: bool, managed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let apply = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.reveal_secrets = reveal;
            this.show_managed = managed;
            this.refresh_yaml(window, cx);
            cx.notify();
        };
        if self.yaml.read(cx).value().as_ref() == self.yaml_text {
            apply(self, window, cx);
            return;
        }
        let panel = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let panel = panel.clone();
            alert
                .title(selectable("Discard your YAML edits?"))
                .description(selectable(
                    "The YAML editor is reloaded to show this, which loses the changes you have not saved.",
                ))
                .show_cancel(true)
                .ok_text("Discard edits")
                .ok_variant(component::button::ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = panel.update(cx, |this, cx| apply(this, window, cx));
                    true
                })
        });
    }

    pub(super) fn render_yaml(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(err) = &self.yaml_error {
            return error_box(err.clone(), cx).into_any_element();
        }
        let is_secret = self.obj.kind.is("", "Secret");
        v_flex()
            .size_full()
            .gap_2()
            .child(
                h_flex()
                    .gap_4()
                    .when(is_secret, |d| {
                        d.child(
                            Checkbox::new("reveal")
                                .label("Reveal secret values")
                                .checked(self.reveal_secrets)
                                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                                    this.set_yaml_view(*checked, this.show_managed, window, cx);
                                })),
                        )
                    })
                    .child(Checkbox::new("managed").label("managedFields").checked(self.show_managed).on_click(
                        cx.listener(|this, v: &bool, window, cx| {
                            this.set_yaml_view(this.reveal_secrets, *v, window, cx);
                        }),
                    ))
                    .child(
                        Checkbox::new("field-docs").label("Field docs").checked(self.field_docs.is_some()).on_click(
                            cx.listener(|this, v: &bool, _, cx| {
                                this.toggle_field_docs(*v, cx);
                            }),
                        ),
                    ),
            )
            .when(writes_enabled(cx), |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(selectable("Write mode: edit the YAML, then"))
                        .child(
                            Button::new("apply-yaml")
                                .xsmall()
                                .primary()
                                .label("Validate & save…")
                                .on_click(cx.listener(|this, _, window, cx| this.apply_yaml(window, cx))),
                        )
                        .child(Button::new("reset-yaml").xsmall().ghost().label("Discard edits").on_click(
                            cx.listener(|this, _, window, cx| {
                                this.refresh_yaml(window, cx);
                                cx.notify();
                            }),
                        )),
                )
            })
            .children(self.render_changed_meanwhile(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .items_start()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(Editor::new(&self.yaml).readonly(!writes_enabled(cx)).h_full()),
                    )
                    .children(self.field_docs.clone().map(|d| div().w(px(380.)).h_full().child(d))),
            )
            .into_any_element()
    }

    pub(super) fn render_events(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        match &self.events {
            None => div().text_color(muted).child(selectable("Loading…")).into_any_element(),
            Some(Err(e)) => error_box(e.clone(), cx).into_any_element(),
            Some(Ok(events)) if events.is_empty() => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_1()
                .child(div().text_lg().child(selectable("No recent events")))
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(selectable("Events have a default time to live of 1 hour in Kubernetes")),
                )
                .into_any_element(),
            Some(Ok(events)) => {
                let warnings = events.iter().filter(|e| is_warning(e)).count();
                // Picking warnings when there are none would show nothing.
                let only = self.warnings_only && warnings > 0;
                v_flex()
                    .size_full()
                    .gap_2()
                    .child(self.events_summary(events.len(), warnings, only, cx))
                    .child(
                        v_flex()
                            .id("events")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(events.iter().filter(|e| !only || is_warning(e)).map(|e| event_row(e, cx))),
                    )
                    .into_any_element()
            }
        }
    }

    /// How many events, and the warnings among them: a pill that shows them alone.
    fn events_summary(&self, total: usize, warnings: usize, only: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, warning) = (theme.muted_foreground, theme.warning);
        h_flex()
            .gap_2()
            .px_2()
            .text_sm()
            .child(div().text_color(muted).child(selectable(crate::plural::count(total, "event"))))
            .when(warnings > 0, |d| {
                d.child(
                    h_flex()
                        .id("events-warnings-only")
                        .gap_1()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(warning.opacity(if only { 0.25 } else { 0.1 }))
                        .border_1()
                        .border_color(if only { warning } else { warning.opacity(0.) })
                        .hover(|s| s.bg(warning.opacity(0.2)))
                        .child(Icon::new(Lucide::TriangleAlert).size_3p5().text_color(warning))
                        .child(selectable(crate::plural::count(warnings, "warning")))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.warnings_only = !this.warnings_only;
                            cx.notify();
                        })),
                )
            })
            .when(only, |d| d.child(div().text_color(muted).child(selectable("shown alone"))))
    }
}

fn is_warning(e: &k8s::EventLine) -> bool {
    e.kind == "Warning"
}

/// A tab's count: a small number on a tint of its color.
fn count_badge(n: usize, color: Hsla) -> impl IntoElement {
    div()
        .ml_1p5()
        .px_1p5()
        .rounded_full()
        .text_xs()
        .bg(color.opacity(0.15))
        .text_color(color)
        .child(selectable(n.to_string()))
}

/// One event: what happened and who said so, the message, then when and how often.
fn event_row(e: &k8s::EventLine, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let warning = is_warning(e);
    let tone = if warning { theme.warning } else { theme.muted_foreground };
    let when = e.last.map_or_default(|t| format!("{} ago", k8s::age(t)));
    h_flex()
        .w_full()
        .items_start()
        .gap_3()
        .px_2()
        .py_2()
        .border_b_1()
        .border_color(theme.border)
        .when(warning, |d| d.bg(theme.warning.opacity(0.05)))
        .child(
            div()
                .pt_0p5()
                .child(Icon::new(if warning { Lucide::TriangleAlert } else { Lucide::Info }).size_4().text_color(tone)),
        )
        .child(
            v_flex()
                .w(px(200.))
                .flex_none()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(warning, |d| d.text_color(theme.warning))
                        .child(selectable(e.reason.clone())),
                )
                .when(!e.source.is_empty(), |d| {
                    d.child(div().text_xs().text_color(theme.muted_foreground).child(selectable(e.source.clone())))
                }),
        )
        .child(div().flex_1().min_w_0().text_sm().child(selectable(e.message.clone())))
        .child(
            v_flex()
                .flex_none()
                .items_end()
                .gap_0p5()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(div().text_sm().child(selectable(when)))
                .children(e.repeats().map(selectable)),
        )
}

impl Render for DetailPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tabs = vec![DetailTab::Overview];
        if crate::reachability::Target::of(&self.obj.kind).is_some() {
            tabs.push(DetailTab::Reachability);
        }
        let containers = self.object.as_ref().map_or_default(container_names);
        // How many events, in the warning color when one is a warning.
        let events_badge = match &self.events {
            Some(Ok(events)) if !events.is_empty() => {
                let warned = events.iter().any(is_warning);
                Some((events.len(), if warned { cx.theme().warning } else { cx.theme().muted_foreground }))
            }
            _ => None,
        };
        if self.obj.kind.is("", "Pod") {
            tabs.extend((0..containers.len()).map(DetailTab::Container));
        }
        if self.obj.kind.is("apps", "Deployment")
            || self.obj.kind.is("apps", "StatefulSet")
            || self.obj.kind.is("apps", "DaemonSet")
        {
            tabs.push(DetailTab::Revisions);
        }
        // Every kind has a Map: at least its owners and what it owns.
        tabs.push(DetailTab::Map);
        if self.logs.is_some() {
            tabs.push(DetailTab::Logs);
        }
        tabs.extend([DetailTab::Yaml, DetailTab::Compare, DetailTab::History, DetailTab::Events]);
        if self.files.is_some() {
            tabs.push(DetailTab::Files);
        }
        if self.terminal.is_some() {
            tabs.push(DetailTab::Shell);
        }
        if self.debug_terminal.is_some() {
            tabs.push(DetailTab::Debug);
        }
        if !tabs.contains(&self.tab) {
            self.tab = DetailTab::Overview;
        }
        let selected = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
        // Pages of text get a right-click "Copy" for what is selected; the editor, the
        // file browser and the terminals have their own.
        let copy = !matches!(self.tab, DetailTab::Yaml | DetailTab::Files | DetailTab::Shell | DetailTab::Debug);
        let body = match self.tab {
            DetailTab::Overview => self.render_overview(cx),
            DetailTab::Container(ix) => self.render_container(ix, cx),
            DetailTab::Reachability => self.render_reachability(cx),
            DetailTab::Compare => self.render_compare(cx),
            DetailTab::History => self.render_history(cx),
            DetailTab::Map => self.render_map(cx),
            DetailTab::Revisions => match &self.object {
                Some(v) => crate::overview::revisions(&self.ctx(v, cx), cx),
                None => div().into_any_element(),
            },
            DetailTab::Yaml => self.render_yaml(cx),
            DetailTab::Events => self.render_events(cx),
            DetailTab::Logs => {
                self.logs.clone().map_or_else(|| div().into_any_element(), IntoElement::into_any_element)
            }
            DetailTab::Files => {
                self.files.clone().map_or_else(|| div().into_any_element(), IntoElement::into_any_element)
            }
            DetailTab::Shell => {
                self.terminal.clone().map_or_else(|| div().into_any_element(), IntoElement::into_any_element)
            }
            DetailTab::Debug => {
                self.debug_terminal.clone().map_or_else(|| div().into_any_element(), IntoElement::into_any_element)
            }
        };
        let created = self
            .object
            .as_ref()
            .and_then(|o| o.pointer("/metadata/creationTimestamp"))
            .and_then(|v| v.as_str())
            .and_then(|t| t.parse::<jiff::Timestamp>().ok());
        let dot = self.object.as_ref().map_or(crate::status::Tone::Good, |o| title_tone(&self.obj.kind, o)).color(cx);
        let full_name = self.obj.name.clone();
        let actions = h_flex()
            .gap_1()
            .child(
                Button::new("download-yaml")
                    .small()
                    .ghost()
                    .icon(Lucide::FileDown)
                    .accessibility_label("Save the YAML")
                    .tooltip("Save the YAML to ~/Downloads (Secret values stay masked unless revealed)")
                    .on_click(cx.listener(|this, _, window, cx| this.download_yaml(window, cx))),
            )
            .child(self.render_actions(cx));
        let theme = cx.theme().clone();
        let view = cx.entity().downgrade();
        v_flex()
            .size_full()
            .bg(theme.background)
            .child(
                v_flex()
                    .px_4()
                    .pt_3()
                    .pb_1()
                    .gap_0p5()
                    .child(heading_path(&self.context, &self.obj.kind.ar.kind, cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(heading_name(self.obj.namespace.as_deref(), &self.obj.name, cx))
                            .child({
                                let fav = self.favorite();
                                let starred = self.favorites.read(cx).has(&fav);
                                let favs = self.favorites.clone();
                                Button::new("star")
                                    .xsmall()
                                    .ghost()
                                    .icon(if starred {
                                        Icon::new(IconName::StarFill).text_color(yellow())
                                    } else {
                                        Icon::new(Lucide::Star)
                                    })
                                    .accessibility_label(if starred {
                                        "Remove from favorites"
                                    } else {
                                        "Add to favorites"
                                    })
                                    .tooltip(crate::app::with_keys(if starred {
                                        "Remove from favorites ({*})"
                                    } else {
                                        "Add to favorites ({*})"
                                    }))
                                    .on_click(move |_, _, cx| favs.update(cx, |f, cx| f.toggle(fav.clone(), cx)))
                            })
                            .child(
                                Button::new("copy-name")
                                    .xsmall()
                                    .ghost()
                                    .icon(Lucide::Copy)
                                    .accessibility_label("Copy the name")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(full_name.clone()));
                                    }),
                            )
                            .when_some(created, |d, t| {
                                d.child(
                                    h_flex()
                                        .gap_1()
                                        .text_xs()
                                        .text_color(dot)
                                        .child(div().size_1p5().rounded_full().bg(dot))
                                        .child(selectable(k8s::age(t))),
                                )
                            })
                            .child(div().flex_1())
                            .child(actions),
                    ),
            )
            .child(
                // Keyed on the layout and selection: the underline's spring animation
                // caches tab positions, which went stale when tabs appeared before the
                // selected one or while streaming logs re-rendered every frame.
                TabBar::new(SharedString::from(format!("detail-tabs-{}-{selected}", tabs.len())))
                    .underline()
                    .px_2()
                    .selected_index(selected)
                    .children(tabs.iter().map(|t| {
                        match t {
                            DetailTab::Container(ix) => {
                                let (name, kind) = containers.get(*ix).cloned().unzip();
                                let tab = Tab::new()
                                    .prefix(Icon::new(Lucide::Box).size_3p5())
                                    .label(name.unwrap_or_default());
                                // Sidecars, init and debug containers say what they are.
                                match kind.and_then(k8s::ContainerKind::tag) {
                                    Some(tag) => tab.suffix(
                                        div()
                                            .ml_1p5()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(selectable(tag)),
                                    ),
                                    None => tab,
                                }
                            }
                            DetailTab::Events => match events_badge {
                                Some((n, color)) => Tab::new().label("Events").suffix(count_badge(n, color)),
                                None => Tab::new().label("Events"),
                            },
                            other => Tab::new().label(match other {
                                DetailTab::Overview => "Overview",
                                DetailTab::Revisions => "Revisions",
                                DetailTab::Reachability => "Reachability",
                                DetailTab::Map => "Map",
                                DetailTab::Compare => "Compare",
                                DetailTab::History => "History",
                                DetailTab::Yaml => "YAML",
                                DetailTab::Logs => "Logs",
                                DetailTab::Files => "Files",
                                DetailTab::Shell => "Shell",
                                DetailTab::Debug => "Debug",
                                DetailTab::Events | DetailTab::Container(_) => "",
                            }),
                        }
                    }))
                    .on_click(move |ix, _, cx| {
                        let tab = tabs[*ix];
                        let _ = view.update(cx, |this, cx| {
                            this.tab = tab;
                            this.resume_logs_if_shown(cx);
                            this.tab_opened(cx);
                            cx.notify();
                        });
                    }),
            )
            .child(if copy {
                div().id("detail-body").flex_1().min_h_0().p_2().child(body).context_menu(copy_menu).into_any_element()
            } else {
                div().flex_1().min_h_0().p_2().child(body).into_any_element()
            })
    }
}

/// The tone of the dot before the object's age: its state where its kind has one kubectl
/// shows (a node's Status, a pod's), else what its own status says: the worst of its
/// conditions as the page shows them, its phase, its health (`status::object_tone`). Good
/// when nothing says otherwise. A node that stopped reporting is red.
fn title_tone(kind: &k8s::Kind, obj: &serde_json::Value) -> crate::status::Tone {
    use crate::status::Tone;
    if kind.is("", "Node") {
        crate::status::node_tone(&crate::taints::node_status_of(obj)).unwrap_or(Tone::Good)
    } else if kind.is("", "Pod") {
        crate::status::tone(&crate::overview::pod_status(obj)).unwrap_or(Tone::Good)
    } else {
        crate::status::object_tone(obj).unwrap_or(Tone::Good)
    }
}

pub(super) fn error_box(msg: SharedString, cx: &App) -> impl IntoElement {
    div()
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().danger)
        .text_color(cx.theme().danger)
        .text_sm()
        .child(selectable(msg))
}

/// The first line of an object's page: its context and its kind, selectable.
pub(crate) fn heading_path(context: &str, kind: &str, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .gap_1()
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(selectable(context.to_string()))
        .child(selectable("·"))
        .child(div().text_color(theme.blue).child(selectable(kind.to_string())))
}

/// An object's name as its page's title, after its namespace: "shop / web", selectable,
/// cut when the window is narrow.
pub(crate) fn heading_name(namespace: Option<&str>, name: &str, cx: &App) -> Div {
    h_flex()
        .min_w_0()
        .text_xl()
        .overflow_hidden()
        .whitespace_nowrap()
        .when_some(namespace, |d, ns| {
            d.child(div().text_color(cx.theme().muted_foreground).child(selectable(format!("{ns} / "))))
        })
        .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable(name.to_string())))
}
