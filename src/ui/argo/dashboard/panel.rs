//! The Events & logs panel of the environment page: on the right, over the page, without
//! blocking it (a nonmodal side panel: the list stays usable, another row's `Events & logs →`
//! changes what it shows); over a popup, a second dialog over it. It shows one object's problems, its Kubernetes events (the newest
//! first, warnings marked) and its pods' logs (recouvrance's log viewer: previous container,
//! follow, search), then `Go to the <name> page →`.
//!
//! Read when it opens, on the context that reaches the Application's cluster: reading only.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ArgoView;
use crate::details::{LogsView, PlacedPod, PodPlace};
use crate::k8s;
use crate::k8s::argo::diagnosis::{self, Res};
use crate::status::Tone;
use crate::ui::ToneColor as _;
use crate::ui::selectable::selectable;

/// The panel's width.
const WIDTH: f32 = 640.;
/// Events listed, at most (the newest).
const EVENTS: usize = 30;
/// Pods whose logs are merged, at most.
const LOG_PODS: usize = 10;
/// The logs' height in the panel.
const LOGS_H: f32 = 420.;

/// What the panel shows: the object, its problems as the page has them, and what was read.
pub(super) struct Panel {
    res: Res,
    problems: Vec<(String, Tone, Option<String>)>,
    events: Option<Result<Vec<k8s::EventLine>, String>>,
    logs: Option<Result<Entity<LogsView>, String>>,
    load: crate::latest::Latest,
}

impl Panel {
    /// Stop its logs' streams: the panel closes or shows another object.
    fn stop(&self, cx: &mut App) {
        if let Some(Ok(logs)) = &self.logs {
            logs.update(cx, |l, _| l.pause());
        }
    }
}

impl ArgoView {
    /// Show `res` (an object of the Application shown) in the Events & logs panel: open it,
    /// or show this object in its place when it is open. Its events and its pods are read on
    /// the context that reaches the Application's cluster.
    pub(super) fn open_panel(&mut self, res: Res, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.dashboard else { return };
        let Some(k) = d.current().cloned() else { return };
        let Some(context) = self.find(&k).and_then(|a| a.on.clone()) else { return };
        let problems = match d.shown() {
            Some(Ok(c)) => c
                .problems
                .rows
                .iter()
                .filter(|p| p.res.name == res.name && p.res.namespace == res.namespace)
                .map(|p| (format!("{}: {}", p.res.kind, p.status), p.tone, p.why.clone()))
                .collect(),
            _ => Vec::new(),
        };
        let was_open = self.dashboard.as_ref().is_some_and(|d| d.panel.is_some());
        if let Some(old) = self.dashboard.as_mut().and_then(|d| d.panel.take()) {
            old.stop(cx);
        }
        let mut panel = Panel { res: res.clone(), problems, events: None, logs: None, load: Default::default() };
        let work = {
            let (context, res) = (context.clone(), res);
            async move {
                let client = k8s::connect(context.clone()).await.map_err(|e| e.to_string())?;
                let kind = diagnosis::kind_on(client.clone(), context.clone(), res.clone())
                    .await
                    .map_err(|e| e.to_string())?;
                let events = k8s::events_for(client.clone(), res.object(kind.clone())).await.map_err(|e| e.to_string());
                let pods = if res.kind == "Pod" {
                    k8s::log_pod(client.clone(), res.namespace.clone(), res.name.clone()).await.map(|p| vec![p])
                } else {
                    k8s::log_pods_of(client.clone(), kind, res.namespace.clone(), res.name.clone()).await
                }
                .map_err(|e| e.to_string());
                Ok::<_, String>((client, events, pods))
            }
        };
        panel.load.spawn_in(window, cx, work, move |this, read, window, cx| {
            let Some(p) = this.dashboard.as_mut().and_then(|d| d.panel.as_mut()) else { return };
            match read {
                Err(e) => {
                    p.events = Some(Err(e.clone()));
                    p.logs = Some(Err(e));
                }
                Ok((client, events, pods)) => {
                    p.events = Some(events.map(|mut v| {
                        v.truncate(EVENTS);
                        v
                    }));
                    p.logs = Some(match pods {
                        Err(e) => Err(e),
                        Ok(pods) if pods.is_empty() => Err("No pod: no log to read.".into()),
                        Ok(pods) => {
                            let place = PodPlace { context, client, ns: p.res.namespace.clone() };
                            let left_out = pods.len().saturating_sub(LOG_PODS);
                            let placed: Vec<PlacedPod> = pods
                                .into_iter()
                                .take(LOG_PODS)
                                .map(|pod| PlacedPod {
                                    place: place.clone(),
                                    name: pod.name,
                                    containers: pod.containers,
                                })
                                .collect();
                            let logs = cx.new(|cx| LogsView::of_places(place, placed, left_out, window, cx));
                            logs.update(cx, LogsView::resume);
                            Ok(logs)
                        }
                    });
                }
            }
            cx.notify();
        });
        if let Some(d) = &mut self.dashboard {
            d.panel = Some(panel);
        }
        cx.notify();
        if was_open {
            // Open already (beside the page or over a popup): it shows this object now.
            return;
        }
        let view = cx.entity().downgrade();
        if window.has_active_dialog(cx) {
            // Over a popup: a sheet would be drawn under it, so the panel is a second dialog
            // over it; Escape closes the panel first, then the popup.
            window.open_dialog(cx, move |dialog, _, cx| {
                let body = view.update(cx, |this, cx| this.panel_body(cx)).unwrap_or_else(|_| div().into_any_element());
                let close = view.clone();
                dialog.title(selectable("Events & logs")).w(px(WIDTH)).child(body).on_close(move |_, _, cx| {
                    let _ = close.update(cx, Self::close_panel);
                })
            });
            return;
        }
        window.open_sheet(cx, move |sheet, _, cx| {
            let body = view.update(cx, |this, cx| this.panel_body(cx)).unwrap_or_else(|_| div().into_any_element());
            let close = view.clone();
            sheet.size(px(WIDTH)).overlay(false).title(selectable("Events & logs")).child(body).on_close(
                move |_, _, cx| {
                    let _ = close.update(cx, Self::close_panel);
                },
            )
        });
    }

