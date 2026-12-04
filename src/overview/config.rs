//! Configuration and storage: Secrets (certificates), ConfigMaps, PVCs, namespaces, CRDs.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::{Ctx, age_of, arr, clipped_list, field, heading, mono, row, s, state_color};
use crate::k8s;
use crate::ui::selectable::{dragged, selectable};

/// Certificates are public, so they are decoded even while values are masked.
pub(super) fn certificates(data: &serde_json::Map<String, Value>, base64: bool, cx: &App) -> Option<Div> {
    use base64::Engine as _;
    let mut certs = Vec::new();
    for (k, v) in data {
        let Some(text) = v.as_str() else { continue };
        let bytes = if base64 {
            base64::engine::general_purpose::STANDARD.decode(text).unwrap_or_default()
        } else {
            text.as_bytes().to_vec()
        };
        if !bytes.windows(27).any(|w| w == b"-----BEGIN CERTIFICATE-----") {
            continue;
        }
        certs.extend(crate::certs::parse_pem(&bytes).into_iter().map(|c| (k.clone(), c)));
    }
    if certs.is_empty() {
        return None;
    }
    let theme = cx.theme();
    let now = jiff::Timestamp::now();
    Some(v_flex().child(heading(&format!("Certificates ({})", certs.len()))).children(certs.into_iter().map(
        |(key, c)| {
            let date = |t: Option<jiff::Timestamp>| {
                t.map_or_else(|| "-".into(), |t| t.strftime("%Y-%m-%d %H:%M UTC").to_string())
            };
            let (state, color) = match c.not_after.map(|t| crate::certs::days_left(t, now)) {
                _ if c.not_yet_valid(now) => (format!("not valid until {}", date(c.not_before)), theme.danger),
                Some(d) if d < 0 => (expired(c.not_after, now), theme.danger),
                Some(d) if d < 14 => (format!("expires in {}", crate::certs::days_text(d)), theme.danger),
                Some(d) if d < 30 => (format!("expires in {}", crate::certs::days_text(d)), theme.warning),
                Some(d) => (format!("valid, {} left", crate::certs::days_text(d)), theme.success),
                None => ("unknown validity".into(), theme.muted_foreground),
            };
            v_flex()
                .p_3()
                .mb_2()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .gap_2()
                        .child(Icon::new(Lucide::ShieldCheck).text_color(color))
                        .child(div().font_weight(FontWeight::MEDIUM).child(selectable(c.subject.clone())))
                        .when(c.is_ca, |d| {
                            d.child(div().text_xs().px_1().rounded_sm().bg(theme.secondary).child(selectable("CA")))
                        })
                        .child(div().flex_1())
                        .child(div().text_sm().text_color(color).child(selectable(state)))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(selectable(key))),
                )
                .child(
                    row()
                        .child(field("Issuer", c.issuer.clone(), cx))
                        .child(field("Not before", date(c.not_before), cx))
                        .child(field("Not after", date(c.not_after), cx))
                        .when(!c.sans.is_empty(), |r| r.child(field("Names", clipped_list(c.sans.clone(), 8, cx), cx))),
                )
        },
    )))
}

/// "expired 2 days ago", from the whole days since it passed.
fn expired(not_after: Option<jiff::Timestamp>, now: jiff::Timestamp) -> String {
    not_after.map_or_else(|| "expired".into(), |t| format!("expired {}", crate::certs::ago_text(t, now)))
}

/// A Secret's type and certificates; its keys are items of the page's list (`secret_entry`).
pub(super) fn secret(ctx: &Ctx, cx: &App) -> Div {
    let obj = ctx.obj;
    let data = obj.get("data").and_then(Value::as_object).cloned().unwrap_or_default();
    let muted = cx.theme().muted_foreground;
    v_flex()
        .child(row().pt_4().child(field("Type", s(obj, "/type").unwrap_or("Opaque").to_string(), cx)))
        .children(external_secret_source(ctx, cx))
        .children(certificates(&data, true, cx))
        .child(heading(&format!("Data ({})", crate::plural::count(data.len(), "key"))))
        .child(div().pb_1().text_xs().text_color(muted).child(selectable("Click a value to show or hide it.")))
}

