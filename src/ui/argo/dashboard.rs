//! The Application dashboard of the Argo CD page: a service's Applications, one tab per
//! environment, and the cards of the one shown (see `k8s::argo::dashboard`).
//!
//! Only the tab shown is read: the Application whole, its resource tree, its diff and its
//! commits, by Argo CD's API. It is read again when its row changes (the stream), every few
//! seconds while a sync runs, and on Refresh; a
//! newer read replaces the one running, and leaving the tab or the page drops it.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::InputState;
use gpui_kit::component::radio::Radio;
use gpui_kit::component::table::TableState;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use jiff::Timestamp;

use super::{ArgoView, Key, envs, key};
use crate::k8s;
use crate::k8s::argo::dashboard::{self, Cards, Problem};
use crate::k8s::argo::diagnosis::span_text;
use crate::k8s::argo::sync_diff::{self, Entry};
use crate::k8s::argo::{self, api, short_revision};
use crate::smartdiff::{self, ObjectKey, ResourceChange, SmartDiff};
use crate::status::Tone;
use crate::ui::ToneColor as _;
use crate::ui::selectable::selectable;
pub(super) use dialogs::prune_banner;
use dialogs::{Detail, detail_button};
pub(super) use env_page::sync_table;
use env_page::{DetailsTab, View, ViewFilters};
pub(super) use versions::changes_table;

mod columns;
mod dialogs;
mod env_page;
mod list_table;
mod overview;
mod panel;
mod sync_dialog;
mod sync_popup;
mod versions;
mod waves;

/// An environment's entry, at most.
const ENV_MAX: f32 = 360.;
/// How often the tab shown is read while a sync runs.
const RUNNING_EVERY: Duration = Duration::from_secs(3);
/// The problems' table: its columns' widths.
const PROBLEM_STATUS: f32 = 178.;
const PROBLEM_NAME: f32 = 230.;
const PROBLEM_PODS: f32 = 90.;
const PROBLEM_SINCE: f32 = 90.;
/// The Problems card's list: six rows, then it scrolls inside the card.
const PROBLEMS_H: f32 = 6. * PROBLEM_ROW_H;
/// A problem's row, on one line.
const PROBLEM_ROW_H: f32 = 44.;
/// The column of `Events & logs →`.
const PROBLEM_ACTION: f32 = 160.;
/// Names listed in a line, at most.
const NAMES_SHOWN: usize = 4;
/// Lines of one resource's diff shown, at most.
const DIFF_LINES: usize = 400;
/// Lines of a summary shown, at most.
const GROUPS_SHOWN: usize = 50;
/// Resources listed, at most.
const ROWS_SHOWN: usize = 200;

/// A read of the manifests' diff of two deployments.
type DiffRead = std::pin::Pin<Box<dyn Future<Output = Result<Arc<SmartDiff>, String>>>>;

/// Two deployments of the history compared (by id, the older first).
struct Compare {
    from: i64,
    to: i64,
    /// What their sources asked for; None while worked out.
    sources: Option<Arc<SmartDiff>>,
    /// What Argo CD renders at their revisions; None while read.
    manifests: Option<Result<Arc<SmartDiff>, String>>,
    /// What to know about how they are rendered (a source with no revision recorded).
    notes: Vec<String>,
    /// Noise shown.
    noise: bool,
    /// The resources whose diff is unfolded.
    open: HashSet<ObjectKey>,
}

/// Where a smart diff shows on the dashboard with its own noise switch and resources unfolded:
/// the comparison of two deployments (the Sync diff's details have their own view).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffAt {
    Compare,
}

impl DiffAt {
    fn id(self) -> &'static str {
        match self {
            Self::Compare => "argo-dash-cmp",
        }
    }
}

/// Where the Overview's lists that scroll inside their card are, kept from frame to frame:
/// their scrollbars read them.
#[derive(Default)]
struct Scrolls {
    jobs: ScrollHandle,
    problems: ScrollHandle,
    /// Sync diff's columns: to update, to create, to delete.
    diff: [ScrollHandle; 3],
}

/// The dashboard open on the page.
pub(super) struct Dashboard {
    /// The environment: its name, type and Argo CD server's name.
    title: String,
    kind: String,
    server: String,
    /// Its Applications, one section each: its workload first, its root last.
    members: Vec<Key>,
    tab: usize,
    /// The cards last read, and of which Application.
    cards: Option<(Key, Result<Arc<Cards>, String>)>,
    /// Why the last read failed, or gave only the list's copy, while older cards of the same
    /// Application read whole stay shown: one line over them.
    failed: Option<String>,
    /// The Application's row when it was read: a change of it reads it again.
    read_for: Option<(Key, argo::Summary)>,
    loading: bool,
    /// Its row changed while a read ran: read it again when that one ends.
    dirty: bool,
    updated: Option<Timestamp>,
    load: crate::latest::Latest,
    /// Reads it again while a sync runs, once the page is shown.
    tick: Option<Task<()>>,
    /// The parts unfolded: "history" (its list, on the History view), "images", "deployed";
    /// and the Resources view's categories folded (`"res-fold-<category>"`).
    open: HashSet<String>,
    /// The Sync diff dialog's resources whose YAML diff is unfolded.
    sync_open: HashSet<ObjectKey>,
    /// Made-up environments and their cards (the developer tools' example): nothing is read.
    example: Option<Vec<(String, Arc<Cards>)>>,
    /// The two deployments History compares, From then To, as picked; None: the two newest.
    range: Option<(i64, i64)>,
    /// The two deployments compared.
    compare: Option<Compare>,
    /// Their sources' diff, worked out off the UI thread.
    sources_load: crate::latest::Latest,
    /// Their manifests, read when the comparison opens.
    manifests_load: crate::latest::Latest,
    /// What the Versions card reads: earlier deployments' images, rendered by Argo CD.
    versions: versions::State,
    /// The view shown under the action bar, the Details' tab, and the views' filters.
    view: View,
    details_tab: DetailsTab,
    filters: ViewFilters,
    /// The assistant can be asked (Claude Code or an API key is set up), as seen on opening.
    assistant: bool,
    /// The tab of the Problems dialog (all, broken, warnings) and of the Pods dialog (all, in
    /// trouble, starting): its counts filter the list, as the Overview's counts open it.
    problems_tab: usize,
    pods_tab: usize,
    jobs_tab: usize,
    /// Where the Overview's lists are scrolled, for their scrollbars.
    scrolls: Scrolls,
    /// The tables of the Pods and CronJobs dialogs, made when first opened: the widths given
    /// to their columns stay while the page is open.
    pods_table: Option<Entity<TableState<list_table::ListTable>>>,
    jobs_table: Option<Entity<TableState<list_table::ListTable>>>,
    /// The Sync diff dialog: its tab (all, to update, to create, to delete) and the component
    /// whose details it shows in its place (with a way back, and to the previous and next).
    diff_tab: usize,
    diff_focus: Option<usize>,
    /// Its details' view: each resource's fields (false), or its YAML side by side; and its
    /// noise shown (it is hidden, counted, by default).
    diff_yaml: bool,
    diff_noise: bool,
    /// The Events & logs panel's object and what was read of it, while it is open.
    panel: Option<panel::Panel>,
    /// The Sync popup's own state (its word typed, its options unfolded, its dry run), while
    /// it is open.
    sync_popup: Option<sync_popup::SyncPopup>,
    /// The `Filter by name` box of the list dialog open (Problems, Pods, Jobs): kept across its
    /// tabs, new (empty) each time one opens.
    list_filter: Option<Entity<InputState>>,
}

impl Dashboard {
    fn new(title: String, members: Vec<Key>, tab: usize) -> Self {
        Self {
            title,
            kind: String::new(),
            server: String::new(),
            members,
            tab,
            cards: None,
            failed: None,
            read_for: None,
            loading: false,
            dirty: false,
            updated: None,
            load: Default::default(),
            tick: None,
            open: HashSet::new(),
            sync_open: HashSet::new(),
            example: None,
            range: None,
            compare: None,
            sources_load: Default::default(),
            manifests_load: Default::default(),
            versions: Default::default(),
            view: View::default(),
            details_tab: DetailsTab::default(),
            filters: ViewFilters::default(),
            assistant: crate::assistant::backend().is_some(),
            problems_tab: 0,
            pods_tab: 0,
            jobs_tab: 0,
            scrolls: Scrolls::default(),
            pods_table: None,
            jobs_table: None,
            diff_tab: 0,
            diff_focus: None,
            diff_yaml: false,
            diff_noise: false,
            panel: None,
            sync_popup: None,
            list_filter: None,
        }
    }

    /// Close the comparison, its reads dropped.
    fn close_compare(&mut self) {
        self.compare = None;
        self.sources_load.cancel();
        self.manifests_load.cancel();
    }

    /// The comparison of `from` and `to`, when it is the one open (a result for another is
    /// left).
    fn comparing(&mut self, from: i64, to: i64) -> Option<&mut Compare> {
        self.compare.as_mut().filter(|c| (c.from, c.to) == (from, to))
    }

    fn current(&self) -> Option<&Key> {
        self.members.get(self.tab)
    }

    /// The cards of the tab shown; None while its first read runs.
    fn shown(&self) -> Option<Result<Arc<Cards>, String>> {
        if let Some(tabs) = &self.example {
            return tabs.get(self.tab).map(|(_, c)| Ok(c.clone()));
        }
        let (k, cards) = self.cards.as_ref()?;
        (Some(k) == self.current()).then(|| cards.clone())
    }

    fn is_open(&self, part: &str) -> bool {
        self.open.contains(part)
    }

    /// Take the result of a read of the tab `k`, done at `now`: kept unless another tab is
    /// shown by then (`Stale`). What follows: a read again when its row changed meanwhile
    /// (`Reload`), one in a few seconds while a sync runs (`Tick`), or nothing.
    fn take_read(&mut self, k: Key, cards: Result<Arc<Cards>, String>, now: Timestamp) -> Next {
        if self.current() != Some(&k) {
            return Next::Stale;
        }
        let running =
            cards.as_ref().is_ok_and(|c| c.summary.in_progress || c.last_sync.as_ref().is_some_and(|s| s.running));
        self.loading = false;
        // A failed read, or one of the list's copy only, keeps the cards of this Application
        // read whole before: what's held stays, with why in one line.
        let whole = |c: &Result<Arc<Cards>, String>| c.as_ref().is_ok_and(|c| c.note.is_none());
        let kept = self.cards.as_ref().is_some_and(|(kk, c)| *kk == k && whole(c));
        match &cards {
            Err(e) if kept => self.failed = Some(kept_line(e)),
            Ok(c) if kept && c.note.is_some() => self.failed = c.note.as_deref().map(kept_line),
            _ => {
                self.failed = None;
                self.updated = Some(now);
                self.cards = Some((k, cards));
            }
        }
        if std::mem::take(&mut self.dirty) {
            Next::Reload
        } else if running {
            Next::Tick
        } else {
            Next::Rest
        }
    }
}

/// Whether an object below the Application of `c` is in trouble, as its resource tree says;
/// None when the tree wasn't read. What the list counts for its environment
/// (`ArgoView::tree_bad`).
fn tree_verdict(c: &Cards) -> Option<bool> {
    c.problems.from_tree.then(|| c.state.below.is_some())
}

/// The environment page's verdict: the list's own (`envs::Verdict`) over every Application of
/// the environment (`members`, its tabs), not only the one shown. Each is taken as its row has
/// it (`find`), the one shown (`tab`) from its cards when read (fresher), with what its tree
/// holds in trouble (`tree_bad`, as the list counts it). Gives the tabs counted (one not
/// listed any more is left out) and the verdict over them, in that order.
fn page_verdict<'a>(
    members: &[Key],
    tab: usize,
    shown: Option<&'a Cards>,
    find: impl Fn(&Key) -> Option<&'a argo::Summary>,
    tree_bad: &HashSet<Key>,
) -> (Vec<usize>, envs::Verdict) {
    let mut tabs = Vec::new();
    let mut apps = Vec::new();
    for (i, k) in members.iter().enumerate() {
        let read = shown.filter(|_| i == tab);
        let Some(app) = read.map(|c| &c.summary).or_else(|| find(k)) else { continue };
        let bad = read.and_then(tree_verdict).unwrap_or_else(|| tree_bad.contains(k));
        tabs.push(i);
        apps.push((app, bad));
    }
    (tabs, envs::Verdict::of(apps))
}

