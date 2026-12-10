//! Overview pages for objects: a references card,
//! kind-specific sections, usage bars against requests and limits.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::details::{DetailPanel, OpenObject};
use crate::k8s::{self, ContainerUsage, Kind};
use crate::ui::ToneColor as _;
use crate::ui::selectable::{dragged, selectable};

mod access;
mod alerts;
mod argo;
mod config;
mod network;
mod nodes;
mod pods;
mod usage;
mod workloads;

use crate::json::{arr_at as arr, i64_at as n, str_at as s};
use access::{binding_page, role_page, service_account_page};
pub(crate) use alerts::AlertRule;
pub(crate) use argo::ArgoResources;
pub(crate) use config::*;
pub(crate) use network::same_parent;
use network::{gateway, ingress, netpol, route, service};
use nodes::{node, node_allocation, node_devices};
pub(crate) use pods::*;
pub(crate) use usage::*;
pub(crate) use workloads::*;

/// Data fetched next to the object, for links and usage.
#[derive(Default)]
pub struct Related {
    pub usage: ContainerUsage,
    /// When `usage` was measured (None when it was not read).
    pub usage_read: Option<k8s::Reading>,
    /// How old `usage` is and how often metrics-server measures, for the Containers heading.
    pub usage_fresh: k8s::Freshness,
    /// The pods the page lists, as their watch last sent them (it holds the same ones until
    /// they change).
    pub pods: Arc<Vec<Value>>,
    pub services: Vec<Value>,
    pub revisions: Vec<Value>,
    pub referenced_by: BTreeMap<String, Vec<String>>,
    /// Kind-specific extras: quotas of a namespace, jobs of a cronjob.
    pub extra: Vec<Value>,
    /// CPU (millicores) and memory (bytes) over the last hour, from Prometheus.
    pub history: Option<(crate::prom::Series, crate::prom::Series)>,
    /// GPU utilization and memory (DCGM exporter), when there is any.
    pub gpu: Option<crate::prom::GpuUsage>,
    /// The bytes used of the claims a pod, a PVC or a StatefulSet's replicas mount, over the
    /// charts' range (their own read, `DetailPanel::load_volumes`).
    pub volumes: Option<crate::volumes::Charts>,
    /// A pod's CPU (millicores) and memory history per container.
    pub container_history: std::collections::HashMap<String, (crate::prom::Series, crate::prom::Series)>,
    /// ConfigMaps and Secrets a pod's environment reads, by "ConfigMap/name" / "Secret/name".
    pub env_sources: std::collections::HashMap<String, Value>,
    /// NetworkPolicies selecting this pod (None: not looked up; Some(empty): none).
    pub netpols: Option<Vec<Value>>,
    /// Kubelet stats summary of the node (a node's page, or a pod's node): shared, as the pods
    /// table is worked out again from it off the UI thread.
    pub node_stats: Option<Arc<Value>>,
    /// A node's TopoLVM volumes, read only when it has TopoLVM's capacity annotation (None:
    /// not read, or could not be, the reason under `errors["local_volumes"]`).
    pub local_volumes: Option<Vec<k8s::topolvm::LocalVolume>>,
    /// A pod's events as (type, reason, message, count), for diagnosis.
    pub events: Vec<(String, String, String, i32)>,
    /// Last lines of a crash-looping container's previous run: (container, text).
    pub crash_logs: Option<(String, String)>,
    /// On a workload's page, the pod `crash_logs` are of: the one its diagnosis explained when
    /// they were read.
    pub crash_pod: Option<String>,
    /// The `ExternalSecret` a Secret comes from, when one owns it.
    pub external_secret: Option<Value>,
    /// A cert-manager Certificate's last CertificateRequest, when it has one.
    pub cert_request: Option<crate::cert_manager::LastRequest>,
    /// Where an Argo CD Application deploys, and the context that reaches it (a connected
    /// one first).
    pub argo_destination: Option<(k8s::argo::Destination, Option<String>)>,
    /// How an Application's resources differ live from what was applied, read on the
    /// connected context that reaches its destination.
    pub argo_drift: Option<k8s::argo::diagnosis::DriftRead>,
    /// Roles and bindings, for RBAC and ServiceAccount pages.
    pub rbac: Option<crate::rbac::Snapshot>,
    /// Lists that could not be loaded, by field ("pods", "services"…): "forbidden" or
    /// "failed: …", so an empty section does not read as "there are none".
    pub errors: BTreeMap<&'static str, String>,
    /// Prometheus alerts about the object (a namespace's: all of them), worst first.
    pub alerts: Vec<crate::alerts::Alert>,
    /// Said under the alerts when Alertmanager's silences could not be read.
    pub alerts_note: Option<String>,
    /// Pods' (requests, limits) per resource, summed once when they are loaded: a node's
    /// page reads them on every frame, and a node can hold a thousand pods.
    pub allocated: std::collections::HashMap<String, (f64, f64)>,
    /// The pods table's rows, worked out once from `pods` and `usage`.
    pub pod_rows: Vec<PodRow>,
    /// On a node's page, the rows of its finished pods (Succeeded or Failed), folded under the
    /// table: like `kubectl describe node`, the table and its count leave them out.
    pub finished_rows: Vec<PodRow>,
    /// What the Map tab uses of the rest, taken once it is loaded, off the UI thread (None
    /// until the page's first load).
    pub map: Option<Arc<crate::map::Known>>,
}