/// "From `ExternalSecret`": the `ExternalSecret` that writes this Secret, its store, how often it
/// syncs and whether the last sync worked. Nothing for a Secret no `ExternalSecret` owns.
fn external_secret_source(ctx: &Ctx, cx: &App) -> Option<Div> {
    let es = ctx.related.external_secret.as_ref()?;
    let name = s(es, "/metadata/name")?;
    let link = ctx.link(name.to_string(), &crate::external_secrets::kubectl_name("ExternalSecret"), name, cx);
    let mut fields = sync_fields(ctx, es, cx).child(field("ExternalSecret", link, cx));
    if let Some((status, reason, message)) = crate::external_secrets::ready(es) {
        use crate::status::Tone;
        let theme = cx.theme();
        let color = match crate::status::condition_tone("Ready", status) {
            Some(Tone::Good) => theme.success,
            Some(Tone::Bad) => theme.danger,
            Some(Tone::Busy) => theme.warning,
            Some(Tone::Done) | None => theme.muted_foreground,
        };
        let why = crate::external_secrets::shorten(if message.trim().is_empty() { reason } else { message });
        let ready =
            v_flex().child(div().text_color(color).child(selectable(status.to_string()))).when(!why.is_empty(), |d| {
                d.child(div().text_xs().text_color(theme.muted_foreground).child(selectable(why)))
            });
        fields = fields.child(field("Ready", ready, cx).max_w(px(480.)));
    }
    Some(v_flex().child(heading("From ExternalSecret")).child(fields))
}

/// An `ExternalSecret`'s page: the Secret it writes and where its values come from.
pub(super) fn external_secret_page(ctx: &Ctx, cx: &App) -> Div {
    let es = ctx.obj;
    let mut fields = sync_fields(ctx, es, cx);
    if let Some(target) = crate::external_secrets::target_of(es) {
        fields = fields.child(field("Target Secret", ctx.link(target.to_string(), "secrets", target, cx), cx));
    }
    v_flex().child(fields)
}