/// An Application of the environment `env` as its page names it: under the environment's
/// name, its root (named as it) as the app of apps.
fn tab_label(env: &str, app: &str, several: bool) -> String {
    if app == env && several { format!("{app} (app of apps)") } else { envs::member_label(env, app).to_string() }
}

/// The line over cards kept from an older read, when the last one failed with `why`.
fn kept_line(why: &str) -> String {
    format!("Not read now ({}): shown as last read.", dashboard::first_line(why))
}

/// An Application that makes its environment need a look (`ArgoView::culprits`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Culprit {
    /// Its tab on the page.
    pub tab: usize,
    pub label: String,
    pub tone: Tone,
    /// Why, worst first (`Sync failed`, `Missing`).
    pub why: Vec<String>,
}

impl Culprit {
    /// `workload: Sync failed, Missing`.
    pub fn line(&self) -> String {
        format!("{}: {}", self.label, self.why.join(", "))
    }
}

/// What follows a read of the dashboard (see `Dashboard::take_read`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    Stale,
    Reload,
    Tick,
    Rest,
}

/// Run `then` on the view `after` this long, once its page is on screen: a hidden page waits
/// until it shows again (nothing is read for a page no one sees), instead of skipping it for
/// good. Dropping the task drops it.
fn when_shown<V: 'static>(
    cx: &mut Context<V>,
    after: Duration,
    then: impl FnOnce(&mut V, &mut Context<V>) + 'static,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        let exec = cx.background_executor().clone();
        exec.timer(after).await;
        if crate::app::wait_visible(&this, cx, &exec).await {
            let _ = this.update(cx, then);
        }
    })
}

impl ArgoView {
    /// Open the dashboard of the environment of the Application `k`, on its section.
    pub(super) fn open_dashboard(&mut self, k: &Key, cx: &mut Context<Self>) {
        let Some(rows) = &self.rows else { return };
        let apps = &rows.fleet.apps;
        let Some(ix) = apps.iter().position(|a| a.has_key(k)) else { return };
        let Some(env) = rows.env_of.get(ix).and_then(|&e| rows.envs.get(e)) else { return };
        let members = envs::section_order(env);
        let tab = members.iter().position(|&m| m == ix).unwrap_or(0);
        let mut d = Dashboard::new(env.name.clone(), members.iter().map(|&m| key(&apps[m])).collect(), tab);
        d.kind = rows.types.name(env.kind).to_string();
        d.server = apps[env.root()].server.name();
        self.dashboard = Some(d);
        self.load_dashboard(cx);
    }

    /// Where the environment shown is among those the list keeps (from 0), and how many.
    fn env_position(&self) -> Option<(usize, usize)> {
        let rows = self.rows.as_ref()?;
        let k = self.dashboard.as_ref()?.members.first()?;
        let ix = rows.fleet.apps.iter().position(|a| a.has_key(k))?;
        let e = *rows.env_of.get(ix)?;
        Some((self.env_order.iter().position(|&o| o == e)?, self.env_order.len()))
    }

    /// Open the environment before (`-1`) or after (`1`) the one shown, in the list's order.
    fn step_env(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some((at, n)) = self.env_position() else { return };
        let Some(to) = at.checked_add_signed(by).filter(|&t| t < n) else { return };
        let Some(rows) = &self.rows else { return };
        let Some(env) = rows.envs.get(self.env_order[to]) else { return };
        let k = key(&rows.fleet.apps[env.main]);
        self.open_dashboard(&k, cx);
    }

    pub(super) fn close_dashboard(&mut self, cx: &mut Context<Self>) {
        // Its reads are dropped with it.
        self.dashboard = None;
        cx.notify();
    }

    fn select_dashboard_tab(&mut self, tab: usize, cx: &mut Context<Self>) {
        let Some(d) = &mut self.dashboard else { return };
        if d.tab == tab {
            return;
        }
        d.tab = tab;
        d.failed = None;
        // History's ends are another Application's deployments.
        d.range = None;
        d.open.clear();
        d.sync_open.clear();
        d.close_compare();
        d.tick = None;
        d.dirty = false;
        self.load_dashboard(cx);
        cx.notify();
    }

    fn toggle_part(&mut self, part: String, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dashboard
            && !d.open.remove(&part)
        {
            d.open.insert(part);
        }
        cx.notify();
    }

    /// Read the tab shown, off the UI thread, by Argo CD's API. Its cards are
    /// worked out there too. A result for another tab than the one shown by then is left.
    pub(super) fn load_dashboard(&mut self, cx: &mut Context<Self>) {
        let Some(k) = self.dashboard.as_ref().filter(|d| d.example.is_none()).and_then(|d| d.current().cloned()) else {
            return;
        };
        let Some(a) = self.find(&k).cloned() else {
            if let Some(d) = &mut self.dashboard {
                d.load.cancel();
                d.tick = None;
                (d.loading, d.dirty) = (false, false);
                d.cards = Some((k, Err("This Application is no longer listed.".into())));
            }
            cx.notify();
            return;
        };
        let (ns, name) = (a.app.namespace.clone(), a.app.name.clone());
        let read = api::dashboard(a.server.clone(), ns, name);
        let exec = cx.background_executor().clone();
        let seen_key = k.clone();
        let work = async move {
            let mut read = read.await?;
            let cards = exec.spawn(async move {
                // When the app saw each wave of the last sync (it reads the journal once).
                let started = read.app.pointer("/status/operationState/startedAt").and_then(serde_json::Value::as_str);
                read.journal = started.and_then(|s| argo::journal::op_times(&seen_key, s));
                let seen = dashboard::seen_images(&seen_key, &read.app);
                let mut cards = Cards::of(read, seen.as_deref(), Timestamp::now());
                // Argo CD forgets a failed sync once one succeeds: those this app saw join them.
                cards.history.add_failures(&argo::journal::failures(&seen_key), dashboard::HISTORY_DOTS);
                cards
            });
            Ok::<_, String>(Arc::new(cards.await))
        };
        let Some(d) = &mut self.dashboard else { return };
        (d.loading, d.dirty) = (true, false);
        d.tick = None;
        d.read_for = Some((k.clone(), a.app));
        d.load.spawn(cx, work, move |this, cards: Result<Arc<Cards>, String>, cx| {
            this.dashboard_read(k, cards, cx);
        });
        cx.notify();
    }

    /// A read of the tab `k` ended: show it, unless another tab is shown by then; read it again
    /// when its row changed meanwhile, or in a few seconds while a sync runs.
    fn dashboard_read(&mut self, k: Key, cards: Result<Arc<Cards>, String>, cx: &mut Context<Self>) {
        // What the tree holds in trouble below it counts for its environment on the list.
        if let Some(bad) = cards.as_ref().ok().and_then(|c| tree_verdict(c)) {
            let changed = if bad { self.tree_bad.insert(k.clone()) } else { self.tree_bad.remove(&k) };
            if changed && let Some(rows) = &mut self.rows {
                rows.set_tree_verdicts(&self.tree_bad);
                self.refilter(cx);
            }
        }
        let Some(d) = &mut self.dashboard else { return };
        let next = d.take_read(k, cards, Timestamp::now());
        cx.notify();
        self.ask_versions(cx);
        let Some(d) = &mut self.dashboard else { return };
        match next {
            Next::Stale | Next::Rest => {}
            Next::Reload => self.load_dashboard(cx),
            // A sync running: its steps move without its row changing.
            Next::Tick => d.tick = Some(when_shown(cx, RUNNING_EVERY, Self::load_dashboard)),
        }
    }

    /// The page is no longer shown: the read running is dropped, and the tab is read again once
    /// the page shows (its next rows).
    pub(super) fn dashboard_hidden(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.dashboard.as_mut().filter(|d| d.example.is_none()) else { return };
        d.load.cancel();
        (d.loading, d.dirty) = (false, false);
        d.read_for = None;
        cx.notify();
    }

    /// The page's rows were read again: read the tab shown again when its row changed.
    pub(super) fn dashboard_changed(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.dashboard.as_ref().filter(|d| d.example.is_none()) else { return };
        let Some(k) = d.current().cloned() else { return };
        let now = self.find(&k).map(|a| a.app.clone());
        let before = d.read_for.as_ref().filter(|(rk, _)| *rk == k).map(|(_, s)| s.clone());
        if now.is_none() || now == before {
            return;
        }
        // A read is running: it ends first (a busy Application changes more often than three
        // requests take), then the tab is read again.
        if d.loading {
            if let Some(d) = &mut self.dashboard {
                d.dirty = true;
            }
            return;
        }
        self.load_dashboard(cx);
    }

    /// The read of the manifests rendered at the deployments `from` and `to` of the tab shown:
    /// by Argo CD's API.
    fn manifests_read(&self, spec: u64, from: &Entry, to: &Entry) -> DiffRead {
        let fail = |why: &str| -> DiffRead {
            let why = why.to_string();
            Box::pin(async move { Err(why) })
        };
        let Some(d) = &self.dashboard else { return fail("No dashboard open.") };
        if d.example.is_some() {
            return fail("A made-up example: no manifests are rendered.");
        }
        let (Some(rf), Some(rt)) = (from.revision.clone(), to.revision.clone()) else {
            return fail("A deployment compared has no revision recorded: its manifests can't be rendered.");
        };
        let Some(a) = d.current().and_then(|k| self.find(k)) else {
            return fail("This Application is no longer listed.");
        };
        let (ns, name) = (a.app.namespace.clone(), a.app.name.clone());
        Box::pin(api::manifests_diff(a.server.clone(), ns, name, spec, rf, rt))
    }

    /// Compare the deployments `from` and `to` (ids, the older first) of the tab shown: their
    /// sources, and their manifests read now (each revision's kept once read). Both are worked
    /// out off the UI thread; a newer comparison replaces this one's reads.
    pub(super) fn open_compare(&mut self, from: i64, to: i64, cx: &mut Context<Self>) {
        let Some(Ok(cards)) = self.dashboard.as_ref().and_then(Dashboard::shown) else { return };
        let entry = |id: i64| cards.history.entries.iter().find(|e| e.id == id).cloned();
        let (Some(a), Some(b)) = (entry(from), entry(to)) else { return };
        // Rendered with the Application's sources now: only when they have the shape they had.
        let spec = cards.history.spec;
        let (manifests, notes): (DiffRead, Vec<String>) = match sync_diff::plan(spec, &a, &b) {
            Ok(notes) => (self.manifests_read(spec.hash, &a, &b), notes),
            Err(why) => (Box::pin(async move { Err(why) }), Vec::new()),
        };
        let Some(d) = &mut self.dashboard else { return };
        d.compare =
            Some(Compare { from, to, sources: None, manifests: None, notes, noise: false, open: HashSet::new() });
        let sources = cx.background_executor().spawn(async move {
            let diff = smartdiff::compare_values(&a.sources, &b.sources);
            diff.prepare();
            Arc::new(diff)
        });
        d.sources_load.spawn(cx, sources, move |this: &mut Self, diff, cx| {
            if let Some(c) = this.dashboard.as_mut().and_then(|d| d.comparing(from, to)) {
                c.sources = Some(diff);
                cx.notify();
            }
        });
        d.manifests_load.spawn(cx, manifests, move |this: &mut Self, diff, cx| {
            if let Some(c) = this.dashboard.as_mut().and_then(|d| d.comparing(from, to)) {
                c.manifests = Some(diff);
                cx.notify();
            }
        });
        cx.notify();
    }