impl Related {
    /// The pods' (requests, limits) of a resource, from the sums made at load time.
    pub fn allocated(&self, resource: &str) -> (f64, f64) {
        match self.allocated.get(resource) {
            Some(sums) => *sums,
            None => k8s::pods_allocated(&self.pods, resource),
        }
    }

    /// Take a turn of the page's reads (`fetch_related`): the usage always, and the objects it
    /// links to when they were read again (`links`). The pods and their rows (their watch keeps
    /// them, and its note under "pods") and the charts and alerts (their own reads) stay. Gives
    /// back what it replaced, to free off the UI thread.
    pub fn take_reads(&mut self, mut read: Self, links: bool) -> Self {
        std::mem::swap(&mut self.usage, &mut read.usage);
        std::mem::swap(&mut self.usage_read, &mut read.usage_read);
        std::mem::swap(&mut self.usage_fresh, &mut read.usage_fresh);
        std::mem::swap(&mut self.node_stats, &mut read.node_stats);
        if links {
            if let Some(note) = self.errors.remove("pods") {
                read.errors.insert("pods", note);
            }
            std::mem::swap(&mut self.services, &mut read.services);
            std::mem::swap(&mut self.revisions, &mut read.revisions);
            std::mem::swap(&mut self.referenced_by, &mut read.referenced_by);
            std::mem::swap(&mut self.extra, &mut read.extra);
            std::mem::swap(&mut self.env_sources, &mut read.env_sources);
            std::mem::swap(&mut self.netpols, &mut read.netpols);
            std::mem::swap(&mut self.local_volumes, &mut read.local_volumes);
            std::mem::swap(&mut self.events, &mut read.events);
            std::mem::swap(&mut self.crash_logs, &mut read.crash_logs);
            std::mem::swap(&mut self.crash_pod, &mut read.crash_pod);
            std::mem::swap(&mut self.external_secret, &mut read.external_secret);
            std::mem::swap(&mut self.cert_request, &mut read.cert_request);
            std::mem::swap(&mut self.argo_destination, &mut read.argo_destination);
            std::mem::swap(&mut self.argo_drift, &mut read.argo_drift);
            std::mem::swap(&mut self.rbac, &mut read.rbac);
            std::mem::swap(&mut self.errors, &mut read.errors);
        }
        read
    }

    /// Keep a list's items, or note why it failed under `section` (and keep nothing).
    pub fn noted<T: Default>(&mut self, section: &'static str, result: Result<T>) -> T {
        result.unwrap_or_else(|e| {
            self.errors.insert(section, k8s::lists::load_error(&e));
            T::default()
        })
    }
}

/// What a page draws from its pods, worked out once.
pub struct PodsIndex {
    /// The table's rows.
    pub rows: Vec<PodRow>,
    /// The finished pods' rows, when they are folded apart (a node's page); else none.
    pub finished: Vec<PodRow>,
    /// For a node, the pods' (requests, limits) of each resource it offers.
    pub allocated: std::collections::HashMap<String, (f64, f64)>,
}

/// What a page draws from its pods, worked out once: the table's rows (with a node's or a pod's
/// kubelet stats, when read), its finished pods' rows apart when `fold_finished` (a node's
/// page) and, for a node, the pods' (requests, limits) of each resource it offers
/// (`allocatable`). Slow for a thousand pods, so run off the UI thread.
pub fn pods_index(
    pods: &[Value],
    usage: &ContainerUsage,
    node_stats: Option<&Value>,
    allocatable: Option<&serde_json::Map<String, Value>>,
    fold_finished: bool,
) -> PodsIndex {
    let mut rows = pod_rows(pods, usage);
    if let Some(stats) = node_stats {
        fill_usage_from_kubelet(&mut rows, stats);
    }
    let (rows, finished) = if fold_finished {
        rows.into_iter().partition(|r| !pods.get(r.order).is_some_and(crate::prom::finished))
    } else {
        (rows, Vec::new())
    };
    let allocated =
        allocatable.into_iter().flat_map(|a| a.keys()).map(|r| (r.clone(), k8s::pods_allocated(pods, r))).collect();
    PodsIndex { rows, finished, allocated }
}

/// "Pods on this node (12)": the pods that haven't finished, as `kubectl describe node`
/// counts them. The finished ones are folded under the table.
fn node_pods_heading(pods: &[Value]) -> String {
    format!("Pods on this node ({})", pods.iter().filter(|p| !crate::prom::finished(p)).count())
}

/// A heading, with why its list could not be loaded ("forbidden", "failed: …") next to it.
fn heading_for(text: &str, related: &Related, section: &str, cx: &App) -> Div {
    let heading = heading(text);
    match related.errors.get(section) {
        None => heading,
        Some(e) => heading.flex().gap_2().items_baseline().child(
            div().text_xs().font_weight(FontWeight::NORMAL).text_color(cx.theme().danger).child(selectable(e.clone())),
        ),
    }
}

/// A heading over live usage, saying how old it is when metrics-server was read: "usage as
/// of 40s ago · metrics-server measures every 60s".
fn usage_heading(text: &str, related: &Related, cx: &App) -> Div {
    let heading = heading(text);
    match related.usage_read.and(related.usage_fresh.describe()) {
        None => heading,
        Some(age) => heading.flex().gap_2().items_baseline().child(
            div()
                .text_xs()
                .font_weight(FontWeight::NORMAL)
                .text_color(cx.theme().muted_foreground)
                .child(selectable(format!("usage {age}"))),
        ),
    }
}