/// A cert-manager Certificate's page: its Secret and issuer, when it ends and is renewed,
/// what fails (as the Problems scan judges it), and its last CertificateRequest. Its own
/// conditions are listed at the bottom, as every page's.
pub(super) fn certificate_page(ctx: &Ctx, cx: &App) -> Div {
    use crate::cert_manager::{self as cm, GROUP};
    let obj = ctx.obj;
    let theme = cx.theme();
    let now = jiff::Timestamp::now();
    let date =
        |t: Option<jiff::Timestamp>| t.map_or_else(|| "-".into(), |t| t.strftime("%Y-%m-%d %H:%M UTC").to_string());
    let cert = cm::of_value(obj).unwrap_or_default();
    let mut fields = row().pt_4();
    if let Some(secret) = cert.spec.secret_name.as_deref().filter(|n| !n.is_empty()) {
        fields = fields.child(field("Secret", ctx.link(secret.to_string(), "secrets", secret, cx), cx));
    }
    if let Some(name) = s(obj, "/spec/issuerRef/name") {
        let kind = s(obj, "/spec/issuerRef/kind").filter(|k| !k.is_empty()).unwrap_or("Issuer");
        let text = format!("{kind}: {name}");
        // An external issuer's kind (another group) has no page here to open.
        let issuer: AnyElement = if s(obj, "/spec/issuerRef/group").is_none_or(|g| g.is_empty() || g == GROUP) {
            let ns = if kind == "ClusterIssuer" { None } else { ctx.ns() };
            ctx.link_in(text, &format!("{}s.{GROUP}", kind.to_lowercase()), name, ns, cx).into_any_element()
        } else {
            selectable(text).into_any_element()
        };
        fields = fields.child(field("Issuer", issuer, cx));
    }
    let not_after = cm::time(cert.status.not_after.as_deref());
    let ends = match not_after {
        Some(t) if t <= now => format!("{} ({})", date(Some(t)), expired(Some(t), now)),
        Some(t) => format!("{} (in {})", date(Some(t)), crate::certs::days_text(crate::certs::days_left(t, now))),
        None => "-".into(),
    };
    fields = fields
        .child(field("Valid from", date(cm::time(cert.status.not_before.as_deref())), cx))
        .child(field("Valid until", ends, cx))
        .child(field("Renewal", date(cm::time(cert.status.renewal_time.as_deref())), cx));
    if let Some(n) = cert.status.failed_issuance_attempts.filter(|n| *n > 0) {
        let last = cm::time(cert.status.last_failure_time.as_deref())
            .map_or_default(|t| format!(", last {} ago", k8s::age(t)));
        fields = fields.child(field("Failed attempts", format!("{n}{last}"), cx));
    }
    let mut page = v_flex().child(fields);
    if let Some((severity, reason)) = cm::judge(&cert, now) {
        let color = if severity == crate::problems::Severity::Critical { theme.danger } else { theme.warning };
        page = page.child(
            h_flex()
                .mt_3()
                .gap_2()
                .items_start()
                .child(Icon::new(Lucide::TriangleAlert).text_color(color))
                .child(div().text_sm().text_color(color).child(selectable(reason))),
        );
    }
    let request = ctx.related.cert_request.as_ref();
    if request.is_some() || ctx.related.errors.contains_key("cert_request") {
        page = page.child(super::heading_for("Last CertificateRequest", ctx.related, "cert_request", cx));
    }
    if let Some(r) = request {
        let link = ctx.link(r.name.clone(), &format!("certificaterequests.{GROUP}"), &r.name, cx);
        let created = r.created.map_or_else(|| "-".into(), |t| format!("{} ago", k8s::age(t)));
        let (state, color) = match (&r.failed, r.ready.as_deref()) {
            (Some(why), _) => {
                let when = r.failure_time.map_or_default(|t| format!(" {} ago", k8s::age(t)));
                (format!("failed{when}: {why}"), theme.danger)
            }
            (None, Some("True")) => ("issued".to_string(), theme.success),
            (None, _) => ("pending".to_string(), theme.muted_foreground),
        };
        let mut request_fields = row().child(field("Name", link, cx)).child(field("Created", created, cx));
        if let Some(rev) = r.revision {
            request_fields = request_fields.child(field("Revision", rev.to_string(), cx));
        }
        let state = div().text_color(color).child(selectable(state));
        page = page.child(request_fields.child(field("State", state, cx).max_w(px(480.))));
    }
    page
}

/// An `ExternalSecret`'s store (a link), refresh interval and last sync, in a row.
fn sync_fields(ctx: &Ctx, es: &Value, cx: &App) -> Div {
    let mut fields = row().pt_4();
    if let Some((kind, name)) = crate::external_secrets::store_of(es) {
        // A ClusterSecretStore has no namespace.
        let ns = if kind == "ClusterSecretStore" { None } else { s(es, "/metadata/namespace").map(String::from) };
        let link = ctx.link_in(format!("{kind}: {name}"), &crate::external_secrets::kubectl_name(kind), name, ns, cx);
        fields = fields.child(field("Store", link, cx));
    }
    // The operator's default when unset; 0 syncs once only.
    let interval = s(es, "/spec/refreshInterval").unwrap_or("1h");
    let last = age_of(es, "/status/refreshTime").map_or_else(|| "never".to_string(), |a| format!("{a} ago"));
    fields.child(field("Refresh interval", interval.to_string(), cx)).child(field("Last refresh", last, cx))
}