    /// The diff of a deployment against the one before: opened, or closed when it is open.
    fn toggle_compare(&mut self, from: i64, to: i64, cx: &mut Context<Self>) {
        let Some(d) = &mut self.dashboard else { return };
        if d.comparing(from, to).is_some() {
            d.close_compare();
            cx.notify();
        } else {
            self.open_compare(from, to, cx);
        }
    }

    /// Pick `id` as History's From (`from`) or To: From stays older than To, the other end
    /// moving next to it when it would not.
    fn pick_end(&mut self, from: bool, id: i64, cx: &mut Context<Self>) {
        let Some(d) = &mut self.dashboard else { return };
        let Some(Ok(c)) = d.shown() else { return };
        let ids: Vec<i64> = c.history.entries.iter().map(|e| e.id).collect();
        let Some((a, b)) = range_of(d.range, &ids) else { return };
        let at = |x: i64| ids.iter().position(|i| *i == x);
        let (Some(i), Some(ia), Some(ib)) = (at(id), at(a), at(b)) else { return };
        d.range = Some(if from {
            if i < ib { (id, b) } else { (id, ids.get(i + 1).copied().unwrap_or(id)) }
        } else if i > ia {
            (a, id)
        } else {
            (i.checked_sub(1).and_then(|j| ids.get(j).copied()).unwrap_or(id), id)
        });
        cx.notify();
    }

    /// Show or hide the noise of the smart diff `at` (`key` None), or unfold or fold the diff of
    /// its resource `key`.
    fn toggle_smart(&mut self, at: DiffAt, key: Option<ObjectKey>, cx: &mut Context<Self>) {
        let Some(d) = &mut self.dashboard else { return };
        let (noise, open) = match at {
            DiffAt::Compare => match d.compare.as_mut() {
                Some(c) => (Some(&mut c.noise), &mut c.open),
                None => return,
            },
        };
        match key {
            None => {
                if let Some(noise) = noise {
                    *noise = !*noise;
                }
            }
            Some(k) => {
                if !open.remove(&k) {
                    open.insert(k);
                }
            }
        }
        cx.notify();
    }

    /// The made-up example of the developer tools: three environments, nothing read.
    #[cfg(feature = "dev")]
    pub fn demo_dashboard(&mut self, cx: &mut Context<Self>) {
        use dashboard::example;
        let now = Timestamp::now();
        // An environment's three Applications, each shown with one of the example's reads.
        let sections = ["workload", "managed-namespace", "shop-prod-acme (app of apps)"];
        let tabs = sections
            .iter()
            .zip([example::ENVIRONMENTS[1], example::ENVIRONMENTS[0], example::ENVIRONMENTS[2]])
            .map(|(name, env)| {
                let mut cards = Cards::of(example::read(env, now), None, now);
                if *name == "workload" {
                    let (nodes, managed) = example_crons(now);
                    cards.nodes.extend(nodes);
                    cards.cron_runs = dashboard::crons::runs_by_cron(&cards.nodes);
                    cards.crons = dashboard::crons::of_managed(&managed, now, &jiff::tz::TimeZone::system());
                }
                (name.to_string(), Arc::new(cards))
            })
            .collect();
        let mut d = Dashboard::new("shop-prod-acme (example, no real data)".into(), Vec::new(), 0);
        d.kind = "prod".into();
        d.server = "argocd.example.com".into();
        d.example = Some(tabs);
        d.updated = Some(now);
        self.dashboard = Some(d);
        cx.notify();
    }

    /// The made-up example on the view `view` (`resources`, `sync`, `history`, `details`;
    /// `all`: the Overview with every part unfolded).
    #[cfg(feature = "dev")]
    pub fn demo_dashboard_view(&mut self, view: &str, cx: &mut Context<Self>) {
        if self.dashboard.as_ref().is_none_or(|d| d.example.is_none()) {
            self.demo_dashboard(cx);
        }
        let Some(d) = &mut self.dashboard else { return };
        d.view = match view {
            "resources" => View::Resources,
            "sync" => View::SyncStatus,
            "history" => View::History,
            "details" => View::Details,
            _ => View::Overview,
        };
        if view == "all" {
            d.open.extend(["images", "deployed"].map(String::from));
        }
        cx.notify();
    }

    /// The made-up example with one of its details open in its dialog: `why`, `diff`
    /// (every component unfolded), `problems`, `pods`, `jobs` (`jobs-failed`: on its Failed
    /// tab), `history`.
    #[cfg(feature = "dev")]
    pub fn demo_dashboard_dialog(&mut self, which: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.dashboard.as_ref().is_none_or(|d| d.example.is_none()) {
            self.demo_dashboard(cx);
        }
        if which == "jobs-failed" {
            self.open_detail_tab(Detail::Jobs, 1, window, cx);
            cx.notify();
            return;
        }
        let detail = match which {
            "diff" => Detail::SyncDiff,
            "problems" => Detail::Problems,
            "pods" => Detail::Pods,
            "jobs" => Detail::Jobs,
            "history" => Detail::History,
            _ => return,
        };
        self.open_detail(detail, window, cx);
        cx.notify();
    }

    /// The made-up example after a selective sync of the workload (two of its resources, by
    /// hand, an hour ago), newer than its newest deployment.
    #[cfg(feature = "dev")]
    pub fn demo_dashboard_selective(&mut self, cx: &mut Context<Self>) {
        self.demo_dashboard(cx);
        let Some(d) = &mut self.dashboard else { return };
        let now = Timestamp::now();
        if let Some((_, cards)) = d.example.as_mut().and_then(|t| t.get_mut(0)) {
            let mut read = dashboard::example::read(dashboard::example::ENVIRONMENTS[1], now);
            let ago = |m: i64| Timestamp::from_second(now.as_second() - m * 60).unwrap_or(now).to_string();
            read.app["status"]["operationState"] = serde_json::json!({
                "phase": "Succeeded",
                "message": "successfully synced (all tasks run)",
                "startedAt": ago(61),
                "finishedAt": ago(60),
                "operation": {
                    "initiatedBy": {"username": "jdoe"},
                    "sync": {"revision": "ebf7503b6f0c4e2a9d8c7b6a5f4e3d2c1b0a9f8e", "syncStrategy": {"apply": {}},
                             "resources": [{"kind": "Deployment", "name": "api"}, {"kind": "ConfigMap", "name": "api-config"}]},
                },
                "syncResult": {"revision": "ebf7503b6f0c4e2a9d8c7b6a5f4e3d2c1b0a9f8e", "resources": [
                    {"kind": "Deployment", "name": "api", "namespace": "shop", "status": "Synced", "message": "deployment.apps/api configured"},
                    {"kind": "ConfigMap", "name": "api-config", "namespace": "shop", "status": "Synced", "message": "configured"},
                ]},
            });
            *cards = Arc::new(Cards::of(read, None, now));
        }
        cx.notify();
    }

    /// The made-up example after a login expired: the tab shown keeps its last read with why in
    /// one line, and the next one is shown as the Applications list has it.
    #[cfg(feature = "dev")]
    pub fn demo_dashboard_expired(&mut self, cx: &mut Context<Self>) {
        self.demo_dashboard(cx);
        let Some(d) = &mut self.dashboard else { return };
        let why = "Argo CD at argocd.example.com doesn't take this token as a login: expired or revoked?";
        d.failed = Some(kept_line(why));
        let now = Timestamp::now();
        if let Some((_, cards)) = d.example.as_mut().and_then(|t| t.get_mut(1)) {
            let app = api::lean(&dashboard::example::read(dashboard::example::ENVIRONMENTS[0], now).app);
            *cards = Arc::new(Cards::of(dashboard::Read::held(app, why), None, now));
        }
        cx.notify();
    }

    // MARK: Rendering