/// "Pods: forbidden · Services: failed: …" for the lists of a tab that could not be loaded.
fn load_notes(related: &Related, sections: &[&str], cx: &App) -> Option<Div> {
    let notes: Vec<String> =
        sections.iter().filter_map(|s| related.errors.get(s).map(|e| format!("{}: {e}", capitalize(s)))).collect();
    (!notes.is_empty())
        .then(|| div().py_1().text_xs().text_color(cx.theme().danger).child(selectable(notes.join(" · "))))
}

pub struct Ctx<'a> {
    /// ReplicaSet chosen for comparison in the Revisions tab.
    pub compare: Option<&'a str>,
    pub obj: &'a Value,
    pub kind: &'a Kind,
    pub related: &'a Related,
    pub panel: WeakEntity<DetailPanel>,
    pub reveal: bool,
    /// Secret keys revealed one by one (by clicking them).
    pub revealed_keys: &'a std::collections::HashSet<String>,
    /// Range of the usage charts, in minutes.
    pub history_minutes: i64,
    /// Long environment lists are shown in full.
    pub env_expanded: bool,
    /// A CRD's spec fields, worked out once from its schema.
    pub schema_rows: &'a [SchemaRow],
    /// How the pods table is sorted.
    pub pod_order: PodOrder,
    /// A node's finished pods are shown under its table (folded by default).
    pub finished_open: bool,
    /// The Argo CD Applications that deploy the object, or into the namespace.
    pub argo: &'a k8s::argo::Lookup,
    /// An Application's resources table.
    pub argo_resources: &'a ArgoResources,
    /// The alert whose rule is shown, and its read.
    pub alert_rule: &'a AlertRule,
}

impl Ctx<'_> {
    pub(crate) fn ns(&self) -> Option<String> {
        s(self.obj, "/metadata/namespace").map(String::from)
    }

    /// A blue link that opens another object. Its text can be selected: a drag over it
    /// selects, a click opens.
    fn link(&self, text: impl Into<SharedString>, kind: &str, name: &str, cx: &App) -> Stateful<Div> {
        self.link_in(text, kind, name, self.ns(), cx)
    }

    /// A link to an object in another namespace.
    pub(crate) fn link_in(
        &self,
        text: impl Into<SharedString>,
        kind: &str,
        name: &str,
        ns: Option<String>,
        cx: &App,
    ) -> Stateful<Div> {
        self.link_with_id(format!("link-{kind}-{name}"), text, kind, name, ns, cx)
    }

    /// `link_in` with its element id, for a page that can link one object twice (a pod behind
    /// two Services on the Map).
    pub(crate) fn link_with_id(
        &self,
        id: String,
        text: impl Into<SharedString>,
        kind: &str,
        name: &str,
        ns: Option<String>,
        cx: &App,
    ) -> Stateful<Div> {
        let (kind, name, panel) = (kind.to_string(), name.to_string(), self.panel.clone());
        let text: SharedString = text.into();
        div()
            .id(SharedString::from(id))
            .text_color(cx.theme().blue)
            .cursor_pointer()
            .hover(Styled::underline)
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .on_click(move |click, _, cx| {
                if dragged(click) {
                    return;
                }
                let ev = OpenObject { kind: kind.clone(), name: name.clone(), namespace: ns.clone(), context: None };
                let _ = panel.update(cx, |_, cx| cx.emit(ev));
            })
            .child(selectable(text))
    }
}

fn age_of(v: &Value, path: &str) -> Option<String> {
    s(v, path)?.parse::<jiff::Timestamp>().ok().map(k8s::age)
}

/// A muted label above a value. Both can be selected, the value when it is text.
pub(crate) fn field(label: &str, value: impl Shown, cx: &App) -> Div {
    v_flex()
        .min_w(px(160.))
        .gap_0p5()
        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(selectable(label.to_string())))
        .child(div().text_sm().child(value.shown()))
}

/// A field's value: text is drawn selectable, an element as it is.
pub(crate) trait Shown {
    fn shown(self) -> AnyElement;
}

impl Shown for String {
    fn shown(self) -> AnyElement {
        selectable(self).into_any_element()
    }
}

impl Shown for &str {
    fn shown(self) -> AnyElement {
        selectable(self.to_string()).into_any_element()
    }
}

impl Shown for SharedString {
    fn shown(self) -> AnyElement {
        selectable(self).into_any_element()
    }
}

impl Shown for Div {
    fn shown(self) -> AnyElement {
        self.into_any_element()
    }
}

impl Shown for Stateful<Div> {
    fn shown(self) -> AnyElement {
        self.into_any_element()
    }
}

impl Shown for AnyElement {
    fn shown(self) -> AnyElement {
        self
    }
}

fn heading(text: &str) -> Div {
    div().pt_6().pb_2().text_base().font_weight(FontWeight::SEMIBOLD).child(selectable(text.to_string()))
}

fn card(cx: &App) -> Div {
    v_flex().p_2().gap_1().rounded_md().border_1().border_color(cx.theme().border).bg(cx.theme().secondary.opacity(0.4))
}

/// `text` in monospace, opening `url` in the browser when there is one.
fn mono_url(id: impl Into<ElementId>, text: impl Into<SharedString>, url: Option<String>, cx: &App) -> Stateful<Div> {
    mono(text, cx).id(id).when_some(url, |d, url| {
        d.text_color(cx.theme().blue).cursor_pointer().hover(Styled::underline).on_click(move |click, window, cx| {
            if !dragged(click) {
                crate::forwards::open_url(&url, window, cx);
            }
        })
    })
}