pub(super) fn secret_entry(ctx: &Ctx, i: usize, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let Some((k, v)) = ctx.obj.get("data").and_then(Value::as_object).and_then(|d| d.iter().nth(i)) else {
        return div().into_any_element();
    };
    use base64::Engine as _;
    let decoded = v
        .as_str()
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .map_or_default(String::from_utf8_lossy_owned);
    let shown = ctx.reveal || ctx.revealed_keys.contains(k);
    let value = if shown { decoded.clone() } else { "••••••••••••".to_string() };
    let (panel, key) = (ctx.panel.clone(), k.clone());
    h_flex()
        .py_1()
        .px_2()
        .mb_1()
        .gap_2()
        .items_start()
        .rounded_md()
        .bg(cx.theme().secondary.opacity(0.5))
        .child(
            v_flex()
                .id(("secret-key", i))
                .flex_1()
                .min_w_0()
                .cursor_pointer()
                .on_click(move |click, _, cx| {
                    if !dragged(click) {
                        let _ = panel.update(cx, |p, cx| p.toggle_secret_key(&key, cx));
                    }
                })
                .child(div().text_xs().text_color(muted).child(selectable(k.clone())))
                .child(mono(value, cx)),
        )
        .child(
            Button::new(("copy-secret", i))
                .xsmall()
                .ghost()
                .icon(Lucide::Copy)
                .accessibility_label("Copy the value")
                .tooltip("Copy the value")
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(decoded.clone()))),
        )
        .into_any_element()
}

/// A ConfigMap's certificates; its keys are items of the page's list (`config_entry`).
pub(super) fn config_map(obj: &Value, cx: &App) -> Div {
    let data = obj.get("data").and_then(Value::as_object).cloned().unwrap_or_default();
    v_flex()
        .children(certificates(&data, false, cx))
        .child(heading(&format!("Data ({})", crate::plural::count(data.len(), "key"))))
}

pub(super) fn config_entry(obj: &Value, i: usize, cx: &App) -> AnyElement {
    let Some((k, v)) = obj.get("data").and_then(Value::as_object).and_then(|d| d.iter().nth(i)) else {
        return div().into_any_element();
    };
    let muted = cx.theme().muted_foreground;
    let text = v.as_str().unwrap_or_default();
    let lines: Vec<&str> = text.lines().take(40).collect();
    let more = text.lines().count().saturating_sub(40);
    v_flex()
        .py_1()
        .px_2()
        .mb_1()
        .rounded_md()
        .bg(cx.theme().secondary.opacity(0.5))
        .child(div().text_xs().text_color(muted).child(selectable(k.clone())))
        .children(lines.into_iter().map(|l| mono(l.to_string(), cx)))
        .when(more > 0, |d| {
            d.child(
                div().text_xs().text_color(muted).child(selectable(format!(
                    "… {more} more {} (see YAML)",
                    crate::plural::pick(more, "line", "lines")
                ))),
            )
        })
        .into_any_element()
}

/// `string`, `[]object`, `map[string]string`… from an OpenAPI schema node.
pub(super) fn schema_type(v: &Value) -> String {
    match v["type"].as_str() {
        Some("array") => format!("[]{}", schema_type(&v["items"])),
        Some("object") if v.get("additionalProperties").is_some_and(Value::is_object) => {
            format!("map[string]{}", schema_type(&v["additionalProperties"]))
        }
        Some(t) => t.to_string(),
        None if v.get("x-kubernetes-int-or-string").is_some() => "int-or-string".into(),
        None if v.get("x-kubernetes-preserve-unknown-fields").is_some() => "any".into(),
        None => "-".into(),
    }
}

/// A field of a CRD's spec: depth, name, type, required, first line of its description.
pub type SchemaRow = (usize, String, String, bool, String);

/// The spec fields of a CRD's stored version, worked out once when it is loaded.
pub fn crd_rows(obj: &Value) -> Vec<SchemaRow> {
    let versions = arr(obj, "/spec/versions");
    let Some(storage) = versions.iter().find(|v| v["storage"] == true).or(versions.first()) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    schema_rows(&storage["schema"]["openAPIV3Schema"]["properties"]["spec"], 0, &mut rows);
    rows
}

/// The fields of a schema node (objects, or arrays of objects), two levels deep.
fn schema_rows(node: &Value, depth: usize, out: &mut Vec<SchemaRow>) {
    let node = if node["type"] == "array" { &node["items"] } else { node };
    let required: Vec<&str> =
        node["required"].as_array().map_or_default(|r| r.iter().filter_map(Value::as_str).collect());
    let Some(props) = node["properties"].as_object() else { return };
    for (name, p) in props {
        let desc = p["description"].as_str().unwrap_or_default().lines().next().unwrap_or_default().to_string();
        out.push((depth, name.clone(), schema_type(p), required.contains(&name.as_str()), desc));
        if depth < 1 {
            schema_rows(p, depth + 1, out);
        }
    }
}