    /// The dashboard: its header, an entry per environment, and the cards of the one shown.
    pub(super) fn dashboard_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(d) = &self.dashboard else { return div().into_any_element() };
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let updated = d.updated.map(|t| {
            let at = t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%H:%M:%S").to_string();
            format!("Updated at {at}")
        });
        let header = h_flex()
            .gap_2()
            .child(
                Button::new("argo-dash-back")
                    .small()
                    .ghost()
                    .icon(Lucide::ArrowLeft)
                    .label("Environments")
                    .on_click(cx.listener(|this, _, _, cx| this.close_dashboard(cx))),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(selectable(d.title.clone())),
            )
            .when(!d.kind.is_empty(), |h| {
                h.child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .child(selectable(d.kind.clone())),
                )
            })
            .when(!d.server.is_empty(), |h| {
                h.child(div().flex_none().text_xs().text_color(muted).child(selectable(d.server.clone())))
            })
            .child(div().flex_1())
            .children(self.env_position().map(|(at, n)| {
                h_flex()
                    .flex_none()
                    .gap_1()
                    .child(
                        Button::new("argo-dash-prev")
                            .small()
                            .ghost()
                            .icon(Lucide::ChevronLeft)
                            .accessibility_label("Previous environment")
                            .disabled(at == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.step_env(-1, cx))),
                    )
                    .child(div().text_xs().text_color(muted).child(selectable(format!("{} / {n}", at + 1))))
                    .child(
                        Button::new("argo-dash-next")
                            .small()
                            .ghost()
                            .icon(Lucide::ChevronRight)
                            .accessibility_label("Next environment")
                            .disabled(at + 1 >= n)
                            .on_click(cx.listener(|this, _, _, cx| this.step_env(1, cx))),
                    )
            }))
            .children(updated.map(|u| div().flex_none().text_xs().text_color(muted).child(selectable(u))))
            // Reads the page again from Argo CD; Refresh in the action bar asks Argo CD to
            // compare with git again.
            .child(
                with_tip("argo-dash-reload-tip", "Reload: read this page again from Argo CD".into()).child(
                    Button::new("argo-dash-refresh")
                        .small()
                        .ghost()
                        .icon(Lucide::RotateCw)
                        .accessibility_label("Reload")
                        .loading(d.loading)
                        .disabled(d.example.is_some())
                        .on_click(cx.listener(|this, _, _, cx| this.load_dashboard(cx))),
                ),
            );
        let environments = self.environments(d, cx);
        let shown = d.shown();
        let shown_cards = shown.as_ref().and_then(|c| c.as_ref().ok()).cloned();
        // Once a frame for the Versions card and Roll back… both (#1258).
        let model = shown_cards.as_deref().map(|c| self.versions_model(d, c));
        let actions = self.action_bar(d, shown_cards.as_deref(), model.as_ref(), cx);
        let body = match (shown, &model) {
            (None, _) => div().p_4().text_color(muted).child(selectable("Reading the Application…")).into_any_element(),
            (Some(Err(e)), _) => div().p_4().text_color(theme.danger).child(selectable(e)).into_any_element(),
            (Some(Ok(cards)), Some(m)) => self.view_body(d, &cards, m, cx),
            // The model is made from these cards: not reached.
            (Some(Ok(_)), None) => div().into_any_element(),
        };
        let failed = d.failed.clone().filter(|_| d.shown().is_some_and(|c| c.is_ok()));
        v_flex()
            .size_full()
            .gap_2()
            .child(header)
            // The page shows the environment's main Application (its workload, first); the
            // others' row only shows when one of them was opened, to go back, or when another
            // one needs a look (the page names it).
            .when(d.tab != 0 || !self.other_culprits(d, shown_cards.as_deref()).is_empty(), |v| v.child(environments))
            .child(actions)
            .children(failed.map(|f| div().text_xs().text_color(theme.warning).child(selectable(f))))
            .child(div().id("argo-dash-body").flex_1().min_h_0().overflow_y_scroll().child(body))
            .into_any_element()
    }

    /// An entry per Application of the environment (its sections: the workload first, the root
    /// last), on more lines when the window is narrow: its state's dot, its name under the
    /// environment's, its sync and health, and where it is read when two would read the same
    /// otherwise. A click shows its cards.
    fn environments(&self, d: &Dashboard, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let entries: Vec<(String, Option<String>, Tone)> = if let Some(tabs) = &d.example {
            tabs.iter().map(|(n, c)| (n.clone(), None, c.state.tone)).collect()
        } else {
            // Two of the same name (another namespace or Argo CD), or several sources: each
            // says where it is read.
            let clash = d.members.iter().any(|k| d.members.iter().filter(|o| o.2 == k.2).count() > 1);
            let sourced = clash || self.several_sources();
            d.members
                .iter()
                .map(|k| {
                    let found = self.find(k);
                    // Its color in the environment's verdict: an object in trouble below it
                    // (its tree, as read) makes it red too.
                    let tone =
                        found.map_or(Tone::Done, |a| envs::MemberVerdict::of(&a.app, self.tree_bad.contains(k)).tone);
                    // Named under the environment (`workload`); its root (named as it) as such.
                    let label = tab_label(&d.title, &k.2, d.members.len() > 1);
                    let state = found.map(|a| format!("{} · {}", a.app.sync, a.app.health));
                    let detail = match (state, found.filter(|_| sourced).map(|a| a.server.name())) {
                        (Some(s), Some(server)) => Some(format!("{s} · {server}")),
                        (s, server) => s.or(server),
                    };
                    (label, detail, tone)
                })
                .collect()
        };
        h_flex().flex_wrap().gap_1().children(entries.into_iter().enumerate().map(|(i, (name, source, tone))| {
            let selected = i == d.tab;
            h_flex()
                .id(("argo-dash-env", i))
                .max_w(px(ENV_MAX))
                .min_w_0()
                .gap_1p5()
                .px_2()
                .py_0p5()
                .rounded_md()
                .border_1()
                .text_sm()
                .cursor_pointer()
                .border_color(if selected { theme.foreground.opacity(0.45) } else { theme.border })
                .when(selected, |h| h.bg(theme.secondary).font_weight(FontWeight::MEDIUM))
                .when(!selected, |h| h.text_color(theme.muted_foreground).hover(|s| s.bg(theme.secondary)))
                .child(div().flex_none().size(px(8.)).rounded_full().bg(tone.color(cx)))
                .child(div().min_w_0().truncate().child(selectable(name)))
                .children(source.map(|s| {
                    div().min_w_0().truncate().text_xs().text_color(theme.muted_foreground).child(selectable(s))
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.select_dashboard_tab(i, cx)))
        }))
    }

    /// A link that unfolds a part of a card, or folds it.
    fn toggle_link(&self, id: &str, part: &str, label: &str, d: &Dashboard, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = d.is_open(part);
        let part = part.to_string();
        link(SharedString::from(format!("argo-dash-{id}")), if open { "hide" } else { label }, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_part(part.clone(), cx)))
    }

    /// The button that opens `detail` in its dialog.
    fn detail_opener(&self, id: &'static str, label: &str, detail: Detail, cx: &mut Context<Self>) -> Button {
        detail_button(id, label).on_click(cx.listener(move |this, _, window, cx| this.open_detail(detail, window, cx)))
    }

    /// The problems, always under the tiles: one line each (status, name, kind, pods, for how
    /// long; why on hover), the worst first; the first few, then `+N more ↗` for all of them
    /// in a dialog. Its header asks the assistant about them all; its foot counts the pods and
    /// opens them. With none, one line: nothing wrong (when that is known), or why it isn't
    /// known.
    fn problems_panel(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> Div {
        let p = &c.problems;
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let known_clean = c.clean_is_known();
        let k = d.current().cloned();
        let reaches = k.as_ref().and_then(|k| self.find(k)).is_some_and(|a| a.on.is_some());
        let tree_unread =
            c.tree_error.clone().filter(|_| !p.from_tree).map(|e| hint("argo-dash-tree-error", "pods unread", e, cx));
        let title =
            || div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(selectable("PROBLEMS"));
        // The environment's verdict: "Nothing wrong" only when none of its Applications needs a
        // look, else which one does (#1269).
        let culprits = self.culprits(d, Some(c));
        if p.rows.is_empty() {
            let line = frame_toned(None, cx).flex_row().w_full().gap_3().items_center().px_4().py_3().child(title());
            if known_clean && !culprits.is_empty() {
                let here = if culprits.iter().any(|x| x.tab == d.tab) {
                    "no pod or resource in trouble"
                } else {
                    "no pod or resource in trouble in this one"
                };
                return line
                    .flex_wrap()
                    .children(self.culprit_lines(d, &culprits, cx))
                    .child(div().text_color(muted).child(selectable(here)));
            }
            if known_clean {
                return line
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_color(theme.success)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(crate::ui::glyph(Lucide::CircleCheck, theme.success).size_4())
                            .child(selectable("Nothing wrong")),
                    )
                    .child(div().text_color(muted).child(selectable("no pod or resource in trouble")))
                    .child(div().flex_1())
                    .children(tree_unread);
            }
            let why = c
                .tree_error
                .clone()
                .or_else(|| c.note.as_ref().map(|n| format!("Not read now ({n})")))
                .unwrap_or_else(|| {
                    "Argo CD keeps no health per resource in the Application, and its resource tree wasn't read".into()
                });
            return line
                .child(div().flex_none().size(px(8.)).rounded_full().bg(muted))
                .child(div().text_color(muted).child(selectable("Problems unknown")))
                .child(hint("argo-dash-problems-why", "why?", format!("{why}."), cx));
        }
        let ask_all = self
            .ask_button("argo-dash-ask-all", d)
            .label("Ask the Assistant")
            .on_click(cx.listener(move |this, _, _, cx| this.ask_environment(None, cx)));
        // A count per severity, the worst first, not a bare total (PatternFly's status and
        // severity); `All N problems ↗` opens them all.
        let all_label = format!("All {}", crate::plural::count(p.rows.len(), "problem"));
        let all = detail_button("argo-dash-problems-all", &all_label)
            .on_click(cx.listener(|this, _, window, cx| this.open_detail_tab(Detail::Problems, 0, window, cx)));
        let broken = p.rows.iter().filter(|r| r.tone == Tone::Bad).count();
        let warnings = p.rows.len() - broken;
        // Each count opens the Problems dialog on its tab (PatternFly: counts that are links).
        let severity = |n: usize, one: &str, many: &str, tone: Tone, icon: Lucide, tab: usize| {
            (n > 0).then(|| {
                h_flex()
                    .id(SharedString::from(format!("argo-dash-problems-tab-{tab}")))
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(tone.color(cx))
                    .child(crate::ui::glyph(icon, tone.color(cx)).size_3p5())
                    .child(div().underline().child(selectable(format!("{n} {}", if n == 1 { one } else { many }))))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_detail_tab(Detail::Problems, tab, window, cx)),
                    )
            })
        };
        let header = h_flex()
            .gap_3()
            .items_center()
            .flex_wrap()
            .pb_1()
            .child(title())
            .children(severity(broken, "broken", "broken", Tone::Bad, Lucide::CircleX, 1))
            .children(severity(warnings, "warning", "warnings", Tone::Busy, Lucide::TriangleAlert, 2))
            .children(tree_unread)
            .child(div().flex_1())
            .child(ask_all)
            .child(all);
        // One row per workload, its other problems under it; the list scrolls inside the card past
        // six rows (no `+N more`), its bar shown.
        let rows: Vec<Stateful<Div>> = group_problems(&p.rows)
            .into_iter()
            .map(|(i, r, also)| self.problem_row(d, i, r, &also, reaches, false, cx))
            .collect();
        let more_below = rows.len() > (PROBLEMS_H / PROBLEM_ROW_H) as usize;
        frame_toned(None, cx).w_full().px_4().py_3().gap_0().child(header).child(Self::problems_head(false, cx)).child(
            overview::scroll_list(
                div().id("argo-dash-problems-list").children(rows),
                &d.scrolls.problems,
                PROBLEMS_H,
                more_below.then_some(PROBLEM_ROW_H),
                cx,
            ),
        )
    }

    /// A line per Application that makes the environment need a look (`culprits`, the first few):
    /// what it is and why, in its color, and a link to show it when it isn't the one shown.
    pub(super) fn culprit_lines(&self, d: &Dashboard, culprits: &[Culprit], cx: &mut Context<Self>) -> Vec<Div> {
        let theme = cx.theme().clone();
        let mut out: Vec<Div> = culprits
            .iter()
            .take(NAMES_SHOWN)
            .map(|x| {
                let color = if x.tone == Tone::Bad { theme.danger } else { theme.warning };
                let icon = if x.tone == Tone::Bad { Lucide::CircleX } else { Lucide::TriangleAlert };
                let tab = x.tab;
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .min_w_0()
                    .text_color(color)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(crate::ui::glyph(icon, color).size_4().flex_none())
                    .child(div().min_w_0().child(selectable(x.line())))
                    .when(tab != d.tab, |h| {
                        h.child(
                            link(SharedString::from(format!("argo-dash-culprit-{tab}")), "show it", cx)
                                .on_click(cx.listener(move |this, _, _, cx| this.select_dashboard_tab(tab, cx))),
                        )
                    })
            })
            .collect();
        if culprits.len() > NAMES_SHOWN {
            let more = culprits.len() - NAMES_SHOWN;
            out.push(div().text_color(theme.muted_foreground).child(selectable(format!("and {more} more"))));
        }
        out
    }

    /// The button asking the assistant: it says on hover what it asks, or why it can't be
    /// asked (no assistant set up), then shows disabled.
    fn ask_button(&self, id: impl Into<ElementId>, d: &Dashboard) -> Button {
        let tip = if d.assistant {
            "Ask the assistant why: it reads the cluster (read-only) and answers with the cause and the fix"
        } else {
            "Set up the assistant first (Settings → Assistant: Claude Code or an API key)"
        };
        Button::new(id)
            .xsmall()
            .outline()
            .icon(Lucide::Sparkles)
            .accessibility_label("Ask the assistant")
            .tooltip(tip)
            .disabled(!d.assistant)
    }

    /// The environment's verdict (`page_verdict`, the list's rule over all its Applications), as
    /// last read: the tabs it counts, and it. In the example, its tabs' cards.
    pub(super) fn env_verdict(&self, d: &Dashboard, shown: Option<&Cards>) -> (Vec<usize>, envs::Verdict) {
        if let Some(tabs) = &d.example {
            let apps = tabs.iter().map(|(_, c)| (&c.summary, tree_verdict(c).unwrap_or(false)));
            return ((0..tabs.len()).collect(), envs::Verdict::of(apps));
        }
        page_verdict(&d.members, d.tab, shown, |k| self.find(k).map(|a| &a.app), &self.tree_bad)
    }

    /// The Applications that make the environment need a look now (`envs::Verdict::culprits`),
    /// the red ones first: each one's tab, name on the page, color, and why.
    pub(super) fn culprits(&self, d: &Dashboard, shown: Option<&Cards>) -> Vec<Culprit> {
        let (tabs, v) = self.env_verdict(d, shown);
        let now = Timestamp::now();
        v.culprits(now)
            .into_iter()
            .map(|at| {
                let tab = tabs[at];
                let name = match &d.example {
                    Some(t) => t.get(tab).map(|(n, _)| n.clone()).unwrap_or_default(),
                    None => d.members.get(tab).map(|k| k.2.clone()).unwrap_or_default(),
                };
                let several = d.example.as_ref().map_or(d.members.len(), Vec::len) > 1;
                let m = v.members[at];
                Culprit {
                    tab,
                    label: tab_label(&d.title, &name, several),
                    tone: m.tone,
                    why: m.why(now).into_iter().map(|(w, _)| w).collect(),
                }
            })
            .collect()
    }

    /// The culprits (`culprits`) other than the Application shown.
    pub(super) fn other_culprits(&self, d: &Dashboard, shown: Option<&Cards>) -> Vec<Culprit> {
        self.culprits(d, shown).into_iter().filter(|c| c.tab != d.tab).collect()
    }

    /// The environment's Applications as last read: each one's row, the one shown from its
    /// cards (`shown`, read whole, so fresher); in the example, its tabs' cards. Borrowed, not
    /// copied: the Sync card asks on every frame (#1258).
    fn env_apps<'a>(&'a self, d: &'a Dashboard, shown: Option<&'a Cards>) -> Vec<Cow<'a, argo::Summary>> {
        if let Some(tabs) = &d.example {
            return tabs
                .iter()
                .map(|(name, c)| {
                    if c.summary.name.is_empty() {
                        let mut app = c.summary.clone();
                        app.name.clone_from(name);
                        Cow::Owned(app)
                    } else {
                        Cow::Borrowed(&c.summary)
                    }
                })
                .collect();
        }
        d.members
            .iter()
            .enumerate()
            .filter_map(|(i, k)| match shown {
                Some(c) if i == d.tab => Some(Cow::Borrowed(&c.summary)),
                _ => self.find(k).map(|a| Cow::Borrowed(&a.app)),
            })
            .collect()
    }

    /// Whether the page offers to ask the assistant about the environment: one of its
    /// Applications is Degraded, `OutOfSync` or Missing, or its sync failed or is stuck, or the
    /// one shown lists problems (`dashboard::worth_asking`).
    pub(super) fn worth_asking(&self, d: &Dashboard, c: &Cards) -> bool {
        let apps = self.env_apps(d, Some(c));
        let apps: Vec<&argo::Summary> = apps.iter().map(AsRef::as_ref).collect();
        let problems: Vec<&Problem> = c.problems.rows.iter().collect();
        dashboard::worth_asking(&apps, &problems, Timestamp::now())
    }

    /// Ask the assistant about the environment, as a pod's Investigate does: its Applications
    /// with their health, sync and last operation, and the problems of the one shown with their
    /// messages; `focus`, the problem of a row (its index), first.
    pub(super) fn ask_environment(&mut self, focus: Option<usize>, cx: &mut Context<Self>) {
        let Some(d) = &self.dashboard else { return };
        let cards = d.shown().and_then(Result::ok);
        let k = d.current();
        let found = k.and_then(|k| self.find(k));
        let application = match (k, &d.example) {
            (Some(k), _) => k.2.clone(),
            (None, Some(tabs)) => tabs.get(d.tab).map_or_else(|| d.title.clone(), |(n, _)| n.clone()),
            (None, None) => d.title.clone(),
        };
        // Where it deploys: as the Details panel says, else as its row does.
        let (cluster, namespace) = match &cards {
            Some(c) => {
                let det = &c.details;
                (if det.cluster.is_empty() { det.server.clone() } else { det.cluster.clone() }, det.namespace.clone())
            }
            None => found.map_or_default(|a| (a.cluster.clone(), a.dest.namespace.clone())),
        };
        let scope = dashboard::AskScope {
            environment: d.title.clone(),
            application,
            cluster,
            namespace,
            context: found.and_then(|a| a.on.clone()),
        };
        let apps = self.env_apps(d, cards.as_deref());
        let apps: Vec<&argo::Summary> = apps.iter().map(AsRef::as_ref).collect();
        let problems: Vec<&Problem> = cards.as_ref().map_or_default(|c| c.problems.rows.iter().collect());
        let focus = focus.and_then(|i| problems.get(i).copied());
        let question = dashboard::environment_question(&scope, &apps, &problems, focus, Timestamp::now());
        cx.emit(super::AskAssistant { question });
    }

    /// A problem in one row of a table (Status, Workload, Pods, Since), as in the mockup: its
    /// status in an icon and words in a box of its color, its name whole (a click opens it,
    /// its events and logs, when a context reaches its cluster) and kind on one line, its
    /// other problems under them, its pods in trouble, for how long, `Events & logs →`. With
    /// `wide` (the Problems dialog), what Argo CD says of it too, and the assistant.
    #[allow(clippy::too_many_arguments)]
    fn problem_row(
        &self,
        d: &Dashboard,
        i: usize,
        r: &Problem,
        also: &[&Problem],
        reaches: bool,
        wide: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let color = r.tone.color(cx);
        let pods = r.pods.map_or_default(|(bad, all)| format!("{bad} of {all}"));
        let since = r
            .since
            .map_or_default(|since| format!("for {}", span_text(Timestamp::now().as_second() - since.as_second())));
        let k = d.current().cloned();
        let open = {
            let (k, res) = (k, r.res.clone());
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                window.close_all_dialogs(cx);
                if let Some(k) = &k {
                    this.open_deployed(k, res.clone(), cx);
                }
            }
        };
        let open_name = open.clone();
        let name = div().id(("argo-dash-problem", i)).min_w_0().truncate().text_base().font_weight(FontWeight::BOLD);
        let name = if reaches {
            name.cursor_pointer()
                .hover(Styled::underline)
                .child(selectable(r.res.name.clone()))
                .on_click(cx.listener(move |this, _, window, cx| open_name(this, window, cx)))
        } else {
            name.child(selectable(r.res.name.clone()))
        };
        let evidence = reaches.then(|| {
            let res = r.res.clone();
            Button::new(("argo-dash-problem-open", i))
                .xsmall()
                .outline()
                .label("Events & logs →")
                .on_click(cx.listener(move |this, _, window, cx| this.open_panel(res.clone(), window, cx)))
        });
        // On every row, the card's and the dialog's: the assistant on this one, with the rest.
        let ask = self.ask_button(("argo-dash-ask", i), d).ghost().on_click(cx.listener(move |this, _, window, cx| {
            window.close_all_dialogs(cx);
            this.ask_environment(Some(i), cx);
        }));
        let icon = match r.tone {
            Tone::Bad => Lucide::CircleX,
            Tone::Busy => Lucide::TriangleAlert,
            _ => Lucide::Info,
        };
        let workload = v_flex()
            .min_w_0()
            .when(wide, |v| v.w(px(PROBLEM_NAME)).flex_none())
            .when(!wide, Styled::flex_1)
            .child(
                h_flex()
                    .items_baseline()
                    .gap_1p5()
                    .min_w_0()
                    .child(name)
                    .child(div().flex_none().text_sm().text_color(muted).child(selectable(r.res.kind.clone()))),
            )
            // Its other problems, one sub-line each: `+ HPA: Degraded`.
            .children(also.iter().map(|o| {
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .text_color(o.tone.color(cx))
                    .child(selectable(format!("+ {}: {}", o.res.kind, o.status)))
            }));
        div()
            .id(("argo-dash-problem-row", i))
            .flex()
            .flex_row()
            .gap_3()
            .items_center()
            .min_w_0()
            .min_h(px(PROBLEM_ROW_H))
            .py_1()
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .w(px(PROBLEM_STATUS))
                    .flex_none()
                    .min_w_0()
                    .gap(px(7.))
                    .px_2p5()
                    .py_1()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(color.opacity(0.3))
                    .bg(color.opacity(0.14))
                    .text_color(color)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(crate::ui::glyph(icon, color).size_3p5().flex_none())
                    .child(div().truncate().child(selectable(r.status.clone()))),
            )
            .child(workload)
            .child(div().w(px(PROBLEM_PODS)).flex_none().child(selectable(pods)))
            .child(div().w(px(PROBLEM_SINCE)).flex_none().text_color(muted).child(selectable(since)))
            .when(wide, |row| {
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(muted)
                        .child(selectable(r.why.clone().unwrap_or_default())),
                )
            })
            .child(h_flex().w(px(PROBLEM_ACTION)).flex_none().gap_1().justify_end().children(evidence).child(ask))
    }

    /// The head of the problems' table: the columns of `problem_row` (with `wide`, what Argo CD
    /// says too).
    fn problems_head(wide: bool, cx: &App) -> Div {
        let muted = cx.theme().muted_foreground;
        let col = |w: f32, text: &str| div().w(px(w)).flex_none().child(selectable(text.to_string()));
        h_flex()
            .gap_3()
            .pb_1()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(muted)
            .child(col(PROBLEM_STATUS, "Status"))
            .child(if wide { col(PROBLEM_NAME, "Workload") } else { div().flex_1().child(selectable("Workload")) })
            .child(col(PROBLEM_PODS, "Pods"))
            .child(col(PROBLEM_SINCE, "Since"))
            .when(wide, |h| h.child(div().flex_1().child(selectable("What Argo CD says"))))
            .child(div().w(px(PROBLEM_ACTION)).flex_none())
    }

    /// "journal": the sync journal of the Application shown, every operation seen of it, even
    /// those Argo CD's history no longer has.
    fn journal_link(&self, id: &'static str, d: &Dashboard, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let name = d.current()?.2.clone();
        Some(
            link(id, "journal", cx)
                .on_click(cx.listener(move |this, _, window, cx| this.open_journal(Some(name.clone()), window, cx))),
        )
    }

    /// The product's images of the Application `k` (see `envs::environments`): those of its
    /// environment whose tags differ between the project's environments or that are named
    /// after the project, and those named after the environment's product (its name's first
    /// word).
    fn own_images(&self, k: &Key) -> HashSet<String> {
        let Some(rows) = &self.rows else { return HashSet::new() };
        let Some(env) = rows.fleet.apps.iter().position(|a| a.has_key(k)).and_then(|i| rows.envs.get(rows.env_of[i]))
        else {
            return HashSet::new();
        };
        let product = env.name.split('-').next().unwrap_or_default();
        env.images
            .iter()
            .filter(|(own, i)| *own || argo::environments::named_after(&i.repo, product))
            .map(|(_, i)| i.repo.clone())
            .collect()
    }

    /// The deployments as dots (a failed sync red), their counts, and `open ↗` for their list
    /// in a dialog; on the History view, the list itself.
    fn history_card(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let h = &c.history;
        let tone = if h.dots.last().is_some_and(|dot| !dot.ok) { Some(Tone::Bad) } else { None };
        let listed = d.view == View::History;
        let open = (!h.dots.is_empty() && !listed)
            .then(|| self.detail_opener("argo-dash-history", "open", Detail::History, cx));
        let journal = self.journal_link("argo-dash-journal-history", d, cx);
        card("History", tone, cx)
            .when(h.dots.is_empty(), |v| {
                v.child(div().text_sm().text_color(muted).child(selectable("No deployment yet.")))
            })
            .child(h_flex().flex_wrap().gap_1().children(
                h.dots.iter().map(|dot| {
                    div().size(px(12.)).rounded_full().bg(if dot.ok { theme.success } else { theme.danger })
                }),
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(muted)
                    .child(selectable(format!("{} succeeded · {} failed", h.succeeded, h.failed)))
                    .children(open)
                    .children(journal),
            )
            .when(listed, |v| v.children(self.history_rows(d, c, cx)))
    }

    /// The deployments, newest first, as a table: their status in an icon and words (the one
    /// running now said so), their number, when (how long ago and the local time, both on the
    /// line), who, the revision; `vs previous →` compares one with the deployment before it,
    /// `Pick` two to compare them (the older is From, the newer To). A failed sync has its row,
    /// though Argo CD's history keeps only what deployed.
    fn history_rows(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> Vec<Div> {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let h = &c.history;
        let mut out = Vec::new();
        out.push(div().text_xs().text_color(muted).child(selectable(
            "Newest first. Argo CD keeps its last deployments; a failed sync is its last operation. \
             Pick two in From and To to compare them, or compare one with the one before.",
        )));
        let newest = h.dots.iter().rev().find(|dot| dot.ok).and_then(|dot| dot.id);
        let ids: Vec<i64> = h.entries.iter().map(|e| e.id).collect();
        let range = range_of(d.range, &ids);
        let zone = utc_label(jiff::tz::TimeZone::system().to_offset(Timestamp::now()).seconds());
        let col = |w: f32, text: String| div().w(px(w)).flex_none().child(selectable(text));
        out.push(
            h_flex()
                .gap_3()
                .pt_1()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(col(34., "From".into()))
                .child(col(26., "To".into()))
                .child(col(150., "Status".into()))
                .child(col(60., "#".into()))
                .child(col(130., format!("When ({zone})")))
                .child(col(130., "By".into()))
                .child(div().flex_1().child(selectable("Deployed"))),
        );
        out.extend(h.dots.iter().rev().map(|dot| {
            // The deployment before this one, to diff against.
            let before = dot.id.and_then(|id| {
                let i = h.entries.iter().position(|e| e.id == id)?;
                Some((h.entries.get(i.checked_sub(1)?)?.id, id))
            });
            let pickable = dot.id.filter(|id| h.entries.iter().any(|e| e.id == *id));
            let (icon, word, color) = if dot.ok {
                (Lucide::CircleCheck, "Deployed", theme.success)
            } else {
                (Lucide::CircleX, "Failed", theme.danger)
            };
            let when = dot.at.map(|t| {
                let local = t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%d/%m %H:%M").to_string();
                (format!("{} ago", k8s::age(t)), local)
            });
            let running_now = dot.ok && dot.id.is_some() && dot.id == newest;
            let end = |from: bool| {
                let on = pickable.is_some() && range.is_some_and(|(a, b)| Some(if from { a } else { b }) == pickable);
                div().w(px(if from { 34. } else { 26. })).flex_none().children(pickable.map(|id| {
                    Radio::new((if from { "argo-hist-from" } else { "argo-hist-to" }, id.unsigned_abs() as usize))
                        .checked(on)
                        .on_click(cx.listener(move |this, _, _, cx| this.pick_end(from, id, cx)))
                }))
            };
            h_flex()
                .gap_3()
                .items_center()
                .py_1p5()
                .border_t_1()
                .border_color(theme.border.opacity(0.6))
                .text_sm()
                .child(end(true))
                .child(end(false))
                .child(
                    v_flex()
                        .w(px(150.))
                        .flex_none()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_1()
                                .text_color(color)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(Icon::new(icon).size_3p5())
                                .child(selectable(word)),
                        )
                        .when(running_now, |v| {
                            v.child(
                                div()
                                    .text_xs()
                                    .px_1p5()
                                    .rounded_md()
                                    .bg(theme.success.opacity(0.14))
                                    .text_color(theme.success)
                                    .child(selectable("running now")),
                            )
                        }),
                )
                .child(
                    div()
                        .w(px(60.))
                        .flex_none()
                        .font_weight(FontWeight::BOLD)
                        .child(selectable(dot.id.map_or_else(|| "—".to_string(), |id| format!("#{id}")))),
                )
                .child(
                    v_flex()
                        .w(px(130.))
                        .flex_none()
                        .children(when.clone().map(|(ago, _)| div().child(selectable(ago))))
                        .children(when.map(|(_, local)| div().text_xs().text_color(muted).child(selectable(local)))),
                )
                .child(div().w(px(130.)).flex_none().truncate().child(selectable(dot.by.clone().unwrap_or_default())))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .child(selectable(short_revision(&dot.revision))),
                )
                .when_some(before, |row, (from, to)| {
                    row.child(
                        Button::new(("argo-dash-hdiff", to.unsigned_abs() as usize))
                            .xsmall()
                            .outline()
                            .label("vs previous →")
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_compare(from, to, cx))),
                    )
                })
        }));
        out
    }

    /// Back from a comparison to the History list.
    fn close_compare_view(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.dashboard {
            d.close_compare();
        }
        cx.notify();
    }
}

