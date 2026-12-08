//! The Sync popup of the environment page: the sync of its Application, over the page, in
//! place of the whole sync page. It says the revision Argo CD applies, the versions it
//! deploys, the changes (the Sync diff's words), the hooks that run, Prune in its own box
//! (off by default; on, it lists what it deletes and says it can't be undone), the advanced
//! options folded, how to undo it; then, fixed at the bottom, the word to type on a production
//! environment, `Cancel`, `Dry run` and the sync button. Once sent it gives way to the Sync
//! dialog, which follows the sync.
//!
//! It drives the page's sync (`super::super::sync`): the same read of the Application, the
//! same options and the same checks before it is sent (sync windows, write mode, the revision
//! pinned, prune never deleting more than was shown).

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::ArgoView;
use super::overview::change_row;
use crate::details::{Guard, guard_ok};
use crate::k8s::argo::components::{Change, Line};
use crate::k8s::argo::grouped_sync::{Checked, Options, Progress};
use crate::k8s::argo::{ops, prune, short_revision};
use crate::ui::selectable::selectable;

/// The popup's width.
const WIDTH: f32 = 760.;

/// What the popup keeps between frames.
pub(super) struct SyncPopup {
    /// The production environment's type (`prod`) to type before the sync goes; None on
    /// another environment.
    word: Option<String>,
    /// What it asks for: the word typed, or the wait set in Settings.
    guard: Option<Guard>,
    /// The advanced options unfolded.
    advanced: bool,
    /// A dry run sent: followed, then what it found (said in the foot).
    dry: Option<Dry>,
}

/// A dry run of the popup.
enum Dry {
    Running,
    /// Argo CD's answer: whether it went through, and the sentence the foot says.
    Done(bool, String),
}

/// The word to type on a production environment, every sync: always typed, whatever
/// Settings asks of other confirmations (a wait).
fn word_guard(word: &str, prompt: String, window: &mut Window, cx: &mut App) -> Guard {
    let input = cx.new(|cx| InputState::new(window, cx));
    Guard::Type { input, context: word.to_string(), prompt }
}

/// What the popup asks before a sync: on a production environment, its word typed; on
/// another, what Settings asks of a write to the Application's Argo CD (`source`) when it
/// is protected.
fn popup_guard(word: Option<&str>, source: Option<&str>, window: &mut Window, cx: &mut App) -> Option<Guard> {
    match word {
        Some(w) => Some(word_guard(w, format!("Type {w} to sync"), window, cx)),
        None => source.and_then(|s| Guard::protected(s, window, cx)),
    }
}

/// A sentence with some parts in bold (`true`, in `strong`): it wraps as one text.
fn rich(parts: &[(&str, bool)], strong: Hsla) -> StyledText {
    let mut text = String::new();
    let mut bold = Vec::new();
    for (part, b) in parts {
        let start = text.len();
        text.push_str(part);
        if *b {
            let style =
                HighlightStyle { font_weight: Some(FontWeight::SEMIBOLD), color: Some(strong), ..Default::default() };
            bold.push((start..text.len(), style));
        }
    }
    StyledText::new(text).with_highlights(bold)
}

/// `this resource` or `these 16 resources`.
fn these(n: usize) -> String {
    if n == 1 { "this resource".to_string() } else { format!("these {n} resources") }
}

/// What the dry run's result says: what Argo CD would apply and delete, or why it failed.
fn dry_text(p: &Progress) -> (bool, String) {
    if !p.succeeded {
        let why = p.message.clone().unwrap_or_else(|| p.phase.clone());
        return (false, format!("Dry run failed: {why}. Nothing was changed."));
    }
    // By the step's status: its result is its hook phase, which Argo CD gives every
    // resource. `PruneSkipped` neither deletes nor applies.
    let pruned = p.rows.iter().filter(|r| !r.hook && r.step.status == "Pruned").count();
    let applied = p.rows.iter().filter(|r| !r.hook && !r.step.status.starts_with("Prune")).count();
    let delete = if pruned == 0 {
        "delete nothing".to_string()
    } else {
        format!("delete {}", crate::plural::count(pruned, "resource"))
    };
    (
        true,
        format!(
            "Dry run done: Argo CD would apply {} and {delete}. Nothing was changed.",
            crate::plural::count(applied, "resource")
        ),
    )
}

