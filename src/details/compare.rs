//! Compare tab: the same object in another cluster, or another object here.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{DetailPanel, error_box};
use crate::history::DiffLine;
use crate::k8s;
use crate::k8s::ObjectRef;
use crate::ui::selectable::selectable;

impl DetailPanel {
    /// Compare with the same object in another cluster.
    pub fn compare_with_cluster(&mut self, context: String, cx: &mut Context<Self>) {
        let Some((_, client)) = self.clusters.iter().find(|(c, _)| *c == context).cloned() else { return };
        self.compare.target_ctx = Some(context);
        self.compare.target_name = None;
        self.compare.other = None;
        let obj = self.obj.clone();
        self.fetch_other(client, obj, cx);
    }

    /// Compare with another object of the same kind (same namespace).
    pub(super) fn compare_with_object(&mut self, name: String, cx: &mut Context<Self>) {
        self.compare.target_ctx = None;
        self.compare.target_name = Some(name.clone());
        self.compare.other = None;
        let obj = ObjectRef { name, uid: String::new(), ..self.obj.clone() };
        let client = self.client.clone();
        self.fetch_other(client, obj, cx);
    }

    /// Read the object compared with; a newer pick replaces the read running.
    fn fetch_other(&mut self, client: kube::Client, obj: ObjectRef, cx: &mut Context<Self>) {
        let read = async move { k8s::get_object(client, obj).await.map_err(|e| k8s::short_error(&e)) };
        self.compare.fetch.spawn(cx, read, |this, r, cx| {
            this.compare.other = Some(r);
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn load_compare_candidates(&mut self, cx: &mut Context<Self>) {
        // Listed once per page, even when nothing else of this kind is here.
        if self.compare.candidates_loaded {
            return;
        }
        self.compare.candidates_loaded = true;
        let (client, ar, ns, me) =
            (self.client.clone(), self.obj.kind.ar.clone(), self.obj.namespace.clone(), self.obj.name.clone());
        self.compare._candidates = Some(cx.spawn(async move |this, cx| {
            let result = k8s::list_names(client, ar, ns).await.map(|names| {
                let mut list: Vec<String> =
                    names.into_iter().map(|(_, name)| name).filter(|name| *name != me).collect();
                list.sort();
                list.truncate(200);
                list
            });
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(list) => this.compare.candidates = list,
                    Err(e) => this.compare.candidates_error = Some(k8s::short_error(&e)),
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn render_compare(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.load_compare_candidates(cx);
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let others: Vec<String> = self.clusters.iter().map(|(c, _)| c.clone()).filter(|c| *c != self.context).collect();
        let pick_bar = v_flex()
            .gap_2()
            .when(!others.is_empty(), |d| {
                d.child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .child(div().text_xs().text_color(muted).child(selectable("Same object in")))
                        .children(others.iter().enumerate().map(|(i, c)| {
                            let ctx = c.clone();
                            Button::new(("cmp-ctx", i))
                                .xsmall()
                                .label(c.clone())
                                .when(self.compare.target_ctx.as_deref() == Some(c), ButtonVariants::primary)
                                .when(self.compare.target_ctx.as_deref() != Some(c), Button::outline)
                                .on_click(cx.listener(move |this, _, _, cx| this.compare_with_cluster(ctx.clone(), cx)))
                        })),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(selectable(format!("Another {} here", self.obj.kind.ar.kind))),
                    )
                    .children(self.compare.candidates.iter().take(40).enumerate().map(|(i, n)| {
                        let name = n.clone();
                        Button::new(("cmp-obj", i))
                            .xsmall()
                            .label(n.clone())
                            .when(self.compare.target_name.as_deref() == Some(n), ButtonVariants::primary)
                            .when(self.compare.target_name.as_deref() != Some(n), ButtonVariants::ghost)
                            .on_click(cx.listener(move |this, _, _, cx| this.compare_with_object(name.clone(), cx)))
                    }))
                    .when_some(self.compare.candidates_error.clone(), |d, e| {
                        d.child(div().text_xs().text_color(theme.danger).child(selectable(e)))
                    }),
            );
        let body: AnyElement = match (&self.object, &self.compare.other) {
            (_, None) if self.compare.target_ctx.is_none() && self.compare.target_name.is_none() => {
                div().text_sm().text_color(muted).child(selectable("Pick what to compare with.")).into_any_element()
            }
            (_, None) => div().text_sm().text_color(muted).child(selectable("Loading…")).into_any_element(),
            (_, Some(Err(e))) => error_box(e.clone().into(), cx).into_any_element(),
            (None, _) => div().into_any_element(),
            (Some(mine), Some(Ok(theirs))) => {
                let mask = self.obj.kind.is("", "Secret") && !self.reveal_secrets;
                let (a, b) = (comparable_yaml(theirs, mask), comparable_yaml(mine, mask));
                let left = self.compare.target_ctx.clone().or(self.compare.target_name.clone()).unwrap_or_default();
                let lines = crate::history::diff_lines(&a, &b);
                v_flex()
                    .gap_1()
                    .child(div().text_sm().child(selectable(format!("− {left}    + {} (this)", self.context))))
                    .child(div().text_xs().text_color(muted).child(selectable(if mask {
                        "Ignoring uid, resourceVersion, timestamps, managedFields and status. \
                                 Secret values are masked: reveal them to compare values."
                    } else {
                        "Ignoring uid, resourceVersion, timestamps, managedFields and status."
                    })))
                    .child(if lines.is_empty() {
                        div().text_sm().text_color(theme.success).child(selectable("Identical.")).into_any_element()
                    } else {
                        diff_block(&lines, cx)
                    })
                    .into_any_element()
            }
        };
        v_flex()
            .id("compare")
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .gap_3()
            .child(pick_bar)
            .child(body)
            .into_any_element()
    }
}

/// YAML without fields that always differ between two copies of an object.
/// `mask` hides Secret values (still showing which keys differ, by a changed mark).
pub(super) fn comparable_yaml(v: &serde_json::Value, mask: bool) -> String {
    let mut v = v.clone();
    if mask {
        for field in ["data", "stringData"] {
            if let Some(data) = v.get_mut(field).and_then(|d| d.as_object_mut()) {
                for val in data.values_mut() {
                    *val = serde_json::Value::String("••••••".into());
                }
            }
        }
    }
    if let Some(m) = v.get_mut("metadata").and_then(|m| m.as_object_mut()) {
        for k in [
            "uid",
            "resourceVersion",
            "creationTimestamp",
            "generation",
            "managedFields",
            "selfLink",
            "ownerReferences",
        ] {
            m.remove(k);
        }
        // Holds a full copy of the object (Secret values included) and differs anyway.
        if let Some(a) = m.get_mut("annotations").and_then(|a| a.as_object_mut()) {
            a.remove("kubectl.kubernetes.io/last-applied-configuration");
            a.remove("deployment.kubernetes.io/revision");
        }
        // No annotations (or none left) reads the same as an empty map.
        for k in ["annotations", "labels"] {
            if m.get(k).and_then(serde_json::Value::as_object).is_some_and(serde_json::Map::is_empty) {
                m.remove(k);
            }
        }
    }
    if let Some(o) = v.as_object_mut() {
        o.remove("status");
    }
    crate::history::drop_nulls(&mut v);
    // Keys sorted: the two copies' keys can come in another order.
    crate::history::diff_text(&v)
}

/// What a write will change: each object with the fields that change and its diff, or why
/// there is no preview. The approval banner shows an agent's, a confirmation the window's.
pub(crate) fn preview_block(p: &crate::mcp::Preview, cx: &App) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .gap_1()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("What will change")))
        .when_some(p.note.clone(), |d, note| d.child(div().text_color(theme.muted_foreground).child(selectable(note))))
        .children(p.sections.iter().map(|s| {
            v_flex()
                .gap_0p5()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable(s.title.clone())))
                .children(s.lines.iter().map(|line| div().pl_2().child(selectable(line.clone()))))
                .when_some(s.note.clone(), |d, note| {
                    d.child(div().pl_2().text_color(theme.danger).child(selectable(note)))
                })
                .when(!s.diff.is_empty(), |d| d.child(diff_block(&s.diff, cx)))
        }))
        .into_any_element()
}

/// [`preview_block`] in a confirmation: scrolled past `max_h`, in the code font like the
/// approval banner's.
pub(crate) fn preview_scroll(id: &'static str, p: &crate::mcp::Preview, cx: &App) -> AnyElement {
    v_flex()
        .id(id)
        .max_h(px(320.))
        .overflow_y_scroll()
        .overflow_x_hidden()
        .font_family(cx.theme().mono_font_family.clone())
        .text_xs()
        .child(preview_block(p, cx))
        .into_any_element()
}

/// A diff as the Compare and History tabs show it: removed lines in red, added ones in
/// green, a mark where unchanged lines are left out.
pub(crate) fn diff_block(lines: &[DiffLine], cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    v_flex()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .py_1()
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .children(lines.iter().map(|line| {
            let (sign, bg, fg, text) = match line {
                DiffLine::Gap => return div().text_color(muted).child(selectable("⋯")).into_any_element(),
                DiffLine::Removed(t) => ("-", Some(theme.danger.opacity(0.12)), theme.danger, t),
                DiffLine::Added(t) => ("+", Some(theme.success.opacity(0.12)), theme.success, t),
                DiffLine::Same(t) => (" ", None, muted, t),
            };
            h_flex()
                .px_2()
                .when_some(bg, Styled::bg)
                .text_color(fg)
                .child(div().w(px(16.)).child(selectable(sign)))
                .child(div().whitespace_nowrap().child(selectable(text.clone())))
                .into_any_element()
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::{Value, json};

    use crate::json::reordered;

    fn json_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            (0..5i64).prop_map(|n| json!(n)),
            "[ab]{0,2}".prop_map(Value::String),
        ];
        leaf.prop_recursive(4, 32, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                prop::collection::btree_map("[a-z]{1,3}", inner, 0..6)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    /// An object with the fields Compare strips or keeps, each set or not.
    fn object() -> impl Strategy<Value = Value> {
        let map = || prop::collection::btree_map("[a-z./-]{1,8}", "[a-z0-9]{0,3}", 0..4);
        (
            prop::option::of(map()),
            prop::option::of(map()),
            "[a-z]{1,5}",
            json_value(),
            json_value(),
            any::<bool>(),
        )
            .prop_map(|(labels, annotations, name, spec, status, revision)| {
                let mut metadata = json!({"name": name, "namespace": "kube-system", "uid": "u", "resourceVersion": "1"});
                if let Some(l) = labels {
                    metadata["labels"] = json!(l);
                }
                if let Some(mut a) = annotations {
                    if revision {
                        a.insert("deployment.kubernetes.io/revision".into(), "3".into());
                    }
                    metadata["annotations"] = json!(a);
                }
                json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": metadata, "spec": spec, "status": status})
            })
    }

    proptest! {
        /// The same object with its keys in another order compares as identical (#750).
        #[test]
        fn key_order_is_no_change(v in object(), seed in any::<u64>(), mask in any::<bool>()) {
            let (a, b) = (super::comparable_yaml(&v, mask), super::comparable_yaml(&reordered(&v, seed), mask));
            prop_assert!(crate::history::diff_lines(&a, &b).is_empty(), "\n{a}\n---\n{b}");
        }
    }

    /// Annotations left empty once the ignored ones are taken out read as none.
    #[test]
    fn no_annotations_left_is_none() {
        let with = json!({"metadata": {"name": "a", "annotations": {"deployment.kubernetes.io/revision": "2"}}});
        let without = json!({"metadata": {"name": "a"}});
        assert_eq!(super::comparable_yaml(&with, false), super::comparable_yaml(&without, false));
        assert!(!super::comparable_yaml(&with, false).contains("annotations"));
    }

    #[test]
    fn comparable_yaml_masks_secrets() {
        let secret = json!({
            "kind": "Secret",
            "metadata": {"name": "s", "annotations": {
                "kubectl.kubernetes.io/last-applied-configuration": "{\"data\":{\"config\":\"ZXhhbXBsZQ==\"}}"
            }},
            "data": {"config": "ZXhhbXBsZQ=="},
            "stringData": {"note": "plain"},
        });
        let masked = super::comparable_yaml(&secret, true);
        assert!(!masked.contains("ZXhhbXBsZQ") && !masked.contains("plain"), "{masked}");
        assert!(masked.contains("config:") && masked.contains("note:"));
        let shown = super::comparable_yaml(&secret, false);
        assert!(shown.contains("ZXhhbXBsZQ==") && !shown.contains("last-applied"));
    }
}