/// History's default pair: the two newest deployments (`ids` oldest first).
fn default_range(ids: &[i64]) -> Option<(i64, i64)> {
    match ids {
        [.., a, b] => Some((*a, *b)),
        _ => None,
    }
}

/// History's pair: the one picked while both its deployments are still listed (`ids`, oldest
/// first), else the default one. Argo CD drops its oldest deployments, so a pick can go.
fn range_of(picked: Option<(i64, i64)>, ids: &[i64]) -> Option<(i64, i64)> {
    picked.filter(|(a, b)| ids.contains(a) && ids.contains(b)).or_else(|| default_range(ids))
}

/// The UTC offset of `secs` as History's column says it: `UTC`, `UTC+2`, `UTC-3:30`.
fn utc_label(secs: i32) -> String {
    let sign = if secs < 0 { '-' } else { '+' };
    let abs = secs.unsigned_abs();
    match (abs / 3600, abs % 3600 / 60) {
        (0, 0) => "UTC".to_string(),
        (h, 0) => format!("UTC{sign}{h}"),
        (h, m) => format!("UTC{sign}{h}:{m:02}"),
    }
}

/// The problems by workload, in their order: each workload's first problem, its index, and its
/// other problems (an HPA beside its Deployment), which its row says under its name.
fn group_problems(rows: &[Problem]) -> Vec<(usize, &Problem, Vec<&Problem>)> {
    let mut out: Vec<(usize, &Problem, Vec<&Problem>)> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        match out
            .iter_mut()
            .find(|(_, first, _)| first.res.name == r.res.name && first.res.namespace == r.res.namespace)
        {
            Some((_, _, also)) => also.push(r),
            None => out.push((i, r, Vec::new())),
        }
    }
    out
}