/// Selectable `text` in monospace.
fn mono(text: impl Into<SharedString>, cx: &App) -> Div {
    div().font_family(cx.theme().mono_font_family.clone()).text_xs().child(selectable(text))
}

fn row() -> Div {
    h_flex().flex_wrap().items_start().gap_x_8().gap_y_4()
}

/// A table's cell, on one line, as wide in its header as in its rows so they line up. One
/// that shrinks (a name, still recognizable cut with an ellipsis) gives up width in a narrow
/// window, down to half of it; the others keep theirs.
pub(crate) fn column_cell(width: f32, shrinks: bool) -> Div {
    let d = div().w(px(width)).overflow_hidden().text_ellipsis().whitespace_nowrap();
    if shrinks { d.flex_shrink(1.).min_w(px(width / 2.)) } else { d.flex_none() }
}

pub(crate) fn state_color(text: &str, cx: &App) -> Hsla {
    crate::status::tone(text).map_or(cx.theme().muted_foreground, |t| t.color(cx))
}

fn pairs(v: &Value, path: &str) -> Vec<String> {
    v.pointer(path)
        .and_then(Value::as_object)
        .map_or_default(|m| m.iter().map(|(k, v)| format!("{k}: {}", v.as_str().unwrap_or_default())).collect())
}

/// First few items, then "+N more".
fn clipped_list(items: Vec<String>, max: usize, cx: &App) -> Div {
    let more = items.len().saturating_sub(max);
    v_flex()
        .children(
            items
                .into_iter()
                .take(max)
                .map(|i| div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(mono(i, cx))),
        )
        .when(more > 0, |d| {
            d.child(div().text_xs().text_color(cx.theme().muted_foreground).child(selectable(format!("+{more} more"))))
        })
}

/// Pages with a pods table: their rows are items of the page's list.
fn lists_pods(kind: &Kind) -> bool {
    kind.is("", "Node")
        || kind.is("networking.k8s.io", "NetworkPolicy")
        || kind.is("", "PersistentVolumeClaim")
        || kind.is("", "Service")
        || kind.is("", "ServiceAccount")
        || kind.is("policy", "PodDisruptionBudget")
        || ((kind.ar.group == "apps" || kind.is("batch", "Job")) && !kind.is("batch", "CronJob"))
}

/// Pages that can hold hundreds of rows (a node's pods, a ConfigMap's keys, a CRD's fields,
/// an Application's resources) are drawn as a list, so only the items on screen are laid
/// out: the sections above, one item per row, then what comes below (`bottom`). The number of
/// rows, or None for other pages.
pub fn list_rows(ctx: &Ctx) -> Option<usize> {
    let kind = ctx.kind;
    if lists_pods(kind) {
        let related = ctx.related;
        Some(pod_items(related.pod_rows.len(), related.finished_rows.len(), ctx.finished_open))
    } else if kind.is("", "ConfigMap") || kind.is("", "Secret") {
        Some(ctx.obj.get("data").and_then(Value::as_object).map_or(0, serde_json::Map::len))
    } else if kind.is("apiextensions.k8s.io", "CustomResourceDefinition") {
        Some(ctx.schema_rows.len())
    } else if kind.is("argoproj.io", "Application") {
        Some(ctx.argo_resources.shown())
    } else {
        None
    }
}

pub fn item(ctx: &Ctx, ix: usize, cx: &App) -> AnyElement {
    let rows = list_rows(ctx).unwrap_or(0);
    let body = match ix {
        0 => top(ctx, cx).into_any_element(),
        ix if ix <= rows => list_row(ctx, ix - 1, cx),
        _ => bottom(ctx, cx),
    };
    div().px_2().when(ix > rows, Styled::pb_8).child(body).into_any_element()
}

fn list_row(ctx: &Ctx, i: usize, cx: &App) -> AnyElement {
    let kind = ctx.kind;
    if kind.is("", "ConfigMap") {
        config_entry(ctx.obj, i, cx)
    } else if kind.is("", "Secret") {
        secret_entry(ctx, i, cx)
    } else if kind.is("apiextensions.k8s.io", "CustomResourceDefinition") {
        ctx.schema_rows.get(i).map_or_else(|| div().into_any_element(), |r| schema_row(r, cx))
    } else if kind.is("argoproj.io", "Application") {
        argo::resource_row(ctx, i, cx)
    } else {
        let related = ctx.related;
        let row = |r: Option<&PodRow>| r.map_or_else(|| div().into_any_element(), |r| pod_row(ctx, r, cx));
        match pod_item(i, related.pod_rows.len(), related.finished_rows.len()) {
            PodItem::Row(i) => row(related.pod_rows.get(i)),
            PodItem::Fold => finished_fold(ctx, cx),
            PodItem::Finished(i) => row(related.finished_rows.get(i)),
        }
    }
}

/// The whole page in one scroll, for where it is not a list (next to the data editor).
pub fn render(ctx: &Ctx, cx: &App) -> AnyElement {
    let rows = (0..list_rows(ctx).unwrap_or(0)).map(|i| list_row(ctx, i, cx));
    scroll(top(ctx, cx).children(rows).child(bottom(ctx, cx)), "overview")
}