    /// The panel closed: its logs stop.
    fn close_panel(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.dashboard.as_mut().and_then(|d| d.panel.take()) {
            old.stop(cx);
        }
        cx.notify();
    }

    /// What the panel shows: the object, its problems (Argo CD's words for each), its events,
    /// its logs, and the way to its page.
    fn panel_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let Some(p) = self.dashboard.as_ref().and_then(|d| d.panel.as_ref()) else {
            return div().into_any_element();
        };
        let heading = |text: &str| {
            div()
                .pt_2()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(selectable(text.to_uppercase()))
        };
        let note = |text: String| div().text_sm().text_color(muted).child(selectable(text));
        let problems = v_flex().gap_1().children(p.problems.iter().map(|(status, tone, why)| {
            let color = tone.color(cx);
            v_flex()
                .gap_0p5()
                .child(
                    h_flex()
                        .gap_1()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color)
                        .child(
                            Icon::new(if *tone == Tone::Bad { Lucide::CircleX } else { Lucide::TriangleAlert })
                                .size_3p5(),
                        )
                        .child(selectable(status.clone())),
                )
                .children(why.clone().map(|w| div().text_xs().text_color(color).child(selectable(w))))
        }));
        let events = match &p.events {
            None => note("Reading its events…".into()).into_any_element(),
            Some(Err(e)) => note(format!("Its events couldn't be read: {e}")).into_any_element(),
            Some(Ok(list)) if list.is_empty() => note("No recent event.".into()).into_any_element(),
            Some(Ok(list)) => v_flex()
                .gap_0p5()
                .children(list.iter().map(|e| {
                    let warn = e.kind == "Warning";
                    h_flex()
                        .gap_2()
                        .items_start()
                        .py_0p5()
                        .border_t_1()
                        .border_color(theme.border.opacity(0.6))
                        .text_xs()
                        .child(
                            div()
                                .w(px(140.))
                                .flex_none()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if warn { theme.warning } else { theme.foreground })
                                .child(selectable(e.reason.clone())),
                        )
                        .child(div().flex_1().min_w_0().child(selectable(e.message.clone())))
                        .child(div().flex_none().text_color(muted).child(selectable(format!("×{}", e.count.max(1)))))
                        .child(div().w(px(60.)).flex_none().text_color(muted).child(selectable(e.age.clone())))
                }))
                .into_any_element(),
        };
        let logs = match &p.logs {
            None => note("Reading its pods…".into()).into_any_element(),
            Some(Err(e)) => note(e.clone()).into_any_element(),
            Some(Ok(logs)) => div().h(px(LOGS_H)).child(logs.clone()).into_any_element(),
        };
        let res = p.res.clone();
        let go = Button::new("argo-panel-go")
            .small()
            .ghost()
            .icon(Lucide::ArrowRight)
            .label(format!("Go to the {} page", res.name))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.close_sheet(cx);
                window.close_all_dialogs(cx);
                this.close_panel(cx);
                let k = this.dashboard.as_ref().and_then(|d| d.current().cloned());
                if let Some(k) = k {
                    this.open_deployed(&k, res.clone(), cx);
                }
            }));
        v_flex()
            .gap_2()
            .child(
                v_flex()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(selectable(format!("{} · {}", p.res.kind, p.res.namespace))),
                    )
                    .child(div().text_lg().font_weight(FontWeight::BOLD).child(selectable(p.res.name.clone()))),
            )
            .when(!p.problems.is_empty(), |v| v.child(problems))
            .child(heading("Events"))
            .child(events)
            .child(heading("Logs"))
            .child(logs)
            .child(h_flex().pt_2().child(go))
            .into_any_element()
    }
}