impl ArgoView {
    /// Two deployments compared, full width under the cards: what their sources asked for, then
    /// what Argo CD renders at their revisions (summary first, noise folded, each resource's
    /// diff unfolded on a click).
    fn compare_view(&self, c: &Compare, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let heading = |text: &str| {
            div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(selectable(text.to_uppercase()))
        };
        let note = |text: &str| div().text_xs().text_color(muted).child(selectable(text.to_string()));
        let sources = match &c.sources {
            None => note("Comparing…").into_any_element(),
            Some(s) => match s.resources.first() {
                None => note("Same sources: same revisions, values and parameters.").into_any_element(),
                Some(r) => v_flex()
                    .gap_1()
                    .children(s.groups.iter().map(|g| div().text_sm().child(selectable(g.text()))))
                    .child(lines_block(r.lines(false), (&format!("#{}", c.from), &format!("#{}", c.to)), cx))
                    .into_any_element(),
            },
        };
        let manifests = match &c.manifests {
            None => note("Reading the manifests Argo CD renders at both revisions…").into_any_element(),
            Some(Err(e)) => div().text_xs().text_color(theme.danger).child(selectable(e.clone())).into_any_element(),
            Some(Ok(m)) => self.manifests_view(c, m, cx),
        };
        v_flex()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(selectable(format!("Deployment #{} → #{}", c.from, c.to))),
                    )
                    .child(link("argo-dash-compare-close", "close", cx).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(d) = &mut this.dashboard {
                            d.close_compare();
                        }
                        cx.notify();
                    }))),
            )
            .child(heading("Sources"))
            .child(sources)
            .child(heading("Rendered manifests"))
            .children(c.notes.iter().map(String::as_str).map(note))
            .child(manifests)
            .into_any_element()
    }

    /// The manifests' smart diff of a comparison.
    fn manifests_view(&self, c: &Compare, m: &SmartDiff, cx: &mut Context<Self>) -> AnyElement {
        let (from, to) = (format!("Deployment #{}", c.from), format!("Deployment #{}", c.to));
        let shown = Smart {
            at: DiffAt::Compare,
            intro: Some(
                "Argo CD renders both from the Application's sources as they are now, at each deployment's \
                 revision: a change of its own parameters shows under Sources.",
            ),
            empty: "Same rendered manifests at both revisions.",
            same: m.unchanged,
            noise: c.noise,
            open: &c.open,
            sides: (&from, &to),
        };
        self.smart_view(&shown, m, cx)
    }

    /// A smart diff: the summary (each change once, with where, images first), the noise hidden
    /// and counted, then a row per resource with what changes in it, that unfolds its diff.
    fn smart_view(&self, v: &Smart, m: &SmartDiff, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let at = v.at;
        let noise = m.noise();
        let empty = if m.is_empty() {
            Some(v.empty)
        } else if m.groups.is_empty() {
            Some("Only noise changed.")
        } else {
            None
        };
        let by_rule: Vec<String> = m.noise_by_rule().iter().take(4).map(|(r, n)| format!("{r} {n}")).collect();
        let noise_line = format!(
            "{} {} ({})",
            crate::plural::count(noise, "noise change"),
            if v.noise { "shown" } else { "hidden" },
            by_rule.join(", ")
        );
        let rows: Vec<&ResourceChange> = m.resources.iter().filter(|r| v.noise || !r.facts.is_empty()).collect();
        let more_rows = rows.len().saturating_sub(ROWS_SHOWN);
        // Each change in a line with where: the changes grouped across resources, else the
        // diff's own groups.
        let groups: Vec<(String, String)> = m.groups.iter().map(|g| (g.text(), names(&g.resources))).collect();
        let more_groups = groups.len().saturating_sub(GROUPS_SHOWN);
        let changed = m.resources.iter().filter(|r| !r.facts.is_empty()).count();
        let counts = format!(
            "{} changed, {} the same or noise only",
            crate::plural::count(changed, "resource"),
            v.same + m.resources.len() - changed
        );
        v_flex()
            .gap_1()
            .children(v.intro.map(|i| div().text_xs().text_color(muted).child(selectable(i))))
            .children(empty.map(|e| div().text_sm().text_color(muted).child(selectable(e))))
            .children(groups.into_iter().take(GROUPS_SHOWN).map(|(text, names)| {
                h_flex()
                    .gap_2()
                    .child(div().text_sm().child(selectable(text)))
                    .child(div().text_xs().text_color(muted).child(selectable(names)))
            }))
            .when(more_groups > 0, |v| {
                v.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(selectable(format!("… {} more", crate::plural::count(more_groups, "change")))),
                )
            })
            .when(!m.is_empty(), |v| v.child(div().text_xs().text_color(muted).child(selectable(counts))))
            .when(noise > 0, |w| {
                w.child(
                    h_flex().gap_2().text_xs().text_color(muted).child(selectable(noise_line)).child(
                        link(
                            SharedString::from(format!("{}-noise", at.id())),
                            if v.noise { "hide" } else { "show" },
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_smart(at, None, cx))),
                    ),
                )
            })
            .children(rows.into_iter().take(ROWS_SHOWN).enumerate().map(|(i, r)| {
                let open = v.open.contains(&r.key);
                let key = r.key.clone();
                // Images first.
                let mut facts: Vec<&smartdiff::Fact> = r.facts.iter().collect();
                facts.sort_by_key(|f| f.rank());
                let mut what: Vec<String> = facts.iter().take(3).map(|f| f.text()).collect();
                if r.facts.len() > 3 {
                    what.push(format!("+{} more", r.facts.len() - 3));
                }
                if r.facts.is_empty() {
                    what.push(format!("noise only ({})", r.noise.len()));
                }
                let label = format!("{} {}", if open { "▾" } else { "▸" }, r.key.label());
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .text_xs()
                            .child(link(SharedString::from(format!("{}-res-{i}", at.id())), &label, cx).on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_smart(at, Some(key.clone()), cx)),
                            ))
                            .child(div().text_color(muted).child(selectable(what.join("; ")))),
                    )
                    .when(open, |w| w.child(lines_block(r.lines(v.noise), v.sides, cx)))
            }))
            .when(more_rows > 0, |v| {
                v.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(selectable(format!("… {} more", crate::plural::count(more_rows, "resource")))),
                )
            })
            .into_any_element()
    }
}

/// A smart diff as shown (see `ArgoView::smart_view`).
struct Smart<'a> {
    at: DiffAt,
    intro: Option<&'static str>,
    /// Said when nothing differs.
    empty: &'static str,
    /// Resources the same on both sides, beside those the diff holds.
    same: usize,
    noise: bool,
    open: &'a HashSet<ObjectKey>,
    /// The two sides compared, as named over their columns.
    sides: (&'a str, &'a str),
}

/// Some resources by kind and name, the first few.
fn names(keys: &[ObjectKey]) -> String {
    let mut out: Vec<String> = keys.iter().take(NAMES_SHOWN).map(|k| format!("{} {}", k.kind, k.name)).collect();
    if keys.len() > NAMES_SHOWN {
        out.push(format!("+{} more", keys.len() - NAMES_SHOWN));
    }
    out.join(", ")
}