/// Everything above the list's rows.
fn top(ctx: &Ctx, cx: &App) -> Div {
    let kind = ctx.kind;
    let mut root = v_flex().gap_1().child(references_card(ctx, cx));
    if kind.is("", "Pod")
        || kind.ar.group == "apps"
        || kind.is("batch", "Job")
        || kind.is("", "Node")
        || kind.is("", "PersistentVolumeClaim")
    {
        root = root.children(history(ctx, cx));
    }
    root = root.children(diagnosis(ctx, cx)).children(alerts::alerts(ctx, cx)).children(argo::section(ctx, cx));
    if kind.is("", "Pod") {
        root = root.child(pod(ctx, cx)).children(pod_netpols(ctx, cx));
    } else if kind.is("batch", "CronJob") {
        root = root.child(workload(ctx, cx)).child(cron_jobs(ctx, cx));
    } else if kind.ar.group == "apps" || kind.is("batch", "Job") {
        root = root.child(workload(ctx, cx));
    } else if kind.is("", "Node") {
        root = root
            .child(node(ctx.obj, cx))
            .child(node_allocation(ctx, cx))
            .children(node_devices(ctx, cx))
            .child(heading_for(&node_pods_heading(&ctx.related.pods), ctx.related, "pods", cx))
            .child(pods_table(ctx, cx));
    } else if kind.is("autoscaling", "HorizontalPodAutoscaler") {
        root = root.child(hpa(ctx, cx));
    } else if kind.is("networking.k8s.io", "NetworkPolicy") {
        root = root
            .child(netpol(ctx, cx))
            .child(heading_for(&format!("Pods it applies to ({})", ctx.related.pods.len()), ctx.related, "pods", cx))
            .child(pods_table(ctx, cx));
    } else if kind.is("networking.k8s.io", "Ingress") {
        root = root.child(ingress(ctx, cx));
    } else if kind.is("apiextensions.k8s.io", "CustomResourceDefinition") {
        root = root.child(crd(ctx, cx));
    } else if kind.is("gateway.networking.k8s.io", "Gateway") {
        root = root.child(gateway(ctx, cx));
    } else if kind.ar.group == "gateway.networking.k8s.io" && kind.ar.kind.ends_with("Route") {
        root = root.child(route(ctx, cx));
    } else if kind.is("", "PersistentVolumeClaim") {
        root =
            root.child(pvc(ctx, cx)).child(heading_for("Used by", ctx.related, "pods", cx)).child(pods_table(ctx, cx));
    } else if kind.is("", "Namespace") {
        root = root.child(namespace(ctx, cx));
    } else if kind.is("rbac.authorization.k8s.io", "Role") || kind.is("rbac.authorization.k8s.io", "ClusterRole") {
        root = root.child(role_page(ctx, cx));
    } else if kind.is("rbac.authorization.k8s.io", "RoleBinding")
        || kind.is("rbac.authorization.k8s.io", "ClusterRoleBinding")
    {
        root = root.child(binding_page(ctx, cx));
    } else if kind.is("", "ServiceAccount") {
        root = root.child(service_account_page(ctx, cx));
    } else if kind.is("policy", "PodDisruptionBudget") {
        root = root.child(pdb_page(ctx, cx));
    } else if kind.is("autoscaling.k8s.io", "VerticalPodAutoscaler") {
        root = root.child(vpa_page(ctx, cx));
    } else if kind.is("", "Secret") {
        root = root.child(secret(ctx, cx));
    } else if kind.is("", "ConfigMap") {
        root = root.child(config_map(ctx.obj, cx));
    } else if kind.is("", "Service") {
        root = root
            .child(service(ctx, cx))
            .child(heading_for("Pods behind this Service", ctx.related, "pods", cx))
            .child(pods_table(ctx, cx));
    } else if kind.is("argoproj.io", "Application") {
        // Its resources come next, a row of the list each; its spec and status below them.
        root = root
            .children(argo::destination(ctx, cx))
            .children(argo::diagnosis(ctx, cx))
            .child(argo::resources_table(ctx, cx));
    } else {
        if kind.is(crate::external_secrets::GROUP, "ExternalSecret") {
            root = root.child(external_secret_page(ctx, cx));
        } else if kind.is(crate::cert_manager::GROUP, "Certificate") {
            root = root.child(certificate_page(ctx, cx));
        }
        // Anything else (CRDs especially): spec and status as readable fields.
        root = root.child(spec_and_status(ctx.obj, cx));
    }
    root
}

/// Everything below the list's rows: an Application's spec and status (under its
/// resources), then the conditions.
fn bottom(ctx: &Ctx, cx: &App) -> AnyElement {
    if !ctx.kind.is("argoproj.io", "Application") {
        return conditions(ctx.obj, cx);
    }
    v_flex().child(spec_and_status(ctx.obj, cx)).child(conditions(ctx.obj, cx)).into_any_element()
}

/// Spec and status as readable fields, for kinds without a page of their own.
fn spec_and_status(obj: &Value, cx: &App) -> Div {
    v_flex().child(generic_section("Spec", obj.get("spec"), cx)).child(generic_section("Status", obj.get("status"), cx))
}

fn scroll(content: Div, id: &'static str) -> AnyElement {
    v_flex().id(id).size_full().overflow_y_scroll().px_2().pb_8().child(content).into_any_element()
}