/// A hook as the check names it (`PreSync Job shop/migrate`): its phase, and its kind and
/// name without the namespace.
fn hook_parts(hook: &str) -> (&str, String) {
    const PHASES: [&str; 6] = ["PreSync", "Sync", "PostSync", "SyncFail", "PreDelete", "PostDelete"];
    let (phase, rest) = match hook.split_once(' ') {
        Some((p, rest)) if PHASES.contains(&p) => (p, rest),
        _ => ("Hook", hook),
    };
    let name = match rest.split_once(' ') {
        Some((kind, path)) => format!("{kind} {}", path.rsplit('/').next().unwrap_or(path)),
        None => rest.to_string(),
    };
    (phase, name)
}

/// The hooks by phase, in the order Argo CD runs them.
fn hooks_by_phase(hooks: &[String]) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for h in hooks {
        let (phase, name) = hook_parts(h);
        match out.iter_mut().find(|(p, _)| p == phase) {
            Some((_, names)) => names.push(name),
            None => out.push((phase.to_string(), vec![name])),
        }
    }
    let rank = |p: &str| ["PreSync", "Sync", "PostSync", "SyncFail"].iter().position(|x| *x == p).unwrap_or(9);
    out.sort_by_key(|(p, _)| rank(p));
    out
}

impl ArgoView {
    /// Open the Sync popup for the Application shown, and read it. While its sync runs, the
    /// Sync dialog follows it instead.
    pub(super) fn open_sync_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(g) = self.sync.as_mut().filter(|g| g.running()) {
            if g.in_popup() {
                self.open_sync_dialog(window, cx);
            } else {
                // Another sync (of the Applications' list) runs: its page shows it.
                g.shown = true;
                cx.notify();
            }
            return;
        }
        let Some(k) = self.dashboard.as_ref().and_then(|d| d.current().cloned()) else { return };
        let Some(app) = self.find(&k).cloned() else { return };
        let versions = self.sync_versions();
        self.open_popup_sync(app, versions, cx);
        let word = self.sync.as_ref().and_then(|g| g.production_type().map(String::from));
        let source = self.sync.as_ref().and_then(|g| g.first_source().map(String::from));
        let guard = popup_guard(word.as_deref(), source.as_deref(), window, cx);
        if let Some(d) = &mut self.dashboard {
            d.sync_popup = Some(SyncPopup { word, guard, advanced: false, dry: None });
        }
        self.show_sync_popup(window, cx);
    }

    /// Open the popup's dialog over the page; it shows the popup's state at each frame.
    fn show_sync_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let parts = view.update(cx, |this, cx| this.sync_popup_parts(window, cx));
            let (title, body, foot) = parts
                .unwrap_or_else(|_| (div().into_any_element(), div().into_any_element(), div().into_any_element()));
            let close = view.clone();
            dialog.title(title).w(px(WIDTH)).child(body).footer(foot).on_close(move |_, _, cx| {
                let _ = close.update(cx, Self::close_sync_popup);
            })
        });
    }

    /// The popup closed: a sync not sent is dropped (a dry run's too).
    fn close_sync_popup(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dashboard {
            d.sync_popup = None;
        }
        if self.sync.as_ref().is_some_and(|g| g.in_popup() && !g.running()) {
            self.sync = None;
        }
        cx.notify();
    }

    fn update_sync_popup(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut SyncPopup)) {
        if let Some(p) = self.dashboard.as_mut().and_then(|d| d.sync_popup.as_mut()) {
            f(p);
        }
        cx.notify();
    }

    /// Tick or untick Prune: the word typed is asked again, for what it now deletes. Without
    /// a word, the guard of a protected Argo CD stays as it is.
    fn set_popup_prune(&mut self, on: bool, deleted: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.update_sync(cx, |g| g.set_opts(|o| o.prune = on));
        let Some(p) = self.dashboard.as_mut().and_then(|d| d.sync_popup.as_mut()) else { return };
        if let Some(w) = p.word.clone() {
            let prompt = if on {
                format!("Type {w} to sync and delete {}", these(deleted))
            } else {
                format!("Type {w} to sync")
            };
            p.guard = Some(word_guard(&w, prompt, window, cx));
        }
        cx.notify();
    }

    /// Send the sync (or its dry run) from the popup. A sync needs its word typed; once sent,
    /// the popup gives way to the Sync dialog, which follows it.
    fn popup_go(&mut self, dry_run: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.dashboard.as_ref().and_then(|d| d.sync_popup.as_ref()) else { return };
        if !dry_run && !guard_ok(p.guard.as_ref(), cx) {
            return;
        }
        if !self.send_popup_sync(dry_run, window, cx) {
            return;
        }
        if dry_run {
            self.update_sync_popup(cx, |p| p.dry = Some(Dry::Running));
            return;
        }
        window.close_dialog(cx);
        if let Some(d) = &mut self.dashboard {
            d.sync_popup = None;
        }
        self.open_sync_dialog(window, cx);
    }

    /// The popup's title, body and foot, as things are now. A dry run that ended is said in
    /// the foot, and the Application is read again for the real sync.
    fn sync_popup_parts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, AnyElement, AnyElement) {
        self.settle_dry_run(cx);
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let empty = || (div().into_any_element(), div().into_any_element(), div().into_any_element());
        let Some(d) = &self.dashboard else { return empty() };
        let Some(p) = &d.sync_popup else { return empty() };
        let Some(g) = &self.sync else { return empty() };
        let app = g.first_name().to_string();
        let title = h_flex()
            .gap_2()
            .items_center()
            .child(selectable(format!("Sync {}", d.title)))
            .when_some(p.word.clone(), |h, w| {
                h.child(
                    div()
                        .text_xs()
                        .px_2()
                        .rounded_full()
                        .border_1()
                        .border_color(theme.danger)
                        .text_color(theme.danger)
                        .child(selectable(w)),
                )
            })
            .into_any_element();
        let lines: Vec<Line> = match d.shown() {
            Some(Ok(c)) => c.components.clone(),
            _ => Vec::new(),
        };
        let opts = g.options();
        let note = |text: String| div().text_sm().text_color(muted).child(selectable(text));
        let checked = match g.first_check() {
            None => {
                return (
                    title,
                    note(format!("Reading {app}…")).into_any_element(),
                    self.popup_foot(None, &lines, window, cx),
                );
            }
            Some(Err(e)) => {
                return (
                    title,
                    note(format!("{app} couldn't be read: {e}")).into_any_element(),
                    self.popup_foot(None, &lines, window, cx),
                );
            }
            Some(Ok(c)) => c.clone(),
        };
        let body = self.popup_body(&app, &checked, opts, &lines, p.advanced, g.versions(), cx);
        let foot = self.popup_foot(Some(&checked), &lines, window, cx);
        (title, body, foot)
    }

    /// A dry run whose operation ended: say what it found, and get the real sync ready.
    fn settle_dry_run(&mut self, cx: &mut Context<Self>) {
        let running = self
            .dashboard
            .as_ref()
            .and_then(|d| d.sync_popup.as_ref())
            .is_some_and(|p| matches!(p.dry, Some(Dry::Running)));
        if !running {
            return;
        }
        let Some(g) = &self.sync else { return };
        let said = match g.first_progress() {
            Some(Ok(p)) if p.ended => dry_text(p),
            Some(Err(e)) => (false, format!("Dry run failed: {e}. Nothing was changed.")),
            _ => return,
        };
        if let Some(p) = self.dashboard.as_mut().and_then(|d| d.sync_popup.as_mut()) {
            p.dry = Some(Dry::Done(said.0, said.1));
        }
        let view = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = view.update(cx, Self::sync_after_dry_run);
        });
    }

    /// What the sync does, top to bottom: the revision, the versions, the changes, the
    /// hooks, Prune, the advanced options, and how to undo it.
    #[allow(clippy::too_many_arguments)]
    fn popup_body(
        &self,
        app: &str,
        c: &Checked,
        opts: Options,
        lines: &[Line],
        advanced: bool,
        versions: &[crate::k8s::argo::release::Change],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let section = |text: String, color: Hsla| {
            div()
                .pt_2()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(selectable(text.to_uppercase()))
        };
        let mono = theme.mono_font_family.clone();
        let mut body = v_flex().gap_1().text_sm();

        if let Some(why) = &c.refused {
            body = body.child(
                h_flex()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(theme.warning.opacity(0.1))
                    .text_color(theme.warning)
                    .child(Icon::new(Lucide::TriangleAlert).size_4())
                    .child(div().flex_1().min_w_0().child(selectable(format!("It can't sync now: {why}.")))),
            );
        }

        // The revision applied: pinned when it can be.
        let fg = theme.foreground;
        let head = match &c.revision {
            Some(rev) => {
                let rev = short_revision(rev);
                rich(
                    &[
                        ("Argo CD applies git ", false),
                        (rev.as_str(), true),
                        (" to ", false),
                        (app, true),
                        (
                            ", the revision compared here: if git moves on before the sync starts, nothing more comes in.",
                            false,
                        ),
                    ],
                    fg,
                )
            }
            None => rich(
                &[
                    ("Argo CD applies ", false),
                    (app, true),
                    (
                        "'s target revision as it is when the sync starts (with auto-sync on, or several sources, it \
                         can't be pinned): a commit pushed meanwhile comes in too.",
                        false,
                    ),
                ],
                fg,
            ),
        };
        let head = div().text_color(muted).child(head);
        body = body.child(head);

        // The versions deployed.
        let changed: Vec<_> = versions.iter().filter(|v| v.changed()).collect();
        let same: Vec<&str> = versions.iter().filter(|v| !v.changed()).map(|v| v.name.as_str()).collect();
        if !versions.is_empty() {
            body = body.child(section("Deploys".into(), muted)).child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .children(changed.iter().map(|v| {
                        h_flex()
                            .gap_1()
                            .child(div().text_color(muted).child(selectable(v.name.clone())))
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_color(muted)
                                    .child(selectable(v.before.clone().unwrap_or_else(|| "none".into()))),
                            )
                            .child(selectable("→"))
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .font_weight(FontWeight::BOLD)
                                    .child(selectable(v.after.clone().unwrap_or_else(|| "none".into()))),
                            )
                    }))
                    .when(changed.is_empty(), |h| {
                        h.child(div().text_color(muted).child(selectable("No version changes.")))
                    })
                    .when(!same.is_empty(), |h| {
                        h.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(selectable(format!("{}: unchanged", same.join(", ")))),
                        )
                    }),
            );
        }

        // The changes, in the Sync diff's words.
        let update: Vec<&Line> = lines.iter().filter(|l| matches!(l.change, Change::Image | Change::Changed)).collect();
        let create: Vec<&Line> = lines.iter().filter(|l| l.change == Change::Added).collect();
        let delete: Vec<&Line> = lines.iter().filter(|l| l.change == Change::Removed).collect();
        for (sign, name, color, rows) in
            [("~", "To update", theme.warning, &update), ("+", "To create", theme.success, &create)]
        {
            if rows.is_empty() {
                continue;
            }
            body = body
                .child(section(format!("{sign} {name} {}", rows.len()), color))
                .child(v_flex().gap_0p5().children(rows.iter().map(|l| change_row(l, cx))));
        }
        if lines.is_empty() && !c.out_of_sync.is_empty() {
            let names: Vec<String> = c.out_of_sync.iter().map(crate::k8s::argo::diagnosis::Res::label).collect();
            body = body
                .child(section(format!("~ Out of sync {}", names.len()), theme.warning))
                .child(div().text_xs().child(selectable(names.join(", "))));
        }

        // The hooks.
        let n_hooks = c.hooks.len();
        if n_hooks > 0 {
            let (word, color) = if opts.hooks { ("Hooks that run", muted) } else { ("Hooks skipped", theme.warning) };
            body = body
                .child(section(format!("{word} · {n_hooks}"), color))
                .child(v_flex().gap_0p5().children(hooks_by_phase(&c.hooks).into_iter().map(|(phase, names)| {
                    h_flex()
                        .gap_2()
                        .items_start()
                        .child(
                            div()
                                .flex_none()
                                .w(px(72.))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(selectable(phase)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_family(mono.clone())
                                .when(!opts.hooks, |d| d.line_through().text_color(muted))
                                .child(selectable(names.join(", "))),
                        )
                })))
                .child(div().text_xs().text_color(if opts.hooks { muted } else { theme.warning }).child(selectable(if opts.hooks {
                    "Read from the last sync: a hook that has never run may be missing."
                } else {
                    "Without hooks, none of these runs: a migration or a secret refresh is skipped (Advanced options)."
                })));
        }

        // Prune, in its own box, off by default.
        if !c.pruned.is_empty() {
            let verdict = prune::verdict(&c.pruned);
            let losses: Vec<(String, String)> = match &verdict {
                prune::Verdict::DataLost { losses, .. } => losses.clone(),
                _ => Vec::new(),
            };
            let components = if delete.is_empty() { c.pruned.len() } else { delete.len() };
            let n = c.pruned.len();
            let violet = theme.magenta;
            let tag = |text: String| {
                div()
                    .text_xs()
                    .px_1p5()
                    .rounded_sm()
                    .border_1()
                    .border_color(violet)
                    .text_color(violet)
                    .child(selectable(text))
            };
            let names: Vec<String> = if delete.is_empty() {
                c.pruned.iter().map(crate::k8s::argo::diagnosis::Res::label).collect()
            } else {
                delete.iter().map(|l| l.name.clone()).collect()
            };
            let joined = names.join(", ");
            let off = div().text_xs().text_color(muted).child(rich(
                &[
                    ("Off: ", false),
                    (joined.as_str(), true),
                    (" stay in the cluster, and the environment stays OutOfSync.", false),
                ],
                fg,
            ));
            let on = v_flex()
                .gap_1()
                .children(if delete.is_empty() {
                    c.pruned
                        .iter()
                        .map(|r| {
                            h_flex()
                                .gap_2()
                                .text_xs()
                                .child(div().text_color(theme.danger).child(selectable("−")))
                                .child(selectable(r.label()))
                                .into_any_element()
                        })
                        .collect::<Vec<_>>()
                } else {
                    delete
                        .iter()
                        .map(|l| {
                            let lost = losses.iter().find(|(name, _)| *name == l.name).map(|(_, what)| what.clone());
                            h_flex()
                                .gap_2()
                                .items_center()
                                .flex_wrap()
                                .child(div().text_color(theme.danger).child(selectable("−")))
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable(l.name.clone())))
                                .child(div().text_xs().text_color(muted).child(selectable(l.detail.clone())))
                                .children(lost.map(tag))
                                .into_any_element()
                        })
                        .collect::<Vec<_>>()
                })
                .child(
                    h_flex()
                        .gap_2()
                        .items_start()
                        .mt_1()
                        .p_2()
                        .rounded_md()
                        .bg(theme.danger.opacity(0.08))
                        .text_xs()
                        .child(Icon::new(Lucide::TriangleAlert).size_4().text_color(theme.danger))
                        .child(div().flex_1().min_w_0().child(selectable(
                            "Can't be undone. A rollback doesn't bring back a deleted volume or database. If git \
                             changes before the sync starts and Prune would delete more, the sync is refused.",
                        ))),
                );
            body = body.child(
                v_flex()
                    .mt_2()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_l_4()
                    .border_color(violet.opacity(0.6))
                    .when(opts.prune, |v| v.bg(violet.opacity(0.05)))
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .items_center()
                            .child(Checkbox::new("argo-popup-prune").label("Prune").checked(opts.prune).on_click(
                                cx.listener(move |this, v: &bool, window, cx| {
                                    this.set_popup_prune(*v, n, window, cx);
                                }),
                            ))
                            .child(div().text_sm().child(selectable("also delete what is no longer in git")))
                            .child(div().text_xs().text_color(muted).child(selectable("·")))
                            .child(
                                h_flex()
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(theme.danger)
                                            .child(selectable(format!("− To delete {components}"))),
                                    )
                                    .child(
                                        div()
                                            .text_color(muted)
                                            .child(selectable(format!(": {}", crate::plural::count(n, "resource")))),
                                    ),
                            )
                            .when(!losses.is_empty(), |h| {
                                h.child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(violet)
                                        .child(selectable("with data")),
                                )
                            }),
                    )
                    .child(if opts.prune { on.into_any_element() } else { off.into_any_element() }),
            );
        }

        // The advanced options, folded.
        let changed_opts = !opts.hooks || opts.force || opts.server_side || opts.replace;
        let own = |option: &str| c.sync_options.iter().any(|o| o == option);
        let (server_side_on, replace_on) = (own(ops::SERVER_SIDE), own(ops::REPLACE));
        body = body.child(
            h_flex()
                .pt_2()
                .child(
                    Button::new("argo-popup-advanced")
                        .small()
                        .ghost()
                        .icon(if advanced { Lucide::ChevronDown } else { Lucide::ChevronRight })
                        .label("Advanced options")
                        .on_click(
                            cx.listener(|this, _, _, cx| this.update_sync_popup(cx, |p| p.advanced = !p.advanced)),
                        ),
                )
                .when(changed_opts, |h| {
                    h.child(
                        div()
                            .text_xs()
                            .px_1p5()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.warning)
                            .text_color(theme.warning)
                            .child(selectable("changed")),
                    )
                }),
        );
        if advanced {
            let set = |f: fn(&mut Options, bool)| {
                cx.listener(move |this, v: &bool, _, cx| {
                    let v = *v;
                    this.update_sync(cx, |g| g.set_opts(|o| f(o, v)));
                })
            };
            let pick_hooks = |on: bool| {
                cx.listener(move |this, v: &bool, _, cx| {
                    if *v {
                        this.update_sync(cx, |g| g.set_opts(|o| o.hooks = on));
                    }
                })
            };
            let hooks = |id: &'static str, on: bool, label: &'static str, more: &'static str| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(Radio::new(id).checked(opts.hooks == on).on_click(pick_hooks(on)))
                    .child(
                        div()
                            .flex_1()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable(label)))
                            .child(div().text_xs().text_color(muted).child(selectable(more))),
                    )
            };
            let suffix = |name: &str, on: bool| if on { format!("{name} (on in its spec)") } else { name.to_string() };
            body = body.child(
                v_flex()
                    .gap_2()
                    .pl_6()
                    .child(hooks(
                        "argo-popup-hooks",
                        true,
                        "Full, with hooks",
                        "Argo CD's own Sync: the whole Application, and its PreSync, Sync and PostSync hooks run (a \
                         migration, a secret refresh…).",
                    ))
                    .child(hooks(
                        "argo-popup-no-hooks",
                        false,
                        "Out of sync only, without hooks",
                        "Only the resources out of sync, with the apply strategy; no hook runs.",
                    ))
                    .when(!opts.hooks, |v| {
                        v.child(
                            h_flex()
                                .gap_1()
                                .text_xs()
                                .text_color(theme.warning)
                                .child(Icon::new(Lucide::TriangleAlert).size_3p5())
                                .child(selectable("No hook runs: a migration or a secret refresh is skipped.")),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_4()
                            .flex_wrap()
                            .child(
                                Checkbox::new("argo-popup-force")
                                    .label("Force")
                                    .checked(opts.force)
                                    .on_click(set(|o, v| o.force = v)),
                            )
                            .child(
                                Checkbox::new("argo-popup-server-side")
                                    .label(suffix("Server-side apply", server_side_on))
                                    .checked(opts.server_side || server_side_on)
                                    .disabled(server_side_on)
                                    .on_click(set(|o, v| o.server_side = v)),
                            )
                            .child(
                                Checkbox::new("argo-popup-replace")
                                    .label(suffix("Replace", replace_on))
                                    .checked(opts.replace || replace_on)
                                    .disabled(replace_on)
                                    .on_click(set(|o, v| o.replace = v)),
                            ),
                    )
                    .child(div().text_xs().text_color(muted).child(selectable(
                        "Force deletes and creates again what can't be patched; Replace uses kubectl replace instead \
                         of apply; server-side apply lets the API server merge.",
                    ))),
            );
        }

        // How to undo it.
        let back: Vec<String> =
            changed.iter().filter_map(|v| v.before.as_ref().map(|b| format!("{} {b}", v.name))).collect();
        let undo = if back.is_empty() {
            "Roll back to this deployment afterwards (Roll back… → Other deployments) puts it back.".to_string()
        } else {
            format!("Roll back to the previous release puts {} back.", back.join(", "))
        };
        body = body.child(
            h_flex()
                .gap_2()
                .items_start()
                .mt_2()
                .p_2()
                .rounded_md()
                .bg(theme.muted.opacity(0.5))
                .text_xs()
                .child(Icon::new(Lucide::Undo2).size_4().text_color(muted))
                .child(
                    h_flex()
                        .flex_1()
                        .flex_wrap()
                        .gap_1()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("Undo:")))
                        .child(selectable(undo))
                        .when(opts.prune && !c.pruned.is_empty(), |h| h.child(selectable("Not what Prune deleted."))),
                ),
        );
        body.into_any_element()
    }

    /// The fixed foot: the dry run's result, the word to type, `Cancel`, `Dry run` and the
    /// sync button (red, `Sync and delete N resources`, with Prune ticked).
    fn popup_foot(
        &self,
        c: Option<&Checked>,
        lines: &[Line],
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let Some(p) = self.dashboard.as_ref().and_then(|d| d.sync_popup.as_ref()) else {
            return div().into_any_element();
        };
        let Some(g) = &self.sync else { return div().into_any_element() };
        let opts = g.options();
        let deleting = opts.prune && c.is_some_and(|c| !c.pruned.is_empty());
        let n_deleted = c.map_or(0, |c| c.pruned.len());
        let changes = lines.iter().filter(|l| l.change != Change::Removed).count();
        let changes = if changes == 0 { c.map_or(0, |c| c.out_of_sync.len()) } else { changes };
        let dry_running = matches!(p.dry, Some(Dry::Running)) || (g.sent() && g.options().dry_run);
        let can = c.is_some_and(|c| c.refused.is_none()) && !g.sent() && !dry_running;
        let typed = guard_ok(p.guard.as_ref(), cx);
        let dry_line = match &p.dry {
            None => None,
            Some(Dry::Running) => Some((true, "Dry run sent: Argo CD works out what it would do…".to_string())),
            Some(Dry::Done(ok, text)) => Some((*ok, text.clone())),
        };
        let guard = p.guard.as_ref().map(|guard| match guard {
            Guard::Type { input, .. } if p.word.is_some() => {
                let word = p.word.clone().unwrap_or_default();
                let what =
                    if deleting { format!("to sync and delete {}", these(n_deleted)) } else { "to sync".to_string() };
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .text_sm()
                    .when(deleting, |h| h.text_color(theme.danger))
                    .child(selectable("Type"))
                    .child(div().font_weight(FontWeight::BOLD).child(selectable(word)))
                    .child(selectable(what))
                    .child(div().w(px(160.)).child(Input::new(input).small()))
                    .into_any_element()
            }
            // A protected Argo CD's name, or a wait.
            _ => guard.render(cx),
        });
        let go = if deleting {
            Button::new("argo-popup-go")
                .danger()
                .icon(Lucide::Trash)
                .label(format!("Sync and delete {}", crate::plural::count(n_deleted, "resource")))
        } else {
            Button::new("argo-popup-go").primary().icon(Lucide::GitBranch).label(if changes == 0 {
                "Sync again".to_string()
            } else {
                format!("Sync {}", crate::plural::count(changes, "change"))
            })
        };
        v_flex()
            .w_full()
            .gap_2()
            .children(dry_line.map(|(ok, text)| {
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .text_color(if ok { theme.foreground } else { theme.danger })
                    .child(
                        Icon::new(if ok { Lucide::CircleCheck } else { Lucide::CircleX }).size_4().text_color(if ok {
                            theme.success
                        } else {
                            theme.danger
                        }),
                    )
                    .child(div().flex_1().child(selectable(text)))
            }))
            .children(guard)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(muted)
                            .when(c.is_none(), |d| d.child(selectable("Reading…"))),
                    )
                    .child(
                        Button::new("argo-popup-cancel")
                            .outline()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("argo-popup-dry")
                            .outline()
                            .label("Dry run")
                            .loading(dry_running)
                            .disabled(!can)
                            .on_click(cx.listener(|this, _, window, cx| this.popup_go(true, window, cx))),
                    )
                    .child(
                        go.disabled(!can || !typed)
                            .on_click(cx.listener(|this, _, window, cx| this.popup_go(false, window, cx))),
                    ),
            )
            .into_any_element()
    }
}