/// A diff's lines in two aligned columns, `sides` (before, after) named at their top; at most
/// `DIFF_LINES`, then how many more.
pub(super) fn lines_block(lines: &[crate::history::DiffLine], sides: (&str, &str), cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    if lines.is_empty() {
        return v_flex()
            .child(div().text_xs().text_color(muted).child(selectable("No line differs once noise is hidden.")));
    }
    let more = lines.len().saturating_sub(DIFF_LINES);
    v_flex().gap_0p5().child(columns::block(&lines[..lines.len().min(DIFF_LINES)], sides, cx)).when(more > 0, |v| {
        v.child(
            div()
                .text_xs()
                .text_color(muted)
                .child(selectable(format!("… {} more", crate::plural::count(more, "line")))),
        )
    })
}

/// Something with `tip` shown on hover.
fn with_tip(id: impl Into<ElementId>, tip: String) -> Stateful<Div> {
    let tip = SharedString::from(tip);
    div().id(id).hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx))
}

/// A few muted words that say more on hover.
fn hint(id: impl Into<ElementId>, text: &str, tip: String, cx: &App) -> Stateful<Div> {
    with_tip(id, tip)
        .flex_none()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .underline()
        .text_decoration_color(cx.theme().muted_foreground.opacity(0.5))
        .child(selectable(text.to_string()))
}

/// A card's box on the card color, as in the mockup, its background tinted by `tone` when it
/// says something is right or wrong.
fn frame_toned(tone: Option<Tone>, cx: &App) -> Div {
    frame_tinted(tone.filter(|t| *t != Tone::Done).map(|t| t.color(cx)), cx)
}

/// A card's box on the card color, tinted by `color` as in the mockup: mixed into the card
/// (8%, 12% in the dark theme) and into the border (40%).
fn frame_tinted(color: Option<Hsla>, cx: &App) -> Div {
    let theme = cx.theme();
    let card = crate::app::card_bg(cx);
    let tint = if theme.is_dark() { 0.12 } else { 0.08 };
    v_flex()
        .min_w_0()
        .gap_1p5()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(color.map_or(theme.border, |c| theme.border.blend(c.opacity(0.4))))
        .bg(color.map_or(card, |c| card.blend(c.opacity(tint))))
}

/// A tone in the mockup's colors: what is under way (a sync, a run, a pod starting) blue,
/// apart from amber (something to look at); the others as everywhere in the app.
fn run_color(tone: Tone, cx: &App) -> Hsla {
    if tone == Tone::Busy { cx.theme().blue } else { tone.color(cx) }
}

/// A card's box, untinted.
fn frame(cx: &App) -> Div {
    frame_toned(None, cx)
}

/// A card: its title, its background tinted by `tone`.
fn card(title: &str, tone: Option<Tone>, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    frame_toned(tone, cx).child(
        div()
            .truncate()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(muted)
            .child(selectable(title.to_uppercase())),
    )
}

/// A status in its tone, boxed.
pub(super) fn chip(text: &str, tone: Tone, cx: &App) -> Div {
    let color = tone.color(cx);
    div()
        .flex_none()
        .px_1p5()
        .rounded_md()
        .text_xs()
        .text_color(color)
        .bg(color.opacity(0.12))
        .child(selectable(text.to_string()))
}

/// A word that does something when clicked.
pub(super) fn link(id: impl Into<ElementId>, text: &str, cx: &App) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .text_xs()
        .text_color(cx.theme().blue)
        .cursor_pointer()
        .hover(Styled::underline)
        .child(selectable(text.to_string()))
}

/// The made-up example's CronJobs, the runs the cluster keeps of them, and their live state
/// as Argo CD's managed resources give it: one whose last run failed, one running, one that
/// missed its runs, one suspended, two fine (the developer tools' example; nothing is read).
#[cfg(feature = "dev")]
fn example_crons(now: Timestamp) -> (Vec<dashboard::Node>, serde_json::Value) {
    use crate::cron::Cron;
    use crate::k8s::argo::dashboard::{Category, Node};
    use crate::k8s::argo::diagnosis::Res;
    let at = |t: Timestamp| t.to_string();
    let node = |kind: &str, name: &str, health: &str, tone: Tone, message: &str, created: Option<Timestamp>| Node {
        res: Res {
            group: "batch".into(),
            kind: kind.into(),
            namespace: "shop".into(),
            name: name.into(),
            version: "v1".into(),
        },
        category: Category::Jobs,
        health: Some(health.into()),
        tone,
        message: (!message.is_empty()).then(|| message.to_string()),
        pods: None,
        created,
        problem: None,
    };
    // The last times `schedule` fired before `now`, the latest first.
    let fired = |schedule: &str| {
        let cron = Cron::parse(schedule).expect("the example's schedules read");
        let mut at = now.to_zoned_datetime(jiff::tz::TimeZone::UTC);
        let mut out = Vec::new();
        for _ in 0..6 {
            let Some(before) = cron.prev_before(&at) else { break };
            out.push(before.timestamp());
            at = before;
        }
        out
    };
    let (mut nodes, mut items) = (Vec::new(), Vec::new());
    // name, schedule, runs (G done, B failed, Y running), its health, runs skipped (late),
    // suspended.
    for (cron, schedule, runs, health, tone, message, skipped, suspend) in [
        (
            "crawl-nightly",
            "30 2 * * *",
            "GGGB",
            "Degraded",
            Tone::Bad,
            "Job has reached the specified backoff limit",
            0,
            false,
        ),
        ("report-hourly", "25 * * * *", "GGGY", "Progressing", Tone::Busy, "", 0, false),
        ("prices-sync", "0 6 * * *", "GGG", "Healthy", Tone::Good, "", 2, false),
        ("spider-stats", "0 3 * * *", "GGG", "Healthy", Tone::Good, "", 4, true),
        ("cleanup-sessions", "*/15 * * * *", "GGG", "Healthy", Tone::Good, "", 0, false),
        ("export-invoices", "0 4 * * 1-5", "GGG", "Healthy", Tone::Good, "", 0, false),
    ] {
        let times = fired(schedule);
        let last = times.get(skipped).copied();
        nodes.push(node("CronJob", cron, health, tone, message, None));
        let n = runs.len();
        for (i, r) in runs.chars().enumerate() {
            let (h, t) = match r {
                'B' => ("Degraded", Tone::Bad),
                'Y' => ("Progressing", Tone::Busy),
                _ => ("Healthy", Tone::Good),
            };
            let created = times.get(skipped + n - 1 - i).copied();
            nodes.push(node("Job", &format!("{cron}-2911{:02}", 10 + i), h, t, "", created));
        }
        let live = serde_json::json!({"apiVersion": "batch/v1", "kind": "CronJob",
            "metadata": {"name": cron, "namespace": "shop", "creationTimestamp": "2026-01-05T09:00:00Z"},
            "spec": {"schedule": schedule, "suspend": suspend},
            "status": {"lastScheduleTime": last.map(at), "lastSuccessfulTime": last.map(at)}});
        items.push(serde_json::json!({"group": "batch", "kind": "CronJob", "namespace": "shop", "name": cron,
            "liveState": live.to_string(), "targetState": live.to_string()}));
    }
    (nodes, serde_json::json!({"items": items}))
}

/// What the developer tools' Argo CD timings read of the environment page and open on it
/// (see `super::bench`).
#[cfg(feature = "dev")]
impl ArgoView {
    pub(super) fn dashboard_bench(&self) -> Option<super::bench::EnvState> {
        let d = self.dashboard.as_ref()?;
        Some(super::bench::EnvState {
            cards: d.shown().map(|c| c.is_ok()),
            loading: d.loading,
            versions: d.versions.busy(),
        })
    }

    pub(super) fn sync_popup_bench(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_sync_popup(window, cx);
    }

    pub(super) fn detail_bench(&mut self, which: &str, window: &mut Window, cx: &mut Context<Self>) {
        let detail = match which {
            "diff" => Detail::SyncDiff,
            "jobs" => Detail::Jobs,
            "problems" => Detail::Problems,
            "pods" => Detail::Pods,
            _ => Detail::History,
        };
        self.open_detail(detail, window, cx);
    }
}

// View tests need the toolkit's test support, which the `dev` feature turns on.
#[cfg(all(test, feature = "dev"))]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::{AppContext as _, Context, Task, TestAppContext};
    use jiff::Timestamp;

    use super::{Dashboard, Next, when_shown};
    use crate::k8s::argo::dashboard::{Cards, example};

    fn key(name: &str) -> super::Key {
        ("argocd.example.com".into(), "argocd".into(), name.into())
    }

    fn cards(env: &str) -> Arc<Cards> {
        let now = Timestamp::now();
        Arc::new(Cards::of(example::read(env, now), None, now))
    }

    /// A read of a tab left before it ended is dropped; the tab shown keeps its own.
    #[test]
    fn a_read_of_another_tab_is_dropped() {
        let mut d = Dashboard::new("shop".into(), vec![key("example-staging"), key("example-prod")], 1);
        d.loading = true;
        assert_eq!(d.take_read(key("example-staging"), Ok(cards("example-staging")), Timestamp::now()), Next::Stale);
        assert!(d.shown().is_none() && d.loading, "nothing shown, the tab's own read still runs");
        assert_eq!(d.take_read(key("example-prod"), Ok(cards("example-prod")), Timestamp::now()), Next::Rest);
        assert!(d.shown().is_some_and(|c| c.is_ok_and(|c| c.summary.name == "example-prod")));
        assert!(!d.loading);
    }

    /// A row that changed during a read reads again once it ends; a sync running ticks.
    #[test]
    fn what_follows_a_read() {
        let mut d = Dashboard::new("shop".into(), vec![key("example-staging")], 0);
        d.dirty = true;
        assert_eq!(d.take_read(key("example-staging"), Ok(cards("example-staging")), Timestamp::now()), Next::Reload);
        assert!(!d.dirty);
        let mut running = (*cards("example-staging")).clone();
        running.summary.in_progress = true;
        assert_eq!(d.take_read(key("example-staging"), Ok(Arc::new(running)), Timestamp::now()), Next::Tick);
        assert_eq!(d.take_read(key("example-staging"), Err("down".into()), Timestamp::now()), Next::Rest);
    }

    /// A read that fails, or gives only the list's copy, keeps the cards read whole before,
    /// with why in one line; the next read whole replaces them. With nothing read whole before,
    /// the list's copy is shown, and an error is the error.
    #[test]
    fn a_failed_read_keeps_what_was_read() {
        let k = key("example-prod");
        let mut d = Dashboard::new("shop".into(), vec![k.clone()], 0);
        let held = || {
            let app = example::read("example-prod", Timestamp::now()).app;
            let read = crate::k8s::argo::dashboard::Read::held(app, "401 Unauthorized\nmore detail");
            Arc::new(Cards::of(read, None, Timestamp::now()))
        };
        d.take_read(k.clone(), Ok(held()), Timestamp::now());
        assert!(d.shown().is_some_and(|c| c.is_ok_and(|c| c.note.as_deref() == Some("401 Unauthorized"))));
        assert!(d.failed.is_none(), "the list's copy says why itself");
        d.take_read(k.clone(), Ok(cards("example-prod")), Timestamp::now());
        assert!(d.shown().is_some_and(|c| c.is_ok_and(|c| c.note.is_none())) && d.failed.is_none());
        d.take_read(k.clone(), Err("token expired\nat …".into()), Timestamp::now());
        assert!(d.shown().is_some_and(|c| c.is_ok_and(|c| c.note.is_none())), "kept");
        assert_eq!(d.failed.as_deref(), Some("Not read now (token expired): shown as last read."));
        d.take_read(k.clone(), Ok(held()), Timestamp::now());
        assert!(d.shown().is_some_and(|c| c.is_ok_and(|c| c.note.is_none())), "kept over the list's copy");
        assert_eq!(d.failed.as_deref(), Some("Not read now (401 Unauthorized): shown as last read."));
        d.take_read(k.clone(), Ok(cards("example-prod")), Timestamp::now());
        assert!(d.failed.is_none());
        let mut other = Dashboard::new("shop".into(), vec![k.clone()], 0);
        other.take_read(k, Err("down".into()), Timestamp::now());
        assert!(other.shown().is_some_and(|c| c.is_err()) && other.failed.is_none());
    }

    #[derive(Default)]
    struct Page {
        reads: usize,
        tick: Option<Task<()>>,
    }

    impl Page {
        fn read(&mut self, _: &mut Context<Self>) {
            self.reads += 1;
        }
    }

    /// The re-read while a sync runs waits for a hidden page to show, rather than being lost.
    #[gpui_kit::test]
    fn a_tick_waits_for_the_page_to_show(cx: &mut TestAppContext) {
        let page = cx.new(|_| Page::default());
        page.update(cx, |p, cx| p.tick = Some(when_shown(cx, Duration::from_secs(3), Page::read)));
        cx.executor().advance_clock(Duration::from_secs(10));
        cx.run_until_parked();
        assert_eq!(page.read_with(cx, |p, _| p.reads), 0, "hidden: not read");
        let id = page.entity_id();
        cx.update(|cx| crate::app::show_for_test(cx, id, true));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(page.read_with(cx, |p, _| p.reads), 1, "shown: read once");
        // Dropped before its time: nothing.
        page.update(cx, |p, cx| p.tick = Some(when_shown(cx, Duration::from_secs(3), Page::read)));
        page.update(cx, |p, _| p.tick = None);
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(page.read_with(cx, |p, _| p.reads), 1);
        cx.update(|cx| crate::app::show_for_test(cx, id, false));
    }
}