/// Owner, references, labels and annotations, at the top of every overview.
fn references_card(ctx: &Ctx, cx: &App) -> AnyElement {
    let obj = ctx.obj;
    let muted = cx.theme().muted_foreground;
    let mut items: Vec<AnyElement> = Vec::new();
    for owner in arr(obj, "/metadata/ownerReferences") {
        let (k, name) = (owner["kind"].as_str().unwrap_or("?"), owner["name"].as_str().unwrap_or("?"));
        items.push(field("Owner", ctx.link(format!("{k}: {name}"), k, name, cx), cx).into_any_element());
    }
    let spec = if ctx.kind.is("", "Pod") { "/spec" } else { "/spec/template/spec" };
    let mut add = |label: &str, kind: &str, name: Option<&str>| {
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            items.push(field(label, ctx.link(name.to_string(), kind, name, cx), cx).into_any_element());
        }
    };
    add("Service account", "serviceaccounts", s(obj, &format!("{spec}/serviceAccountName")));
    add("Priority class", "priorityclasses", s(obj, &format!("{spec}/priorityClassName")));
    for ps in arr(obj, &format!("{spec}/imagePullSecrets")) {
        add("Pull secret", "secrets", ps["name"].as_str());
    }
    if !ctx.related.referenced_by.is_empty() {
        let mut by = v_flex().gap_1();
        for (kind, names) in &ctx.related.referenced_by {
            let more = names.len().saturating_sub(3);
            by = by.child(
                v_flex()
                    .child(div().text_xs().child(selectable(kind.clone())))
                    .children(names.iter().take(3).map(|n| div().pl_2().child(ctx.link(n.clone(), kind, n, cx))))
                    .when(more > 0, |d| {
                        d.child(div().pl_2().text_xs().text_color(muted).child(selectable(format!("+{more} more"))))
                    }),
            );
        }
        items.push(field("Referenced by", by, cx).into_any_element());
    }
    // Some workload lists could not be read: who uses this object is not fully known.
    if let Some(e) = ctx.related.errors.get("referenced_by") {
        let note = div().text_xs().text_color(cx.theme().danger).child(selectable(format!("not fully known: {e}")));
        items.push(field("Referenced by", note, cx).into_any_element());
    }
    let any_ref = !items.is_empty();
    let refs = v_flex().gap_1().min_w(px(220.)).children(items);

    let labels = pairs(obj, "/metadata/labels");
    let annotations: Vec<String> = pairs(obj, "/metadata/annotations")
        .into_iter()
        .filter(|a| !a.starts_with("kubectl.kubernetes.io/last-applied-configuration"))
        .collect();
    if !any_ref && labels.is_empty() && annotations.is_empty() {
        return div().into_any_element();
    }
    card(cx)
        .p_3()
        .child(
            h_flex()
                .items_start()
                .gap_6()
                .when(any_ref, |d| d.child(refs))
                .child(v_flex().flex_1().min_w_0().child(field("Labels", clipped_list(labels, 4, cx), cx)))
                .child(v_flex().flex_1().min_w_0().child(field("Annotations", clipped_list(annotations, 4, cx), cx))),
        )
        .into_any_element()
}

/// "Why is this broken?" for pods and workloads; nothing when healthy.
fn diagnosis(ctx: &Ctx, cx: &App) -> Option<Div> {
    let findings = if ctx.kind.is("", "Pod") {
        let ev: Vec<crate::diagnose::Ev> =
            ctx.related.events.iter().map(|(t, r, m, c)| (t.as_str(), r.as_str(), m.as_str(), *c)).collect();
        crate::diagnose::pod(ctx.obj, &ev, ctx.related.crash_logs.as_ref())
    } else if ctx.kind.ar.group == "apps" || ctx.kind.is("batch", "Job") {
        let crash = ctx.related.crash_pod.as_deref().zip(ctx.related.crash_logs.as_ref());
        crate::diagnose::workload(ctx.obj, &ctx.related.pods, &ctx.related.revisions, crash)
    } else {
        return None;
    };
    if findings.is_empty() {
        return None;
    }
    let investigate = {
        let summary: Vec<String> = findings
            .iter()
            .map(|f| {
                let detail: String = f.detail.chars().take(1500).collect();
                format!("- {}\n{}", f.title, detail).trim_end().to_string()
            })
            .collect();
        let ev = crate::details::Investigate {
            kind: ctx.kind.ar.kind.clone(),
            name: s(ctx.obj, "/metadata/name").unwrap_or_default().to_string(),
            namespace: ctx.ns(),
            findings: summary.join("\n"),
        };
        let panel = ctx.panel.clone();
        Button::new("investigate")
            .small()
            .outline()
            .icon(Lucide::Sparkles)
            .label("Investigate with the assistant")
            .on_click(move |_, _, cx| {
                let _ = panel.update(cx, |_, cx| cx.emit(ev.clone()));
            })
    };
    let theme = cx.theme();
    Some(
        v_flex()
            .mt_2()
            .p_3()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(theme.danger.opacity(0.4))
            .bg(theme.danger.opacity(0.05))
            .child(
                h_flex()
                    .gap_2()
                    .child(Icon::new(Lucide::Stethoscope).text_color(theme.danger))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("Diagnosis")))
                    .child(div().flex_1())
                    .child(investigate),
            )
            .children(findings.into_iter().map(|f| {
                let color = if f.level == crate::diagnose::Level::Critical { theme.danger } else { theme.warning };
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().size_2().rounded_full().bg(color))
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(selectable(f.title))),
                    )
                    .when(!f.detail.is_empty(), |d| {
                        d.child(v_flex().pl_4().children(f.detail.lines().map(|l| {
                            if l.starts_with("Last output")
                                || f.detail.find("Last output").is_none_or(|i| f.detail[..i].contains(l))
                            {
                                div().text_sm().child(selectable(l.to_string()))
                            } else {
                                mono(l.to_string(), cx)
                            }
                        })))
                    })
                    .child(div().pl_4().text_xs().text_color(theme.muted_foreground).child(selectable(f.hint)))
            })),
    )
}