pub(super) fn crd(ctx: &Ctx, cx: &App) -> Div {
    let obj = ctx.obj;
    let theme = cx.theme();
    let names = &obj["spec"]["names"];
    let group = s(obj, "/spec/group").unwrap_or_default().to_string();
    let plural = names["plural"].as_str().unwrap_or_default().to_string();
    let short: Vec<String> = names["shortNames"]
        .as_array()
        .map_or_default(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect());
    let versions = arr(obj, "/spec/versions");
    let storage = versions.iter().find(|v| v["storage"] == true).or(versions.first());
    let storage = storage.and_then(|v| v["name"].as_str()).unwrap_or_default();
    let instances = ctx.link(format!("Open the {plural} list"), &format!("{plural}.{group}"), "", cx);
    v_flex()
        .child(
            row()
                .pt_4()
                .child(field("Kind", names["kind"].as_str().unwrap_or_default().to_string(), cx))
                .child(field("Group", group, cx))
                .child(field("Scope", s(obj, "/spec/scope").unwrap_or_default().to_string(), cx))
                .child(field(
                    "kubectl",
                    format!(
                        "{plural}{}",
                        if short.is_empty() { String::new() } else { format!(" · {}", short.join(", ")) }
                    ),
                    cx,
                ))
                .child(field("Instances", instances, cx)),
        )
        .child(heading("Versions"))
        .children(versions.iter().map(|v| {
            h_flex()
                .gap_3()
                .text_sm()
                .child(mono(v["name"].as_str().unwrap_or_default().to_string(), cx))
                .when(v["served"] == true, |d| d.child(div().text_color(theme.success).child(selectable("served"))))
                .when(v["storage"] == true, |d| d.child(div().text_color(theme.blue).child(selectable("storage"))))
                .when(v["deprecated"] == true, |d| {
                    d.child(
                        div()
                            .text_color(theme.warning)
                            .child(selectable(v["deprecationWarning"].as_str().unwrap_or("deprecated").to_string())),
                    )
                })
        }))
        .child(heading(&format!("spec fields ({storage})")))
}

/// One spec field of a CRD, an item of the page's list.
pub(super) fn schema_row((depth, name, ty, required, desc): &SchemaRow, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let depth = *depth;
    h_flex()
        .gap_3()
        .py_0p5()
        .text_sm()
        .border_b_1()
        .border_color(theme.border.opacity(0.5))
        .child(
            div()
                .w(px(260.))
                .flex_shrink_0()
                .pl(px(depth as f32 * 18.))
                .font_family(theme.mono_font_family.clone())
                .text_color(if depth == 0 { theme.foreground } else { theme.muted_foreground })
                .child(selectable(name.clone())),
        )
        .child(
            div()
                .w(px(170.))
                .flex_shrink_0()
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.blue)
                .child(selectable(ty.clone())),
        )
        .child(
            div()
                .w(px(70.))
                .flex_shrink_0()
                .text_xs()
                .text_color(theme.warning)
                .when(*required, |d| d.child(selectable("required"))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(theme.muted_foreground)
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(selectable(desc.clone())),
        )
        .into_any_element()
}

pub(super) fn pvc(ctx: &Ctx, cx: &App) -> Div {
    let obj = ctx.obj;
    let volume = s(obj, "/spec/volumeName").unwrap_or_default().to_string();
    let class = s(obj, "/spec/storageClassName").unwrap_or_default().to_string();
    let modes: Vec<&str> = arr(obj, "/spec/accessModes").iter().filter_map(Value::as_str).collect();
    let phase = s(obj, "/status/phase").unwrap_or("-").to_string();
    v_flex().child(
        row()
            .pt_4()
            .child(field("Status", div().text_color(state_color(&phase, cx)).child(selectable(phase.clone())), cx))
            .child(field("Capacity", s(obj, "/status/capacity/storage").unwrap_or("-").to_string(), cx))
            .children(volume_usage(ctx, cx))
            .child(field("Requested", s(obj, "/spec/resources/requests/storage").unwrap_or("-").to_string(), cx))
            .child(field("Access modes", modes.join(", "), cx))
            .child(field(
                "Volume",
                if volume.is_empty() {
                    div().child(selectable("-")).into_any_element()
                } else {
                    ctx.link(volume.clone(), "persistentvolumes", &volume, cx).into_any_element()
                },
                cx,
            ))
            .child(field(
                "Storage class",
                if class.is_empty() {
                    div().child(selectable("-")).into_any_element()
                } else {
                    ctx.link(class.clone(), "storageclasses", &class, cx).into_any_element()
                },
                cx,
            )),
    )
}