// Tests of plain functions, which run without the `dev` feature.
#[cfg(test)]
mod history_tests {
    use super::{range_of, utc_label};

    #[test]
    fn history_falls_back_to_the_two_newest_when_a_pick_is_gone() {
        let ids = [3, 4, 5, 6];
        assert_eq!(range_of(None, &ids), Some((5, 6)));
        assert_eq!(range_of(Some((3, 5)), &ids), Some((3, 5)));
        // Another Application's deployments, or ones Argo CD dropped.
        assert_eq!(range_of(Some((1, 5)), &ids), Some((5, 6)));
        assert_eq!(range_of(Some((3, 9)), &ids), Some((5, 6)));
        assert_eq!(range_of(Some((3, 5)), &[7]), None);
    }

    #[test]
    fn the_utc_offset_reads_with_its_sign_then_its_size() {
        assert_eq!(utc_label(0), "UTC");
        assert_eq!(utc_label(7200), "UTC+2");
        assert_eq!(utc_label(-18000), "UTC-5");
        assert_eq!(utc_label(19800), "UTC+5:30");
        assert_eq!(utc_label(-12600), "UTC-3:30");
        assert_eq!(utc_label(-1800), "UTC-0:30");
    }
}

// The environment's verdict on its page and on the list (#1269): plain functions, which run
// without the `dev` feature.
#[cfg(test)]
mod verdict_tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use proptest::prelude::*;
    use serde_json::{Value, json};

    use super::super::envs;
    use super::super::{Key, Rows, key};
    use super::{Cards, page_verdict};
    use crate::k8s::argo::environments::EnvTypes;
    use crate::k8s::argo::{self, ApiRead, Summary, api, dashboard::Read};
    use crate::status::Tone;

    /// An Application: its sync, health, last operation's phase (none when empty), auto-sync,
    /// and the app of apps that made it.
    fn app(name: &str, parent: Option<&str>, sync: &str, health: &str, phase: &str, automated: bool) -> Value {
        let mut v = json!({
            "metadata": {"name": name, "namespace": "argocd"},
            "spec": {"project": "shop", "destination": {"name": "in-cluster", "namespace": "shop"}},
            "status": {"sync": {"status": sync}, "health": {"status": health}},
        });
        if !phase.is_empty() {
            v["status"]["operationState"] = json!({"phase": phase, "message": "it went this way"});
        }
        if automated {
            v["spec"]["syncPolicy"] = json!({"automated": {}});
        }
        if let Some(p) = parent {
            v["metadata"]["annotations"] =
                json!({argo::TRACKING_ID: format!("{p}:argoproj.io/Application:argocd/{name}")});
        }
        v
    }

    fn rows(apps: Vec<Value>) -> Rows {
        let endpoint = Arc::new(api::Endpoint {
            server: argo::server::Server::parse("https://argocd.example.com").expect("a valid address"),
            cli_context: None,
            in_settings: true,
            insecure: false,
            login: Err("a made-up example".into()),
            on: true,
            settings_token: false,
            renewable: false,
            cli: None,
            cli_renews: false,
        });
        let mut state = api::FeedState { listed: true, live: true, ..Default::default() };
        for v in apps {
            let a = Arc::new(api::ApiApp { summary: Summary::of(&v), value: v });
            state.apps.insert((a.summary.namespace.clone(), a.summary.name.clone()), a);
        }
        let fleet = argo::from_api(vec![ApiRead { endpoint, state }], &[], &[]);
        let now = jiff::Timestamp::now();
        Rows::new(fleet, Arc::new(EnvTypes::default()), &mut argo::windows::Planner::new(now))
    }

    /// The tabs of the environment `e`'s page, as `open_dashboard` makes them.
    fn tabs(rows: &Rows, e: usize) -> Vec<Key> {
        envs::section_order(&rows.envs[e]).into_iter().map(|m| key(&rows.fleet.apps[m])).collect()
    }

    /// The page's verdict on the environment `e`, its tab `tab` shown (`shown`: its cards).
    fn page(
        rows: &Rows,
        e: usize,
        tab: usize,
        shown: Option<&Cards>,
        bad: &HashSet<Key>,
    ) -> (Vec<usize>, envs::Verdict) {
        let find = |k: &Key| rows.fleet.apps.iter().find(|a| a.has_key(k)).map(|a| &a.app);
        page_verdict(&tabs(rows, e), tab, shown, find, bad)
    }

    /// The cards of `app` read from its status only (no tree, no diff).
    fn cards(app: Value) -> Cards {
        let read = Read {
            app,
            tree: None,
            diff: None,
            managed: None,
            commits: Vec::new(),
            note: None,
            journal: None,
            hook_jobs: Default::default(),
        };
        Cards::of(read, None, jiff::Timestamp::now())
    }

    /// The issue's environment: its app of apps Synced and Healthy, its workload (the page's
    /// first tab) Synced and Healthy, and another child whose last sync Failed, `OutOfSync` and
    /// Missing. Its page opened on the workload read only that one's cards, and said Synced
    /// and Nothing wrong while its row on the list said Sync failed. The page's verdict is the
    /// list's now, and names the child.
    #[test]
    fn a_failed_child_makes_the_page_as_red_as_the_row() {
        let mut workload = app("shop-prod-workload", Some("shop-prod"), "Synced", "Healthy", "Succeeded", true);
        workload["status"]["summary"] = json!({"images": ["registry.example.com/shop/api:1.0"]});
        let failed = app("shop-prod-jobs", Some("shop-prod"), "OutOfSync", "Missing", "Failed", true);
        let rows = rows(vec![app("shop-prod", None, "Synced", "Healthy", "Succeeded", true), workload.clone(), failed]);
        let now = jiff::Timestamp::now();
        let e = rows.envs.iter().position(|e| e.name == "shop-prod").expect("the environment");
        let env = &rows.envs[e];
        assert_eq!(env.tone(), Tone::Bad, "the row is red");
        assert!(env.state.needs_look(now));
        let tabs = tabs(&rows, e);
        assert_eq!(tabs[0].2, "shop-prod-workload", "the page opens on the workload, which is fine");
        // Shown from its row, or from its cards as read.
        let shown = cards(workload);
        for shown in [None, Some(&shown)] {
            let (at, v) = page(&rows, e, 0, shown, &HashSet::new());
            assert_eq!(v.tone, Tone::Bad, "the page is red too");
            assert!(v.state.needs_look(now));
            let culprits = v.culprits(now);
            assert_eq!(culprits.len(), 1, "{culprits:?}");
            assert_eq!(tabs[at[culprits[0]]].2, "shop-prod-jobs", "it names the child that failed");
            let why = v.members[culprits[0]].why(now);
            let why: Vec<&str> = why.iter().map(|(w, _)| w.as_str()).collect();
            assert_eq!(why, ["Sync failed", "Missing", "Out of sync, auto-sync on"]);
        }
    }

    /// The common case: one Application, Synced and Healthy, stays green with nothing named.
    #[test]
    fn a_lone_healthy_application_stays_green() {
        let rows = rows(vec![app("shop-prod", None, "Synced", "Healthy", "Succeeded", true)]);
        let now = jiff::Timestamp::now();
        assert_eq!(rows.envs[0].tone(), Tone::Good);
        let (_, v) = page(&rows, 0, 0, None, &HashSet::new());
        assert_eq!(v.tone, Tone::Good);
        assert!(v.culprits(now).is_empty() && !v.state.needs_look(now));
        // Out of sync and Missing with auto-sync off is how one synced by hand waits.
        let rows = rows_by_hand();
        let (_, v) = page(&rows, 0, 0, None, &HashSet::new());
        assert!(v.culprits(now).is_empty() && v.tone != Tone::Bad);
    }

    fn rows_by_hand() -> Rows {
        rows(vec![app("shop-prod", None, "OutOfSync", "Missing", "", false)])
    }

    /// How bad a color is: green, grey, amber, red.
    fn rank(t: Tone) -> u8 {
        match t {
            Tone::Good => 0,
            Tone::Busy => 2,
            Tone::Bad => 3,
            _ => 1,
        }
    }

    const SYNCS: [&str; 3] = ["Synced", "OutOfSync", "Unknown"];
    const HEALTHS: [&str; 6] = ["Healthy", "Progressing", "Degraded", "Missing", "Suspended", "Unknown"];
    const PHASES: [&str; 6] = ["", "Succeeded", "Failed", "Error", "Running", "Terminating"];

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// For any states of an environment's Applications (and objects in trouble below
        /// them), its page and its row on the list come to the same verdict, whichever tab is
        /// shown, never better than its worst Application; it names a culprit exactly when it
        /// needs a look.
        #[test]
        fn the_page_and_the_list_agree(
            members in prop::collection::vec(
                (0..SYNCS.len(), 0..HEALTHS.len(), 0..PHASES.len(), any::<bool>(), any::<bool>()),
                1..6,
            ),
            tab in 0usize..6,
        ) {
            let mut apps = Vec::new();
            for (i, (s, h, p, auto, _)) in members.iter().enumerate() {
                let (name, parent) = if i == 0 { ("shop-prod".to_string(), None) } else { (format!("shop-prod-c{i}"), Some("shop-prod")) };
                apps.push(app(&name, parent, SYNCS[*s], HEALTHS[*h], PHASES[*p], *auto));
            }
            let mut rows = rows(apps);
            let bad: HashSet<Key> = rows
                .fleet
                .apps
                .iter()
                .filter(|a| {
                    let i = if a.app.name == "shop-prod" { 0 } else { a.app.name.trim_start_matches("shop-prod-c").parse().unwrap_or(0) };
                    members[i].4
                })
                .map(key)
                .collect();
            rows.set_tree_verdicts(&bad);
            let now = jiff::Timestamp::now();
            prop_assert_eq!(rows.envs.len(), 1);
            let env = &rows.envs[0];
            let tab = tab % env.members.len();
            let (_, v) = page(&rows, 0, tab, None, &bad);
            prop_assert_eq!(v.tone, env.tone());
            prop_assert_eq!(v.state.needs_look(now), env.state.needs_look(now));
            prop_assert_eq!(v.state, env.state);
            prop_assert_eq!(v.culprits(now).is_empty(), !env.state.needs_look(now));
            for a in &rows.fleet.apps {
                let worst = if bad.contains(&key(a)) { Tone::Bad } else { argo::attention(&a.app) };
                prop_assert!(rank(v.tone) >= rank(worst), "{:?} is better than {:?} of {}", v.tone, worst, a.app.name);
                let l = argo::Look::of(&a.app);
                prop_assert!(!l.needs_a_look(now) || v.state.needs_look(now));
            }
        }
    }
}