/// A condition's status color: good, bad or unknown by its polarity, a problem the object
/// reports about itself (True when True is bad) in the warning color
/// (`status::condition_shown_tone`, which the dot before the page's age follows too).
fn condition_color(ty: &str, status: &str, cx: &App) -> Hsla {
    crate::status::condition_shown_tone(ty, status).map_or(cx.theme().muted_foreground, |tone| tone.color(cx))
}

fn conditions(obj: &Value, cx: &App) -> AnyElement {
    let conds = arr(obj, "/status/conditions");
    if conds.is_empty() {
        return div().into_any_element();
    }
    let muted = cx.theme().muted_foreground;
    v_flex()
        .child(heading("Conditions"))
        .children(conds.iter().map(|c| {
            let status = c["status"].as_str().unwrap_or_default().to_string();
            let ty = c["type"].as_str().unwrap_or_default();
            let color = condition_color(ty, &status, cx);
            h_flex()
                .gap_3()
                .py_1()
                .text_sm()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .w(px(220.))
                        .flex_shrink_0()
                        .child(selectable(c["type"].as_str().unwrap_or_default().to_string())),
                )
                .child(div().w(px(60.)).flex_shrink_0().text_color(color).child(selectable(status)))
                .child(div().flex_1().min_w_0().text_color(muted).child(selectable(
                    [c["reason"].as_str(), c["message"].as_str()].into_iter().flatten().collect::<Vec<_>>().join(": "),
                )))
                .child(div().text_color(muted).child(selectable(age_of(c, "/lastTransitionTime").unwrap_or_default())))
        }))
        .into_any_element()
}

/// Flatten a JSON object into `a.b.c: value` rows (lists summarized), for any kind.
fn flatten(prefix: &str, v: &Value, depth: usize, out: &mut Vec<(String, String)>) {
    match v {
        Value::Object(map) if depth < 4 => {
            for (k, val) in map {
                if k == "conditions" {
                    continue; // shown in its own section
                }
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&key, val, depth + 1, out);
            }
        }
        Value::Array(items) => {
            let scalars: Vec<String> = items
                .iter()
                .filter_map(|i| match i {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                })
                .collect();
            if scalars.len() == items.len() {
                out.push((prefix.to_string(), scalars.join(", ")));
            } else {
                out.push((prefix.to_string(), format!("{} (see YAML)", crate::plural::count(items.len(), "item"))));
            }
        }
        Value::Object(map) => {
            out.push((prefix.to_string(), format!("{} (see YAML)", crate::plural::count(map.len(), "field"))));
        }
        Value::String(s) => out.push((prefix.to_string(), s.clone())),
        Value::Null => {}
        other => out.push((prefix.to_string(), other.to_string())),
    }
}