/// How full the claim is, from the kubelet of a node running a pod that mounts it: used (and
/// its share), free and inodes. Only a mounted volume is measured, so the page says so.
fn volume_usage(ctx: &Ctx, cx: &App) -> Vec<Div> {
    use crate::volumes::{CRITICAL_FROM, FULL_FROM, OnPage, percent};
    let theme = cx.theme();
    let stats = ctx.related.node_stats.as_deref();
    let usage = match crate::volumes::on_page(ctx.obj, &ctx.related.pods, stats) {
        OnPage::NotMounted => {
            let note = div().text_color(theme.muted_foreground).child(selectable("not mounted"));
            return vec![field("Used", note, cx)];
        }
        // Not read yet, or the kubelet can't be asked (no nodes/proxy).
        OnPage::Unread => return vec![field("Used", "-", cx)],
        OnPage::Read(usage) => usage,
    };
    let color = |ratio: Option<f64>| match ratio {
        Some(r) if r >= CRITICAL_FROM => theme.danger,
        Some(r) if r >= FULL_FROM => theme.warning,
        _ => theme.foreground,
    };
    let share = |ratio: Option<f64>| ratio.map_or_else(String::new, |r| format!(" ({})", percent(r)));
    let bytes = usage.bytes_ratio();
    let used = format!("{}{}", k8s::format_bytes(usage.used), share(bytes));
    let mut out = vec![
        field("Used", div().text_color(color(bytes)).child(selectable(used)), cx),
        field("Free", k8s::format_bytes(usage.available), cx),
    ];
    if let Some((used, total)) = usage.inodes {
        let inodes = usage.inodes_ratio();
        let text = format!("{used:.0} of {total:.0}{}", share(inodes));
        out.push(field("Inodes used", div().text_color(color(inodes)).child(selectable(text)), cx));
    }
    out
}