/// The developer tools' example of the popup (`RECOUVRANCE_ACT=page:argo,argo-example-sync-popup:`
/// `plain`, `prune`, `advanced` or `dry`): the example's production Application, checked as
/// its read says. Nothing is read or sent.
#[cfg(feature = "dev")]
impl ArgoView {
    pub fn demo_sync_popup(&mut self, how: &str, window: &mut Window, cx: &mut Context<Self>) {
        use crate::k8s::argo::dashboard::example;
        use crate::k8s::argo::grouped_sync;
        use crate::k8s::argo::windows::NextSync;

        self.demo_dashboard(cx);
        let now = jiff::Timestamp::now();
        let read = example::read(example::ENVIRONMENTS[1], now);
        let mut checked = grouped_sync::check(&read.app, &NextSync::NoWindow, now);
        checked.hooks = vec![
            "PreSync Job shop/db-migrate".into(),
            "PreSync Job shop/refresh-secrets".into(),
            "PostSync Job shop/smoke-test".into(),
        ];
        let versions = self.sync_versions();
        self.demo_popup_sync(checked, versions, cx);
        if how.contains("prune") {
            self.update_sync(cx, |g| g.set_opts(|o| o.prune = true));
        }
        if how.contains("advanced") {
            self.update_sync(cx, |g| g.set_opts(|o| o.hooks = false));
        }
        let word = self.sync.as_ref().and_then(|g| g.production_type().map(String::from));
        let source = self.sync.as_ref().and_then(|g| g.first_source().map(String::from));
        let guard = popup_guard(word.as_deref(), source.as_deref(), window, cx);
        let dry = how.contains("dry").then(|| {
            Dry::Done(
                true,
                "Dry run done: Argo CD would apply 5 resources and delete nothing. Nothing was changed.".into(),
            )
        });
        if let Some(d) = &mut self.dashboard {
            d.sync_popup = Some(SyncPopup { word, guard, advanced: how.contains("advanced"), dry });
        }
        self.show_sync_popup(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{dry_text, hook_parts, hooks_by_phase};
    use crate::k8s::argo::dashboard::SyncRow;
    use crate::k8s::argo::grouped_sync::Progress;
    use crate::k8s::argo::journal::Step;

    fn row(status: &str, hook: bool) -> SyncRow {
        // Argo CD gives every step a phase, resources included.
        let step = Step {
            kind: "ConfigMap".into(),
            namespace: "shop".into(),
            name: status.to_lowercase(),
            status: status.into(),
            hook_phase: "Succeeded".into(),
            ..Default::default()
        };
        SyncRow { step, wave: 0, health: None, hook }
    }

    #[test]
    fn a_dry_run_counts_the_pruned_by_their_status_not_their_phase() {
        let p = Progress {
            ended: true,
            succeeded: true,
            rows: vec![row("Synced", false), row("Synced", false), row("Pruned", false), row("PruneSkipped", false)],
            ..Default::default()
        };
        let (ok, text) = dry_text(&p);
        assert!(ok);
        assert_eq!(text, "Dry run done: Argo CD would apply 2 resources and delete 1 resource. Nothing was changed.");
    }

    #[test]
    fn hooks_are_grouped_by_phase_in_the_order_they_run() {
        assert_eq!(hook_parts("PreSync Job shop/db-migrate"), ("PreSync", "Job db-migrate".to_string()));
        assert_eq!(hook_parts("Job shop/odd"), ("Hook", "Job odd".to_string()));
        let hooks = ["PostSync Job a/check", "PreSync Job a/migrate", "PreSync Job a/secrets"].map(String::from);
        assert_eq!(
            hooks_by_phase(&hooks),
            vec![
                ("PreSync".to_string(), vec!["Job migrate".to_string(), "Job secrets".to_string()]),
                ("PostSync".to_string(), vec!["Job check".to_string()]),
            ]
        );
    }
}