fn generic_section(title: &str, v: Option<&Value>, cx: &App) -> AnyElement {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return div().into_any_element();
    };
    let mut rows = Vec::new();
    flatten("", v, 0, &mut rows);
    if rows.is_empty() {
        return div().into_any_element();
    }
    let muted = cx.theme().muted_foreground;
    let more = rows.len().saturating_sub(80);
    v_flex()
        .child(heading(title))
        .children(rows.into_iter().take(80).map(|(k, v)| {
            h_flex()
                .gap_3()
                .py_0p5()
                .text_sm()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .w(px(320.))
                        .flex_shrink_0()
                        .text_color(muted)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(selectable(k)),
                )
                .child(
                    div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(selectable(v)),
                )
        }))
        .when(more > 0, |d| {
            d.child(
                div().pt_1().text_xs().text_color(muted).child(selectable(format!(
                    "… {more} more {} in YAML",
                    crate::plural::pick(more, "field", "fields")
                ))),
            )
        })
        .into_any_element()
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use serde_json::json;

    use super::{Related, pods_index};

    /// A turn of the page's reads never replaces what other reads keep: the pods and their note
    /// (their watch's), the alerts (Prometheus's). The objects it links to change only when they
    /// were read again.
    #[test]
    fn reads_replace_only_their_own_parts() {
        let pods = Arc::new(vec![json!({"metadata": {"name": "web-1", "namespace": "shop"}})]);
        let shown = || Related {
            pods: pods.clone(),
            services: vec![json!({"metadata": {"name": "old"}})],
            errors: BTreeMap::from([("pods", "failed: timeout".to_string())]),
            alerts_note: Some("silences unread".into()),
            ..Related::default()
        };
        let read = || Related {
            node_stats: Some(Arc::new(json!({"node": {}}))),
            services: vec![json!({"metadata": {"name": "new"}})],
            errors: BTreeMap::from([("revisions", "forbidden".to_string())]),
            ..Related::default()
        };
        let mut page = shown();
        let old = page.take_reads(read(), false);
        assert!(page.node_stats.is_some() && old.node_stats.is_none());
        assert_eq!(page.services[0]["metadata"]["name"], "old");
        let old = page.take_reads(read(), true);
        assert_eq!(page.services[0]["metadata"]["name"], "new");
        assert_eq!(old.services[0]["metadata"]["name"], "old");
        assert_eq!(page.errors.get("revisions").map(String::as_str), Some("forbidden"));
        assert_eq!(page.errors.get("pods").map(String::as_str), Some("failed: timeout"));
        assert!(Arc::ptr_eq(&page.pods, &pods));
        assert_eq!(page.alerts_note.as_deref(), Some("silences unread"));
    }

    /// A node's page sums its pods' requests for each resource it offers, and takes the usage
    /// metrics-server gave none from the kubelet.
    #[test]
    fn pods_are_indexed_with_their_usage_and_requests() {
        let pod = json!({
            "metadata": {"name": "web-1", "namespace": "shop"},
            "spec": {"nodeName": "n1", "containers": [{"name": "app", "resources": {"requests": {"cpu": "250m"}}}]},
            "status": {"phase": "Running"}
        });
        let stats = json!({"pods": [{
            "podRef": {"name": "web-1", "namespace": "shop"},
            "containers": [{"cpu": {"usageNanoCores": 5e7}, "memory": {"workingSetBytes": 1024.0}}]
        }]});
        let allocatable = json!({"cpu": "4", "memory": "8Gi"});
        let index = pods_index(&[pod], &Default::default(), Some(&stats), allocatable.as_object(), true);
        let (rows, allocated) = (index.rows, index.allocated);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cpu[0], Some(50.0));
        assert_eq!(allocated.get("cpu").map(|sums| sums.0), Some(250.0));
        assert!(allocated.contains_key("memory"));
    }

    /// A node with running and finished pods (a CronJob's Completed Jobs, an evicted pod)
    /// counts only those that haven't finished, as `kubectl describe node` does, and folds the
    /// rest under its table, closed until opened. Other pages keep every pod in the table.
    #[test]
    fn a_node_counts_its_running_pods_and_folds_the_finished_ones() {
        let pod = |name: &str, phase: &str| {
            json!({"metadata": {"name": name, "namespace": "shop"}, "spec": {"nodeName": "n1"},
                   "status": {"phase": phase}})
        };
        let pods =
            [pod("web-1", "Running"), pod("job-1", "Succeeded"), pod("starting", "Pending"), pod("evicted", "Failed")];
        assert_eq!(super::node_pods_heading(&pods), "Pods on this node (2)");
        let index = pods_index(&pods, &Default::default(), None, None, true);
        let names = |rows: &[super::PodRow]| rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&index.rows), ["web-1", "starting"]);
        assert_eq!(names(&index.finished), ["job-1", "evicted"]);
        // Folded: the two rows, then "2 finished"; opened, the finished rows under it.
        use super::pods::{PodItem, pod_item, pod_items};
        assert_eq!(pod_items(2, 2, false), 3);
        let items = |open| (0..pod_items(2, 2, open)).map(|i| pod_item(i, 2, 2)).collect::<Vec<_>>();
        assert_eq!(items(false), [PodItem::Row(0), PodItem::Row(1), PodItem::Fold]);
        assert_eq!(
            items(true),
            [PodItem::Row(0), PodItem::Row(1), PodItem::Fold, PodItem::Finished(0), PodItem::Finished(1)]
        );
        // No finished pods: no fold.
        assert_eq!(pod_items(2, 0, true), 2);
        // A Job's page lists its finished pods in the table.
        let index = pods_index(&pods, &Default::default(), None, None, false);
        assert_eq!((index.rows.len(), index.finished.len()), (4, 0));
    }

    #[test]
    fn failure_conditions_are_bad_when_true() {
        for ty in ["ReplicaFailure", "FailureTarget", "DisruptionTarget", "MemoryPressure", "Failed"] {
            assert!(crate::status::true_is_bad(ty), "{ty}");
        }
        for ty in ["Ready", "Available", "Progressing", "Complete"] {
            assert!(!crate::status::true_is_bad(ty), "{ty}");
        }
    }

    #[test]
    fn health_conditions_are_bad_when_true() {
        for ty in [
            "KernelDeadlock",
            "ReadonlyFilesystem",
            "NamespaceContentRemaining",
            "NonStructuralSchema",
            "NoPodsMatched",
        ] {
            assert!(crate::status::true_is_bad(ty), "{ty}");
            assert!(!crate::status::true_is_good(ty), "{ty}");
        }
        for ty in ["Ready", "Established", "RecommendationProvided"] {
            assert!(crate::status::true_is_good(ty), "{ty}");
        }
    }

    #[test]
    fn pages_with_a_pods_table() {
        use crate::k8s::Kind;
        for (group, kind) in [
            ("", "Node"),
            ("networking.k8s.io", "NetworkPolicy"),
            ("", "PersistentVolumeClaim"),
            ("", "Service"),
            ("", "ServiceAccount"),
            ("policy", "PodDisruptionBudget"),
            ("apps", "Deployment"),
            ("apps", "DaemonSet"),
            ("batch", "Job"),
        ] {
            assert!(super::lists_pods(&Kind::fake(group, kind)), "{kind}");
        }
        for (group, kind) in [("batch", "CronJob"), ("", "ConfigMap"), ("", "Pod"), ("example.com", "Service")] {
            assert!(!super::lists_pods(&Kind::fake(group, kind)), "{group} {kind}");
        }
    }

    #[test]
    fn any_object_flattens_to_rows() {
        let v = json!({
            "conditions": [{"type": "Ready"}],
            "deep": {"b": {"c": {"d": {"e": {"f": 1}}}}},
            "list": ["x", 2, true],
            "mixed": [1, {"a": 1}],
            "n": 3,
            "none": null,
            "on": false,
            "text": "hi",
        });
        let mut rows = Vec::new();
        super::flatten("", &v, 0, &mut rows);
        let rows: Vec<(&str, &str)> = rows.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            rows,
            [
                ("deep.b.c.d", "1 field (see YAML)"),
                ("list", "x, 2, true"),
                ("mixed", "2 items (see YAML)"),
                ("n", "3"),
                ("on", "false"),
                ("text", "hi"),
            ]
        );
    }
}