pub(super) fn namespace(ctx: &Ctx, cx: &App) -> Div {
    let pods = &ctx.related.pods;
    let running = pods.iter().filter(|p| s(p, "/status/phase") == Some("Running")).count();
    let theme = cx.theme();
    let mut quotas = v_flex().gap_2();
    for q in &ctx.related.extra {
        let name = s(q, "/metadata/name").unwrap_or_default().to_string();
        let hard = q.pointer("/status/hard").and_then(Value::as_object).cloned().unwrap_or_default();
        let used = q.pointer("/status/used").and_then(Value::as_object).cloned().unwrap_or_default();
        let rows = hard.iter().map(|(res, h)| {
            let h = h.as_str().unwrap_or_default();
            let u = used.get(res).and_then(Value::as_str).unwrap_or("0");
            let parse = |q: &str| if res.contains("cpu") { k8s::parse_cpu(q) } else { k8s::parse_bytes(q) };
            let pct = if parse(h) > 0.0 { (parse(u) / parse(h)).clamp(0.0, 1.0) } else { 0.0 };
            let color = if pct > 0.9 {
                theme.danger
            } else if pct > 0.75 {
                theme.warning
            } else {
                theme.success
            };
            h_flex()
                .gap_3()
                .text_sm()
                .child(div().w(px(260.)).child(selectable(res.clone())))
                .child(div().w(px(160.)).child(selectable(format!("{u} / {h}"))))
                .child(
                    div()
                        .w(px(240.))
                        .h(px(6.))
                        .rounded_full()
                        .bg(theme.secondary)
                        .child(div().h_full().rounded_full().bg(color).w(relative(pct as f32))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(selectable(format!("{:.0}%", pct * 100.0))),
                )
        });
        quotas = quotas.child(
            v_flex()
                .gap_1()
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(ctx.link_in(
                    name.clone(),
                    "resourcequotas",
                    &name,
                    s(ctx.obj, "/metadata/name").map(String::from),
                    cx,
                )))
                .children(rows),
        );
    }
    v_flex()
        .child(
            row()
                .pt_4()
                .child(field("Status", s(ctx.obj, "/status/phase").unwrap_or("-").to_string(), cx))
                .child(field("Pods", format!("{running} running of {}", pods.len()), cx)),
        )
        .child(heading("Resource quotas"))
        .child(if ctx.related.extra.is_empty() {
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(selectable("No quota in this namespace."))
                .into_any_element()
        } else {
            quotas.into_any_element()
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn expired_certificates_count_as_past() {
        let now: jiff::Timestamp = "2026-01-10T12:00:00Z".parse().unwrap();
        let at = |t: &str| crate::certs::days_left(t.parse().unwrap(), now);
        // Days left, rounded down: negative as soon as it has passed...
        assert_eq!(at("2026-01-10T09:00:00Z"), -1);
        assert_eq!(at("2026-01-08T13:00:00Z"), -2);
        // ...but how long ago is told in the days that went by.
        let ago = |t: &str| super::expired(Some(t.parse().unwrap()), now);
        assert_eq!(ago("2026-01-10T09:00:00Z"), "expired less than a day ago");
        assert_eq!(ago("2026-01-09T11:00:00Z"), "expired 1 day ago");
        assert_eq!(ago("2026-01-08T13:00:00Z"), "expired 1 day ago");
        assert_eq!(ago("2026-01-07T12:00:00Z"), "expired 3 days ago");
        assert_eq!(at("2026-01-10T15:00:00Z"), 0);
        assert_eq!(at("2026-01-12T12:00:00Z"), 2);
        assert_eq!(crate::certs::days_text(1), "1 day");
        // One that ends in 3 hours expires in less than a day, not in "0 days".
        assert_eq!(crate::certs::days_text(0), "less than a day");
        assert_eq!(crate::certs::days_text(3), "3 days");
    }

    #[test]
    fn schema_types_read_like_go() {
        use super::schema_type;
        use serde_json::json;
        assert_eq!(schema_type(&json!({"type": "array", "items": {"type": "string"}})), "[]string");
        assert_eq!(
            schema_type(&json!({"type": "object", "additionalProperties": {"type": "integer"}})),
            "map[string]integer"
        );
        assert_eq!(schema_type(&json!({"type": "object", "additionalProperties": true})), "object");
        assert_eq!(schema_type(&json!({"type": "object"})), "object");
        assert_eq!(schema_type(&json!({"x-kubernetes-int-or-string": true})), "int-or-string");
        assert_eq!(schema_type(&json!({"x-kubernetes-preserve-unknown-fields": true})), "any");
        assert_eq!(schema_type(&json!({})), "-");
    }

    #[test]
    fn a_crd_s_spec_fields_two_levels_deep() {
        use serde_json::json;
        let crd = json!({"spec": {"versions": [{"name": "v1", "storage": true, "schema": {"openAPIV3Schema": {
        "properties": {"spec": {"type": "object", "required": ["size"], "properties": {
            "size": {"type": "integer", "description": "How many.\nMore words."},
            "volumes": {"type": "array", "items": {"type": "object", "required": ["name"], "properties": {
                "name": {"type": "string"},
                "source": {"type": "object", "properties": {"path": {"type": "string"}}},
            }}},
        }}}}}}]}});
        let all = super::crd_rows(&crd);
        let rows: Vec<(usize, &str, &str, bool, &str)> =
            all.iter().map(|(d, n, t, r, desc)| (*d, n.as_str(), t.as_str(), *r, desc.as_str())).collect();
        assert_eq!(
            rows,
            [
                (0, "size", "integer", true, "How many."),
                (0, "volumes", "[]object", false, ""),
                (1, "name", "string", true, ""),
                (1, "source", "object", false, ""),
            ]
        );
    }
}
