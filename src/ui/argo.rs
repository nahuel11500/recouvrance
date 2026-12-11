//! The Argo CD page: the environments of the Argo CD API servers (the argocd CLI's, and those
//! set in Settings → Argo CD), a row each (an app of apps and the Applications it made, see
//! `k8s::argo::environments`), grouped by project then type (prod, staging…), with what is
//! wrong, the images they run, their last sync and where they deploy (see `envs`). A row
//! unfolds its Applications. Opening one shows the dashboard of its service, a tab per
//! environment (see `dashboard`); a menu opens it in Argo CD's web UI, refreshes or syncs it. Applications picked together (`grouped`) are diffed at once, the same change in
//! several of them shown once, or synced at once (`sync`). Every operation seen is kept in a
//! local journal (`journal`).
//!
//! Argo CD is read only by its API: each server's Applications are kept live from Argo CD's
//! stream (see `k8s::argo::api`), which stops while no window shows the page.

use crate::ui::selectable::selectable;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use kube::Client;

use crate::details::{ArgoAction, OpenOn, confirm_api_action};
use crate::k8s;
use crate::k8s::argo::diagnosis::Res;
use crate::k8s::argo::environments::EnvTypes;
use crate::k8s::argo::grouping::AppKey;
use crate::k8s::argo::windows::{NextSync, Planner};
use crate::k8s::argo::{self, ApiRead, Fleet, FleetApp, Summary, api};
use crate::overview::column_cell as column;
use crate::status::Tone;
use crate::ui::ToneColor as _;
use envs::{Env, Filter, FilterExt as _, GroupBy, GroupByExt as _, Heading, Line};

#[cfg(feature = "dev")]
pub mod bench;
mod dashboard;
pub(crate) mod envs;
mod grouped;
mod journal;
mod overview;
mod sync;

// MARK: Grouping

/// Each Application under the one that made it, siblings in the order `cmp` gives:
/// (index, depth). One in a loop of parents starts a tree of its own; every index is there
/// exactly once.
pub fn tree_order(parents: &[Option<usize>], cmp: impl Fn(usize, usize) -> Ordering) -> Vec<(usize, usize)> {
    fn walk(root: usize, children: &[Vec<usize>], seen: &mut [bool], out: &mut Vec<(usize, usize)>) {
        let mut stack = vec![(root, 0)];
        while let Some((i, depth)) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            out.push((i, depth));
            stack.extend(children[i].iter().rev().map(|&c| (c, depth + 1)));
        }
    }
    let n = parents.len();
    let mut children = vec![Vec::new(); n];
    let mut roots = Vec::new();
    for (i, p) in parents.iter().enumerate() {
        match p.filter(|&p| p < n && p != i) {
            Some(p) => children[p].push(i),
            None => roots.push(i),
        }
    }
    for c in &mut children {
        c.sort_by(|a, b| cmp(*a, *b));
    }
    roots.sort_by(|a, b| cmp(*a, *b));
    let (mut seen, mut out) = (vec![false; n], Vec::with_capacity(n));
    for r in roots {
        walk(r, &children, &mut seen, &mut out);
    }
    // Parents in a loop: none of them is a root.
    let mut rest: Vec<usize> = (0..n).filter(|&i| !seen[i]).collect();
    rest.sort_by(|a, b| cmp(*a, *b));
    for r in rest {
        walk(r, &children, &mut seen, &mut out);
    }
    out
}

/// An Application, the same across reads: its Argo CD, namespace and name.
type Key = AppKey;

fn key(a: &FleetApp) -> Key {
    (a.instance.clone(), a.app.namespace.clone(), a.app.name.clone())
}

/// `a` as a favorite: by its Argo CD instance (`FleetApp::instance`), namespace and name.
fn favorite(a: &FleetApp) -> crate::favorites::Favorite {
    crate::favorites::Favorite::Application(crate::favorites::FavApp {
        argocd: a.instance.clone(),
        namespace: a.app.namespace.clone(),
        name: a.app.name.clone(),
        context: None,
    })
}

/// The page's state as Settings keeps it: folds and unfolded environments sorted, so the
/// same state is always saved the same.
fn page_state(
    filter: &Filter,
    group_by: GroupBy,
    folded: &HashSet<String>,
    expanded: &HashSet<Key>,
    list: bool,
) -> crate::settings::ArgoPage {
    let mut folded: Vec<String> = folded.iter().cloned().collect();
    folded.sort();
    let mut expanded: Vec<Key> = expanded.iter().cloned().collect();
    expanded.sort();
    crate::settings::ArgoPage { filter: filter.clone(), group_by, folded, expanded, list }
}

// MARK: Rows

/// A read of every Application, with its environments and what the page needs worked out
/// once (off the UI thread).
struct Rows {
    fleet: Fleet,
    types: Arc<EnvTypes>,
    envs: Vec<Env>,
    /// Each Application's environment.
    env_of: Vec<usize>,
    /// The environments by project, type and name; and by name.
    by_group: Vec<usize>,
    by_name: Vec<usize>,
    /// Every Application by name: the order picks are listed in.
    flat: Vec<usize>,
    /// The labels of each environment's Applications, for `key=value` in the search.
    labels: Vec<Vec<(String, String)>>,
    projects: Vec<String>,
    /// The types some environment is of, in their order.
    kinds: Vec<usize>,
    /// How many environments need a look, are out of sync, Degraded or failed, and running.
    counts: [usize; 4],
    /// Whether the clusters, and the namespaces, differ enough between rows to be shown.
    show_cluster: bool,
    show_namespace: bool,
    /// When each Application can sync next, as of `now`.
    next: Vec<NextSync>,
    now: jiff::Timestamp,
    /// Who each environment's Argo CD is logged in as (for the overview's reviews).
    users: Vec<Option<String>>,
}

impl Rows {
    /// The type of the environment of the Application `k`, when it is a production one.
    fn production_type(&self, k: &Key) -> Option<String> {
        let i = self.fleet.apps.iter().position(|a| a.has_key(k))?;
        let name = self.types.name(self.envs.get(*self.env_of.get(i)?)?.kind);
        argo::environments::is_production(name).then(|| name.to_string())
    }

    fn new(fleet: Fleet, types: Arc<EnvTypes>, plan: &mut Planner) -> Self {
        let now = plan.now();
        let apps = &fleet.apps;
        let parents: Vec<Option<usize>> = apps.iter().map(|a| a.parent).collect();
        let servers: Vec<String> = apps.iter().map(|a| a.server.name()).collect();
        let sort_key = |i: usize| (&apps[i].app.name, &servers[i], &apps[i].app.namespace);
        let cmp = |a: usize, b: usize| sort_key(a).cmp(&sort_key(b));
        let order = tree_order(&parents, cmp);
        let envs = envs::environments(apps, &parents, &order, &types);
        let mut env_of = vec![0; apps.len()];
        for (e, env) in envs.iter().enumerate() {
            for (i, _) in &env.members {
                env_of[*i] = e;
            }
        }
        let mut by_group: Vec<usize> = (0..envs.len()).collect();
        by_group.sort_by(|&a, &b| {
            let (a, b) = (&envs[a], &envs[b]);
            (&a.project, a.kind, &a.name).cmp(&(&b.project, b.kind, &b.name))
        });
        let mut by_name: Vec<usize> = (0..envs.len()).collect();
        by_name.sort_by(|&a, &b| (&envs[a].name, &envs[a].project).cmp(&(&envs[b].name, &envs[b].project)));
        let mut flat: Vec<usize> = (0..apps.len()).collect();
        flat.sort_by(|a, b| cmp(*a, *b));
        let labels = envs
            .iter()
            .map(|e| {
                let mut l: Vec<(String, String)> =
                    e.members.iter().flat_map(|(i, _)| apps[*i].app.labels.iter().cloned()).collect();
                l.sort();
                l.dedup();
                l
            })
            .collect();
        let mut projects: Vec<String> = envs.iter().flat_map(|e| e.projects.iter().cloned()).collect();
        projects.sort();
        projects.dedup();
        let mut kinds: Vec<usize> = envs.iter().map(|e| e.kind).collect();
        kinds.sort_unstable();
        kinds.dedup();
        let counts = counts(&envs, now);
        let show_cluster = !envs::uniform(envs.iter().map(|e| e.cluster.as_str()));
        let own_namespace = |e: &Env| if e.namespace.is_empty() || e.namespace == e.name { "" } else { "other" };
        let show_namespace = !envs::uniform(envs.iter().map(own_namespace));
        let next = apps.iter().map(|a| fleet.next_sync(a, plan)).collect();
        let users = overview::users(apps, &envs);
        Self {
            fleet,
            types,
            envs,
            env_of,
            by_group,
            by_name,
            flat,
            labels,
            projects,
            kinds,
            counts,
            show_cluster,
            show_namespace,
            next,
            now,
            users,
        }
    }

    /// Mark the environments with an Application whose resource tree holds an object in
    /// trouble (`bad`, as their dashboards read them), and count again.
    fn set_tree_verdicts(&mut self, bad: &HashSet<Key>) {
        let apps = &self.fleet.apps;
        for env in &mut self.envs {
            env.judge(apps, |a| bad.contains(&key(a)));
        }
        self.counts = counts(&self.envs, self.now);
    }

    /// The environments in the order shown, each with the headings it is under: grouped by
    /// `by`, those with a favorite (`favorite`) first in their group.
    fn listed(&self, by: GroupBy, favorite: impl Fn(usize) -> bool) -> Vec<(Vec<String>, usize)> {
        let order = if by == GroupBy::None { &self.by_name } else { &self.by_group };
        let mut groups: Vec<Vec<(Vec<String>, usize)>> = Vec::new();
        for &e in order {
            let path = by.path(&self.envs[e], &self.types);
            match groups.last_mut() {
                Some(g) if g[0].0 == path => g.push((path, e)),
                _ => groups.push(vec![(path, e)]),
            }
        }
        groups.into_iter().flat_map(|g| crate::favorites::favorites_first(g, |(_, e)| favorite(*e))).collect()
    }
}

/// How many environments need a look, are out of sync, Degraded or failed, and running.
fn counts(envs: &[Env], now: jiff::Timestamp) -> [usize; 4] {
    let count = |f: &dyn Fn(&Env) -> bool| envs.iter().filter(|e| f(e)).count();
    [
        count(&|e| e.state.needs_look(now)),
        count(&|e| e.state.out_of_sync),
        count(&|e| e.state.any_degraded() || e.state.failed),
        count(&|e| e.state.running),
    ]
}

// MARK: Page

/// Column widths. The header and every row are built from these, so their columns line up
/// (#1153): a row is its padding (`ROW_PAD`, plus its indent), its checkbox and chevron
/// (`LEAD`), its name cell, then the columns `COL_GAP` apart, then its menu.
///
/// Where the name cell ends, from the row's padding, whatever its indent (`name_cell`).
const NAME: f32 = 340.;
const INDENT: f32 = 16.;
/// A row's (and the header's) padding on each side, before any indent.
const ROW_PAD: f32 = 8.;
/// The checkbox's cell, and the chevron's.
const CHECK: f32 = 20.;
/// The gap between a row's checkbox, chevron, columns and menu.
const ROW_GAP: f32 = 4.;
/// The gap between two columns.
const COL_GAP: f32 = 12.;
/// The checkbox and the chevron with their gaps: where the columns start on an unindented row.
const LEAD: f32 = 2. * (CHECK + ROW_GAP);

/// A name cell's width on a row indented by `indent`: it ends at `NAME` whatever the indent,
/// so the next column starts where the header's does (until a deep tree reaches the minimum).
fn name_cell(indent: f32) -> f32 {
    (NAME - LEAD - indent).max(120.)
}
/// Where a name cell ends at the narrowest, from the row's padding, whatever its indent.
const NAME_MIN: f32 = 200.;
/// How much the name cells give up of what doesn't fit, against the columns that shrink too
/// (Destination, Argo CD): as much as a whole Destination column does.
const NAME_SHRINK: f32 = 220.;

/// A name cell's flex shrink factor and its minimum width, for a cell `width` wide (the
/// header's `NAME`, or a row's `name_cell`). In a window too narrow for the row, the name
/// cells give up width before the columns after them are cut at the row's edge (Last sync
/// read `113m ag` at 1100 px). A flex item gives up its share in proportion to its factor
/// times its width, so the factor is set against the width: every row's name cell gives up as
/// much as the header's, whatever its indent, and the columns stay lined up. Each ends at
/// `NAME_MIN` at the narrowest, as wide as the header's then too.
fn name_shrink(width: f32) -> (f32, f32) {
    (NAME_SHRINK / width, (width - (NAME - NAME_MIN)).max(0.))
}

/// A column after Last sync (Destination, Argo CD), `width` wide: in a narrow window it gives
/// up width with the name cells, down to nothing, and ends with an ellipsis instead of being
/// cut at the row's edge.
fn trailing(width: f32) -> Div {
    column(width, true).min_w_0()
}

/// A row's name in its name cell: cut with an ellipsis when the cell narrows, whole in its
/// tooltip.
fn name_text(id: (&'static str, usize), name: String, color: Hsla) -> Stateful<Div> {
    let tip = SharedString::from(name.clone());
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .text_color(color)
        .child(selectable(name))
        .hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx))
}

/// A name cell `width` wide that gives up width in a narrow window (`name_shrink`).
fn name_box(d: Div, width: f32) -> Div {
    let (shrink, min) = name_shrink(width);
    d.w(px(width)).flex_shrink(shrink).min_w(px(min))
}
/// The space kept for a row's menu, so no column draws under it. The header keeps that room
/// too, so its columns shrink like the rows' in a narrow window (`column`).
const MENU: f32 = 24.;
/// The page wakes the moment a feed has news (`api::on_change`); without any, it still looks
/// this often whether it is shown and whether the servers' config changed.
const TICK: Duration = Duration::from_secs(1);
/// The longest the next sync times go without being worked out again.
const RECOMPUTE: Duration = Duration::from_secs(60);
/// After the rows are worked out again, news gathers this long before the next look: a burst
/// of the stream's events (a sync of many Applications) rebuilds them a few times a second,
/// not once per event, and reaches the list at most this late.
const SETTLE: Duration = Duration::from_millis(200);

/// Wait until a feed has news (`news`) or `TICK` went by, whichever comes first.
async fn news_or_tick(exec: &BackgroundExecutor, news: &mut tokio::sync::watch::Receiver<u64>) {
    let tick = exec.timer(TICK);
    let moved = std::pin::pin!(news.changed());
    // The sender is a static: it never closes. Were it to, the timer alone would go on.
    futures::future::select(tick, moved).await;
}

pub struct ArgoView {
    clusters: Vec<(String, Client)>,
    /// When each Application can sync next, kept for a minute (see `rebuild`).
    plan: Arc<Mutex<Planner>>,
    /// The API servers' feeds this page holds while it is shown.
    watches: Vec<api::Watch>,
    /// What could not be used of the API servers' config.
    config_errors: Vec<String>,
    rows: Option<Rows>,
    /// Works out the rows off the UI thread; a newer one replaces the one running.
    build: crate::latest::Latest,
    /// A `build` runs: the feeds' news waits for it to land rather than replace it, so a
    /// stream of events never keeps the rows from landing; `build_again` once it landed.
    building: bool,
    build_again: bool,
    filter: Filter,
    group_by: GroupBy,
    search: Entity<InputState>,
    /// The headings folded (`envs::heading_key`), and the environments unfolded (by their
    /// root).
    folded: HashSet<String>,
    expanded: HashSet<Key>,
    /// Saves the page's state once typing in the search pauses.
    remember: Option<Task<()>>,
    /// The lines on screen and their headings, worked out when the data, the filter or a
    /// fold changes.
    lines: Vec<Line>,
    headings: Vec<Heading>,
    /// How many environments the filter keeps, and which.
    kept: usize,
    env_keeps: Vec<bool>,
    /// The environments the filter keeps, in the list's order (folded ones too): what the
    /// dashboard's previous and next go through.
    env_order: Vec<usize>,
    favorites: Entity<crate::favorites::Favorites>,
    /// Which Applications (by index in the rows shown) are favorites, and how many.
    starred: Vec<bool>,
    starred_count: usize,
    /// Holds the API servers' feeds while the page is shown.
    _feeds: Task<()>,
    /// The dashboard of a service, shown instead of the list while it is open.
    dashboard: Option<dashboard::Dashboard>,
    /// The Applications whose resource tree, as their dashboard last read it, holds an object
    /// in trouble Argo CD's health leaves out: their environments count as Degraded.
    tree_bad: HashSet<Key>,
    /// The words the Resources view is filtered by (kind, name); lowercase.
    res_search: Entity<InputState>,
    res_query: String,
    /// The Applications picked, by Argo CD, namespace and name (see `grouped`); how many of
    /// them the filter keeps, and how many it hides.
    selected: HashSet<Key>,
    picked: usize,
    picked_hidden: usize,
    /// Which Applications (by index in the rows) the filter keeps.
    keeps: Vec<bool>,
    /// The grouped diff of the Applications picked, shown instead of the list while open.
    grouped: Option<grouped::GroupedDiff>,
    /// The sync of the Applications picked, shown instead of the list while open (and kept,
    /// hidden, while it runs).
    sync: Option<sync::GroupedSync>,
    /// The sync journal, shown over the rest while open; the Application words to filter it by.
    journal: Option<journal::JournalPage>,
    journal_search: Entity<InputState>,
    /// The words a sync's steps are filtered by (status, kind, name), in the journal and the
    /// dashboard's Last sync; lowercase.
    steps_search: Entity<InputState>,
    steps_query: String,
    /// An Application asked for from another page (`show_app`), whose dashboard opens once
    /// it is listed.
    asked: Option<Key>,
    /// Shows a made-up example (the developer tools'): the feeds are not shown.
    example: bool,
    /// The list is shown, not the overview; the overview counts other people's review
    /// environments too.
    list_shown: bool,
    show_reviews: bool,
    /// The overview of what the filter keeps, worked out with the lines.
    overview: Option<overview::Overview>,
    /// The project and type filters, searchable: their choices as last set (see
    /// `sync_pickers`).
    project_select: Picker,
    type_select: Picker,
    picker_items: (Vec<String>, Vec<String>),
    _subs: Vec<Subscription>,
}

/// A filter's searchable picker.
type Picker = Entity<SelectState<SearchableVec<SharedString>>>;

/// Ask the app to open the Argo CD page on an Application's dashboard: by its Argo CD
/// (`Endpoint::instance`), namespace and name.
#[derive(Clone, Debug)]
pub struct OpenArgoApp {
    pub instance: String,
    pub namespace: String,
    pub name: String,
}

impl EventEmitter<OpenOn> for ArgoView {}

/// Ask the assistant `question` (the problems of an environment, from its page), from a new
/// chat.
#[derive(Clone, Debug)]
pub struct AskAssistant {
    pub question: String,
}

impl EventEmitter<AskAssistant> for ArgoView {}

impl ArgoView {
    pub fn new(
        clusters: Vec<(String, Client)>,
        favorites: Entity<crate::favorites::Favorites>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The page as it was last left (Settings' `argocd_page`).
        let page = crate::settings::with(|s| s.argocd_page.clone());
        let query = page.filter.query.clone();
        let search = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Search environments, image tags, or key=value…");
            st.set_value(query, window, cx);
            st
        });
        let journal_search = cx.new(|cx| InputState::new(window, cx).placeholder("Application…"));
        let steps_search = cx.new(|cx| InputState::new(window, cx).placeholder("Steps: status, kind, name…"));
        let res_search = cx.new(|cx| InputState::new(window, cx).placeholder("Resources: kind, name…"));
        let new_picker = |window: &mut Window, cx: &mut Context<Self>| -> Picker {
            cx.new(|cx| SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true))
        };
        let project_select = new_picker(window, cx);
        let type_select = new_picker(window, cx);
        let subs = vec![
            cx.subscribe(&project_select, |this, _, ev: &SelectEvent<SearchableVec<SharedString>>, cx| match ev {
                SelectEvent::Confirm(v) => {
                    let project = v.as_ref().map(ToString::to_string);
                    if this.filter.project != project {
                        this.change_filter(|f| f.project = project, cx);
                    }
                }
            }),
            cx.subscribe(&type_select, |this, _, ev: &SelectEvent<SearchableVec<SharedString>>, cx| match ev {
                SelectEvent::Confirm(v) => {
                    let (kind, on_tag) = match v.as_deref() {
                        Some(ON_TAG) => (None, true),
                        Some(t) => (Some(t.to_string()), false),
                        None => (None, false),
                    };
                    if (this.filter.kind.clone(), this.filter.on_tag) != (kind.clone(), on_tag) {
                        this.change_filter(
                            |f| {
                                f.kind = kind;
                                f.on_tag = on_tag;
                            },
                            cx,
                        );
                    }
                }
            }),
            cx.subscribe(&res_search, |this, state, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.res_query = state.read(cx).value().to_lowercase();
                    cx.notify();
                }
            }),
            cx.subscribe(&steps_search, |this, state, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.steps_query = state.read(cx).value().to_lowercase();
                    cx.notify();
                }
            }),
            cx.subscribe(&journal_search, |this, state, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let text = state.read(cx).value().to_string();
                    this.journal_typed(&text, cx);
                }
            }),
            cx.subscribe(&search, |this, state, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let query = state.read(cx).value().to_lowercase();
                    if query != this.filter.query {
                        this.filter.query = query;
                        this.refilter(cx);
                        this.remember_soon(cx);
                        cx.notify();
                    }
                }
            }),
            // A star put here, on an Application's page or in the sidebar.
            cx.observe(&favorites, |this, _, cx| {
                this.refilter(cx);
                cx.notify();
            }),
        ];
        let feeds = cx.spawn(async move |this, cx| {
            loop {
                let exec = cx.background_executor().clone();
                if !crate::app::wait_visible(&this, cx, &exec).await {
                    break;
                }
                let generation = api::generation();
                // Before the feeds are read: news from then on wakes the loop below, and
                // counts as news even when it came before the loop's first look.
                let mut news = api::on_change();
                let mut seen = *news.borrow();
                let stamp = exec.spawn(async { api::config_stamp() }).await;
                let endpoints = exec.spawn(async { api::endpoints() }).await;
                let watches: Vec<api::Watch> = endpoints.list.iter().filter(|e| e.on).map(api::watch).collect();
                let held = this.update(cx, |this, cx| {
                    this.config_errors = endpoints.errors;
                    this.watches = watches;
                    this.rebuild(cx);
                });
                if held.is_err() {
                    break;
                }
                let mut built = Instant::now();
                loop {
                    news_or_tick(&exec, &mut news).await;
                    let Ok(shown) = this.update(cx, |_, cx| crate::app::is_visible(cx.entity_id(), cx)) else { return };
                    // A new `argocd login`, or a token set: read the servers again.
                    let relogged = exec.spawn(async { api::config_stamp() }).await != stamp;
                    if !shown || relogged || api::generation() != generation {
                        // Hidden: the feeds stop unless another page holds them, and the dashboard's
                        // read stops too; it reads again once shown. The servers changed: the
                        // feeds are held until the new ones are, so a feed whose login was only
                        // renewed goes on (nothing is listed again).
                        let _ = this.update(cx, |this, cx| {
                            if !shown {
                                this.watches.clear();
                                this.build_again = false;
                                this.dashboard_hidden(cx);
                            }
                        });
                        break;
                    }
                    let now = api::changes();
                    if now != seen || built.elapsed() >= RECOMPUTE {
                        (seen, built) = (now, Instant::now());
                        let asked = this.update(cx, |this, cx| {
                            if this.building {
                                this.build_again = true;
                            } else {
                                this.rebuild(cx);
                            }
                        });
                        if asked.is_err() {
                            return;
                        }
                        exec.timer(SETTLE).await;
                    }
                }
            }
        });
        Self {
            clusters,
            plan: Arc::new(Mutex::new(Planner::new(jiff::Timestamp::UNIX_EPOCH))),
            watches: Vec::new(),
            config_errors: Vec::new(),
            rows: None,
            build: Default::default(),
            building: false,
            build_again: false,
            filter: page.filter,
            group_by: page.group_by,
            search,
            folded: page.folded.into_iter().collect(),
            expanded: page.expanded.into_iter().collect(),
            remember: None,
            lines: Vec::new(),
            headings: Vec::new(),
            kept: 0,
            env_keeps: Vec::new(),
            env_order: Vec::new(),
            favorites,
            starred: Vec::new(),
            starred_count: 0,
            _feeds: feeds,
            dashboard: None,
            tree_bad: HashSet::new(),
            res_search,
            res_query: String::new(),
            selected: HashSet::new(),
            picked: 0,
            picked_hidden: 0,
            keeps: Vec::new(),
            grouped: None,
            sync: None,
            journal: None,
            journal_search,
            steps_search,
            steps_query: String::new(),
            asked: None,
            example: false,
            list_shown: page.list,
            show_reviews: false,
            overview: None,
            project_select,
            type_select,
            picker_items: (Vec::new(), Vec::new()),
            _subs: subs,
        }
    }

    /// Keep the project and type pickers as the rows and the filter are: their choices (the
    /// value filtered by among them, even when no Application has it now) and the one picked.
    fn sync_pickers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rows) = &self.rows else { return };
        let mut projects = rows.projects.clone();
        let mut types: Vec<String> = std::iter::once(ON_TAG.to_string())
            .chain(rows.kinds.iter().map(|&k| rows.types.name(k).to_string()))
            .collect();
        let f = &self.filter;
        let picked_type = if f.on_tag && f.kind.is_none() { Some(ON_TAG.to_string()) } else { f.kind.clone() };
        let picked = [(f.project.clone(), &mut projects), (picked_type.clone(), &mut types)];
        for (value, list) in picked {
            if let Some(v) = value
                && !list.contains(&v)
            {
                list.push(v);
            }
        }
        let wanted =
            [(&self.project_select, projects, f.project.clone(), 0), (&self.type_select, types, picked_type, 1)];
        let mut items = std::mem::take(&mut self.picker_items);
        for (select, list, value, at) in wanted {
            let held = if at == 0 { &mut items.0 } else { &mut items.1 };
            if *held != list {
                let shown: Vec<SharedString> = list.iter().cloned().map(Into::into).collect();
                select.update(cx, |s, cx| s.set_items(SearchableVec::new(shown), window, cx));
                *held = list;
            }
            let now = select.read(cx).selected_value().map(ToString::to_string);
            if now != value {
                select.update(cx, |s, cx| match &value {
                    Some(v) => s.set_selected_value(&SharedString::from(v.clone()), window, cx),
                    None => s.set_selected_index(None, window, cx),
                });
            }
        }
        self.picker_items = items;
    }

    /// Open the dashboard of the Application `app` (from the Problems page), over what the
    /// page shows; once it is listed when it isn't yet.
    pub fn show_app(&mut self, app: &OpenArgoApp, cx: &mut Context<Self>) {
        self.asked = Some((app.instance.clone(), app.namespace.clone(), app.name.clone()));
        self.open_asked(cx);
        cx.notify();
    }

    /// Open the dashboard asked for by `show_app` if its Application is listed now.
    fn open_asked(&mut self, cx: &mut Context<Self>) {
        let Some(k) = self.asked.clone() else { return };
        let listed = self.rows.as_ref().is_some_and(|r| r.fleet.apps.iter().any(|a| a.has_key(&k)));
        if !listed {
            return;
        }
        self.asked = None;
        self.journal = None;
        self.grouped = None;
        if let Some(sync) = &mut self.sync {
            sync.shown = false;
        }
        self.open_dashboard(&k, cx);
    }

    /// Work out the rows again from the API servers' feeds, off the UI thread.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        if self.example {
            return;
        }
        let feeds: Vec<(Arc<api::Endpoint>, Arc<Mutex<api::FeedState>>)> =
            self.watches.iter().map(|w| (w.endpoint.clone(), w.state.clone())).collect();
        let connected: Vec<String> = self.clusters.iter().map(|(n, _)| n.clone()).collect();
        let config_errors = self.config_errors.clone();
        let types = crate::settings::with(|s| s.argocd_env_types.clone());
        let plan = self.plan.clone();
        let exec = cx.background_executor().clone();
        #[cfg(feature = "dev")]
        let run = bench::started();
        let work = async move {
            exec.spawn(async move {
                #[cfg(feature = "dev")]
                let start = Instant::now();
                let reads = feeds
                    .into_iter()
                    .map(|(endpoint, state)| ApiRead {
                        endpoint,
                        state: state.lock().unwrap_or_else(PoisonError::into_inner).clone(),
                    })
                    .collect();
                let mut fleet = argo::from_api(reads, &argo::targets(), &connected);
                fleet.errors.extend(config_errors);
                // When each can sync next is worked out anew each minute; in between, the
                // answers kept are reused (the same windows give the same answer).
                let mut plan = plan.lock().unwrap_or_else(PoisonError::into_inner);
                let now = jiff::Timestamp::now();
                if now.as_second() - plan.now().as_second() >= RECOMPUTE.as_secs() as i64 {
                    *plan = Planner::new(now);
                }
                let rows = Rows::new(fleet, Arc::new(EnvTypes::parse(&types)), &mut plan);
                #[cfg(feature = "dev")]
                bench::built(start.elapsed());
                rows
            })
            .await
        };
        self.building = true;
        self.build.spawn(cx, work, move |this, rows, cx| {
            this.building = false;
            #[cfg(feature = "dev")]
            let start = Instant::now();
            // A favorite starred by its hub context takes the one server that lists it.
            let listed: HashSet<Key> = rows.fleet.apps.iter().map(key).collect();
            crate::favorites::shared(cx).update(cx, |f, cx| {
                f.adopt_apps(
                    |ns, name| {
                        let mut on: Vec<String> =
                            listed.iter().filter(|(_, n, a)| n == ns && a == name).map(|(i, _, _)| i.clone()).collect();
                        on.sort();
                        on
                    },
                    cx,
                );
            });
            let mut rows = rows;
            rows.set_tree_verdicts(&this.tree_bad);
            this.rows = Some(rows);
            this.refilter(cx);
            this.dashboard_changed(cx);
            this.open_asked(cx);
            #[cfg(feature = "dev")]
            bench::landed(run, start.elapsed());
            // News came while these were worked out: work them out again from it.
            if std::mem::take(&mut this.build_again) {
                this.rebuild(cx);
            }
            cx.notify();
        });
    }

    /// Show the made-up environments of the developer tools' example: nothing is read.
    #[cfg(feature = "dev")]
    pub fn demo_list(&mut self, list: bool, cx: &mut Context<Self>) {
        let now = jiff::Timestamp::now();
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
        for v in argo::environments::example_apps(now) {
            let a = Arc::new(api::ApiApp { summary: Summary::of(&v), value: v });
            state.apps.insert((a.summary.namespace.clone(), a.summary.name.clone()), a);
        }
        let fleet = argo::from_api(vec![ApiRead { endpoint, state }], &[], &[]);
        let types = crate::settings::with(|s| s.argocd_env_types.clone());
        self.example = true;
        self.list_shown = list;
        self.rows = Some(Rows::new(fleet, Arc::new(EnvTypes::parse(&types)), &mut Planner::new(now)));
        self.refilter(cx);
        cx.notify();
    }

    /// What the page shows when no Argo CD server is logged in to or set: how to add one.
    fn no_server(&self, fleet: &Fleet, cx: &App) -> AnyElement {
        let theme = cx.theme();
        v_flex()
            .p_4()
            .gap_3()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(selectable("No Argo CD server is logged in to or set. Argo CD is read only through its API."))
            .child(selectable(
                "Connect to it here (SSO, a password or a token), or log in with `argocd login <server>`: the \
                 argocd CLI's servers are read.",
            ))
            .child(
                h_flex().child(
                    Button::new("argo-connect")
                        .small()
                        .primary()
                        .icon(Lucide::Plug)
                        .label("Connect to Argo CD…")
                        .on_click(|_, window, cx| crate::ui::argo_connect::open(None, window, cx)),
                ),
            )
            .children(fleet.errors.iter().map(|e| div().text_color(theme.danger).child(selectable(e.clone()))))
            .into_any_element()
    }

    fn refilter(&mut self, cx: &App) {
        let Some(rows) = &self.rows else {
            self.lines.clear();
            self.headings.clear();
            self.kept = 0;
            self.env_keeps.clear();
            self.env_order.clear();
            self.starred.clear();
            self.starred_count = 0;
            self.keeps.clear();
            self.overview = None;
            (self.picked, self.picked_hidden) = (0, 0);
            return;
        };
        let apps = &rows.fleet.apps;
        let favorites = self.favorites.read(cx);
        self.starred = apps.iter().map(|a| favorites.has(&favorite(a))).collect();
        self.starred_count = self.starred.iter().filter(|s| **s).count();
        let starred = &self.starred;
        let env_starred = |e: usize| rows.envs[e].members.iter().any(|(i, _)| starred[*i]);
        let env_keeps: Vec<bool> = rows
            .envs
            .iter()
            .enumerate()
            .map(|(e, env)| {
                let labels: Vec<&(String, String)> = rows.labels[e].iter().collect();
                self.filter.keeps(env, rows.types.name(env.kind), env_starred(e), &labels, rows.now)
            })
            .collect();
        self.kept = env_keeps.iter().filter(|k| **k).count();
        let listed = rows.listed(self.group_by, env_starred);
        let expanded = &self.expanded;
        let (lines, headings) = envs::lines(
            &listed,
            &env_keeps,
            &self.folded,
            |e| {
                let env = &rows.envs[e];
                (env.members.len() > 1 && expanded.contains(&key(&apps[env.root()]))).then_some(env.members.len())
            },
            |e| rows.envs[e].state.needs_look(rows.now),
            |e| rows.envs[e].tone(),
        );
        (self.lines, self.headings) = (lines, headings);
        self.env_order = listed.iter().map(|(_, e)| *e).filter(|&e| env_keeps[e]).collect();
        self.keeps = rows.env_of.iter().map(|&e| env_keeps[e]).collect();
        self.overview = Some(overview::overview(
            apps,
            &rows.envs,
            &env_keeps,
            &rows.types,
            &rows.users,
            self.show_reviews,
            rows.now,
        ));
        self.env_keeps = env_keeps;
        self.recount_picked();
    }

    fn change_filter(&mut self, change: impl FnOnce(&mut Filter), cx: &mut Context<Self>) {
        change(&mut self.filter);
        self.changed(cx);
    }

    /// Every filter off, the search emptied.
    fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = Filter::default();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.changed(cx);
    }

    fn set_group_by(&mut self, by: GroupBy, cx: &mut Context<Self>) {
        self.group_by = by;
        self.changed(cx);
    }

    /// The filter, grouping or a fold changed: show it, and remember it.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.refilter(cx);
        self.remember();
        cx.notify();
    }

    /// Keep how the page is now (Settings' `argocd_page`), to open it so next time.
    fn remember(&mut self) {
        if self.example {
            return;
        }
        self.remember = None;
        let page = page_state(&self.filter, self.group_by, &self.folded, &self.expanded, self.list_shown);
        crate::settings::update(|s| s.argocd_page = page);
    }

    /// `remember`, once the search has not changed for a second (not a write per key).
    fn remember_soon(&mut self, cx: &mut Context<Self>) {
        self.remember = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |this, _| this.remember());
        }));
    }

    /// Star or unstar the Application (kept in favorites.json; the page sorts again when the
    /// favorites change). Unstarring removes it under any name of its Argo CD.
    fn toggle_favorite(&mut self, k: &Key, cx: &mut Context<Self>) {
        let Some(f) = self.find(k).map(favorite) else { return };
        self.favorites.update(cx, |favs, cx| favs.toggle(f, cx));
    }

    /// Fold or unfold a heading.
    fn toggle_heading(&mut self, heading: String, cx: &mut Context<Self>) {
        if !self.folded.remove(&heading) {
            self.folded.insert(heading);
        }
        self.changed(cx);
    }

    /// Show or hide an environment's Applications (`k`: its root).
    fn toggle_expanded(&mut self, k: Key, cx: &mut Context<Self>) {
        if !self.expanded.remove(&k) {
            self.expanded.insert(k);
        }
        self.changed(cx);
    }

    /// Fold every heading, or unfold them all (and the environments).
    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        if self.folded.is_empty() && self.expanded.is_empty() {
            self.folded = self.headings.iter().filter(|h| h.depth == 0).map(|h| h.key.clone()).collect();
        } else {
            self.folded.clear();
            self.expanded.clear();
        }
        self.changed(cx);
    }

    fn find(&self, k: &Key) -> Option<&FleetApp> {
        self.rows.as_ref()?.fleet.apps.iter().find(|a| a.has_key(k))
    }

    /// Open the Application in Argo CD's web UI.
    fn open(&mut self, k: &Key, cx: &mut Context<Self>) {
        let Some(a) = self.find(k) else { return };
        crate::forwards::open_web_link(&a.server.web_url(&a.app.namespace, &a.app.name), cx);
    }

    /// Open the namespace it deploys into, on the context that reaches its cluster.
    fn open_destination(&mut self, k: &Key, cx: &mut Context<Self>) {
        let Some(a) = self.find(k) else { return };
        let Some(context) = a.on.clone().filter(|_| !a.dest.namespace.is_empty()) else { return };
        let ev = OpenOn { context, res: Res::namespace(&a.dest.namespace) };
        cx.emit(ev);
    }

    /// Confirm, then refresh or sync it by Argo CD's API (write mode applies, confirmed as a
    /// protected context's).
    fn act(&mut self, k: &Key, action: ArgoAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.find(k).cloned() else { return };
        confirm_api_action(&a.server, &a.app.namespace, &a.app.name, action, window, cx);
    }

    /// Several servers are read: each row says which.
    fn several_sources(&self) -> bool {
        self.rows.as_ref().is_some_and(|r| r.fleet.servers.len() > 1)
    }

    /// The star of the Application `k` on a row (`i`): shown on hover, or when it is one.
    fn star(&self, i: usize, k: &Key, starred: bool, cx: &Context<Self>) -> Stateful<Div> {
        let (view, k) = (cx.entity().downgrade(), k.clone());
        div()
            .id(("argo-star", i))
            .flex_none()
            .cursor_pointer()
            .when(!starred, |d| {
                d.opacity(0.).group_hover(SharedString::from(format!("argo-row-{i}")), |s| s.opacity(0.5))
            })
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = view.update(cx, |this, cx| this.toggle_favorite(&k, cx));
            })
            .child(if starred {
                Icon::new(component::IconName::StarFill).size_3p5().text_color(yellow())
            } else {
                Icon::new(Lucide::Star).size_3p5()
            })
    }

    /// A heading: a project, or a type in it, with how many environments the filter keeps
    /// under it and how many need a look; a click folds it.
    fn heading_row(&self, i: usize, h: &Heading, cx: &Context<Self>) -> AnyElement {
        let folded = self.folded.contains(&h.key);
        let flip = {
            let (key, view) = (h.key.clone(), cx.entity().downgrade());
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                let key = key.clone();
                let _ = view.update(cx, |this, cx| this.toggle_heading(key, cx));
            }
        };
        let cx: &App = cx;
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        h_flex()
            .id(("argo-heading", i))
            .w_full()
            .gap_2()
            .px_2()
            .pl(px(ROW_PAD + INDENT * h.depth as f32))
            .py_0p5()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .when(h.depth == 0, |d| d.bg(theme.muted))
            .cursor_pointer()
            .on_click(flip)
            .child(
                Icon::new(if folded { Lucide::ChevronRight } else { Lucide::ChevronDown }).size_4().text_color(muted),
            )
            .child(div().size(px(7.)).flex_none().rounded_full().bg(h.tone.color(cx)))
            .child(
                div()
                    .when(h.depth == 0, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .when(h.depth > 0, |d| d.font_weight(FontWeight::MEDIUM))
                    .whitespace_nowrap()
                    .child(selectable(h.title.clone())),
            )
            .child(div().text_xs().text_color(muted).child(selectable(crate::plural::count(h.envs, "environment"))))
            .when(h.looks > 0, |d| {
                d.child(div().text_xs().text_color(theme.warning).child(selectable(format!("{} to look at", h.looks))))
            })
            .into_any_element()
    }

    /// An environment: its worst color, name and how many Applications, its star (its
    /// root's), what is wrong, its images, its last sync and where it deploys.
    fn env_row(&self, i: usize, e: usize, cx: &Context<Self>) -> AnyElement {
        let Some(rows) = &self.rows else { return div().into_any_element() };
        let Some(env) = rows.envs.get(e) else { return div().into_any_element() };
        let apps = &rows.fleet.apps;
        let root = &apps[env.root()];
        let k = key(root);
        let view = cx.entity().downgrade();
        let several = env.members.len() > 1;
        let expanded = self.expanded.contains(&k);
        let open = {
            let k = key(&apps[env.main]);
            cx.listener(move |this, _, _, cx| this.open_dashboard(&k, cx))
        };
        let pick = {
            let view = view.clone();
            Checkbox::new(("argo-pick-env", i)).checked(self.env_picked(e)).on_click(move |_: &bool, _, cx| {
                let _ = view.update(cx, |this, cx| this.pick_env(e, cx));
            })
        };
        let toggle = {
            let (view, k) = (view.clone(), k.clone());
            Button::new(("argo-expand", i))
                .xsmall()
                .ghost()
                .icon(if expanded { Lucide::ChevronDown } else { Lucide::ChevronRight })
                .accessibility_label(if expanded { "Hide its Applications" } else { "Show its Applications" })
                .on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| this.toggle_expanded(k.clone(), cx));
                })
        };
        let starred = env.members.iter().any(|(m, _)| self.starred.get(*m).copied().unwrap_or_default());
        let star = self.star(i, &k, starred, cx);
        let cx: &App = cx;
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let badges = state_badges(i, env.state, cx);
        let indent = INDENT * self.group_depth() as f32;
        let (shown, more, tip) = image_summary(env);
        // The chips on one line, cut at a whole chip: those past the cell's width wrap onto a
        // second line, which isn't shown (the tooltip still names them); the first one, alone
        // when even it doesn't fit, ends its tag with an ellipsis.
        let chips = h_flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .gap_x_2()
            .h(px(IMAGE_LINE))
            .line_height(px(IMAGE_LINE))
            .overflow_hidden()
            .children(shown.into_iter().map(|(component, tag)| {
                h_flex()
                    .gap_1()
                    .min_w_0()
                    .child(div().flex_none().text_xs().text_color(muted).child(selectable(component)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .child(selectable(tag)),
                    )
            }));
        let images = h_flex()
            .id(("argo-images", i))
            .gap_2()
            .overflow_hidden()
            .child(chips)
            .when(more > 0, |d| {
                d.child(div().flex_none().text_xs().text_color(muted).child(selectable(format!("+{more}"))))
            })
            .when(!tip.is_empty(), |d| {
                d.hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx))
            });
        let last_sync = env.last_sync.map(|t| format!("{} ago", k8s::age(t)));
        // The namespace only where it isn't the environment's own name.
        let namespace = if rows.show_namespace && env.namespace != env.name { env.namespace.as_str() } else { "" };
        // Its workload's main cluster, and how many others it deploys to.
        let cluster = match env.more_clusters.len() {
            0 => env.cluster.clone(),
            n => format!("{} +{n}", env.cluster),
        };
        let destination = match (rows.show_cluster, namespace.is_empty()) {
            (true, false) => argo::destination_text(&cluster, namespace),
            (true, true) => cluster,
            (false, _) => namespace.to_string(),
        };
        let opener = h_flex()
            .id(("argo-open", i))
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .gap(px(COL_GAP))
            .cursor_pointer()
            .on_click(open)
            .child(
                name_box(h_flex(), name_cell(indent))
                    .gap_1p5()
                    .overflow_hidden()
                    .child(div().size(px(7.)).flex_none().rounded_full().bg(env.tone().color(cx)))
                    .child(name_text(("argo-name", i), env.name.clone(), theme.blue))
                    .when(several, |d| {
                        let what: SharedString = crate::plural::count(env.members.len(), "Application").into();
                        d.child(
                            div()
                                .id(("argo-count", i))
                                .flex_none()
                                .text_xs()
                                .text_color(muted)
                                .role(Role::Label)
                                .aria_label(what.clone())
                                .hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(what.clone(), w, cx))
                                .child(selectable(env.members.len().to_string())),
                        )
                    })
                    .child(star),
            )
            .child(badges)
            .child(div().flex_1().min_w(px(120.)).overflow_hidden().child(images))
            .child(column(90., false).text_color(muted).children(last_sync))
            .when(rows.show_cluster || rows.show_namespace, |d| {
                let tip = envs::destination_tip(env);
                d.child(
                    trailing(220.)
                        .id(("argo-destination", i))
                        .text_color(muted)
                        .child(selectable(destination))
                        .hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx)),
                )
            })
            .when(self.several_sources(), |d| {
                d.child(trailing(150.).text_color(muted).child(selectable(root.server.name())))
            });
        h_flex()
            .id(("argo-row", i))
            .group(SharedString::from(format!("argo-row-{i}")))
            .w_full()
            .gap(px(ROW_GAP))
            .px(px(ROW_PAD))
            .pl(px(ROW_PAD + indent))
            .py_0p5()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .hover(|s| s.bg(theme.list_hover))
            .child(div().w(px(CHECK)).flex_none().child(pick))
            .child(div().w(px(CHECK)).flex_none().when(several, |d| d.child(toggle)))
            .child(opener)
            .child(div().w(px(MENU)).flex_none().child(row_menu(
                &k,
                root.on.is_some() && !root.dest.namespace.is_empty(),
                Offers::of(&root.app),
                several.then_some(e),
                view,
            )))
            .into_any_element()
    }

    /// How deep environments sit under the headings.
    fn group_depth(&self) -> usize {
        match self.group_by {
            GroupBy::Type => 2,
            GroupBy::Project => 1,
            GroupBy::None => 0,
        }
    }

    /// One Application of an unfolded environment (`e`), at position `m` of its members: its
    /// name under the environment's, sync, health, revision, next and last sync.
    fn app_row(&self, i: usize, e: usize, m: usize, cx: &Context<Self>) -> AnyElement {
        let Some(rows) = &self.rows else { return div().into_any_element() };
        let Some(&(ix, depth)) = rows.envs.get(e).and_then(|env| env.members.get(m)) else {
            return div().into_any_element();
        };
        let env = &rows.envs[e];
        let a = &rows.fleet.apps[ix];
        let app = &a.app;
        let k = key(a);
        let view = cx.entity().downgrade();
        let open = {
            let k = k.clone();
            cx.listener(move |this, _, _, cx| this.open_dashboard(&k, cx))
        };
        let pick = {
            let (view, k) = (view.clone(), k.clone());
            Checkbox::new(("argo-pick", i)).checked(self.selected.contains(&k)).on_click(move |_: &bool, _, cx| {
                let _ = view.update(cx, |this, cx| this.toggle_pick(k.clone(), cx));
            })
        };
        let starred = self.starred.get(ix).copied().unwrap_or_default();
        let star = self.star(i, &k, starred, cx);
        let cx: &App = cx;
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let indent = INDENT * (self.group_depth() + depth.min(6)) as f32;
        let label = if m == 0 {
            format!("{} (app of apps)", app.name)
        } else {
            envs::member_label(&env.name, &app.name).to_string()
        };
        let last_sync = app.operation.as_ref().map(|(phase, _, finished)| {
            let when = finished.as_deref().and_then(|t| t.parse::<jiff::Timestamp>().ok()).map(k8s::age);
            let text = match when {
                Some(when) => format!("{phase}, {when} ago"),
                None => phase.clone(),
            };
            div().text_color(argo::operation_tone(phase).color(cx)).child(selectable(text))
        });
        let next = &rows.next[ix];
        let next_color = match next {
            NextSync::At(_) => theme.warning,
            NextSync::NotSoon => theme.danger,
            NextSync::Now | NextSync::NoWindow | NextSync::Unknown(_) => muted,
        };
        let opener = h_flex()
            .id(("argo-open", i))
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .gap(px(COL_GAP))
            .cursor_pointer()
            .on_click(open)
            .child(
                name_box(h_flex(), name_cell(indent))
                    .gap_1p5()
                    .overflow_hidden()
                    .child(
                        div().size(px(7.)).flex_none().rounded_full().bg(envs::MemberVerdict::of(
                            app,
                            self.tree_bad.contains(&k),
                        )
                        .tone
                        .color(cx)),
                    )
                    .child(name_text(("argo-app-name", i), label, theme.blue))
                    .child(star),
            )
            .child(
                column(90., false)
                    .text_color(argo::sync_tone(&app.sync, app.automated).color(cx))
                    .child(selectable(app.sync.clone())),
            )
            .child(
                column(100., false)
                    .text_color(argo::listed_health_tone(&app.health, app.automated).color(cx))
                    .child(selectable(app.health.clone())),
            )
            .child(
                column(110., true)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .child(selectable(app.revision.clone().unwrap_or_default())),
            )
            .child(column(70., false).text_color(muted).child(selectable(if app.automated {
                "Auto"
            } else {
                "Manual"
            })))
            .child(column(110., true).text_color(next_color).child(selectable(next.text(rows.now))))
            .child(column(190., true).children(last_sync));
        h_flex()
            .id(("argo-row", i))
            .group(SharedString::from(format!("argo-row-{i}")))
            .w_full()
            .gap(px(ROW_GAP))
            .px(px(ROW_PAD))
            .pl(px(ROW_PAD + indent))
            .py_0p5()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .hover(|s| s.bg(theme.list_hover))
            .child(div().w(px(CHECK)).flex_none().child(pick))
            .child(div().w(px(CHECK)).flex_none())
            .child(opener)
            .child(div().w(px(MENU)).flex_none().child(row_menu(
                &k,
                a.on.is_some() && !a.dest.namespace.is_empty(),
                Offers::of(app),
                None,
                view,
            )))
            .into_any_element()
    }

    fn header(&self, cx: &App) -> Div {
        let cell = |w: f32, shrinks: bool, text: &'static str| column(w, shrinks).child(selectable(text));
        let (cluster, namespace) = self.rows.as_ref().map_or((false, false), |r| (r.show_cluster, r.show_namespace));
        // Built like an environment's row (`env_row`): the same padding and gaps, the columns
        // in one box with the menu's room after it, so they get the same room and shrink alike.
        let columns = h_flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .gap(px(COL_GAP))
            // Over the checkbox and the chevron, then the name cell: it ends at `NAME` like
            // every row's, and gives up as much as theirs in a narrow window (`name_shrink`).
            .child(name_box(div(), NAME).pl(px(LEAD)).child(selectable("Environment")))
            .child(div().w(px(BADGES)).flex_none().child(selectable("State")))
            .child(div().flex_1().min_w(px(120.)).overflow_hidden().child(selectable("Images")))
            .child(cell(90., false, "Last sync"))
            .when(cluster || namespace, |d| d.child(trailing(220.).child(selectable("Destination"))))
            .when(self.several_sources(), |d| d.child(trailing(150.).child(selectable("Argo CD"))));
        h_flex()
            .gap(px(ROW_GAP))
            .px(px(ROW_PAD))
            .py_1()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(columns)
            .child(div().w(px(MENU)).flex_none())
    }

    /// The search, the state toggles with their counts, the project and type pickers, and the
    /// grouping.
    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let [look, out_of_sync, degraded, running] = self.rows.as_ref().map_or([0; 4], |r| r.counts);
        let toggle = |id: &'static str, label: &str, n: usize, on: bool, flip: fn(&mut Filter)| {
            Button::new(id)
                .small()
                .when(on, ButtonVariants::primary)
                .when(!on, Button::outline)
                .label(format!("{label} ({n})"))
                .on_click(cx.listener(move |this, _, _, cx| this.change_filter(flip, cx)))
        };
        let view = cx.entity().downgrade();
        let fold_label = if self.folded.is_empty() && self.expanded.is_empty() { "Fold all" } else { "Unfold all" };
        let f = &self.filter;
        h_flex()
            .gap_2()
            .flex_wrap()
            // The search gives up room before anything wraps: it is placed at its narrowest and
            // grows into what is left, up to its usual width.
            .child(
                div()
                    .flex_basis(px(160.))
                    .flex_grow_1()
                    .max_w(px(280.))
                    .child(Input::new(&self.search).small().cleanable(true)),
            )
            .child(toggle("argo-look", "Needs a look", look, f.needs_look, |f| f.needs_look = !f.needs_look))
            .child(toggle("argo-out-of-sync", "Out of sync", out_of_sync, f.out_of_sync, |f| {
                f.out_of_sync = !f.out_of_sync;
            }))
            .child(toggle("argo-degraded", "Degraded or failed", degraded, f.degraded, |f| f.degraded = !f.degraded))
            .child(toggle("argo-running", "Running", running, f.running, |f| f.running = !f.running))
            .child(toggle("argo-favorites", "Favorites", self.starred_count, f.favorites, |f| {
                f.favorites = !f.favorites;
            }))
            .child(search_picker(
                "argo-project",
                &self.project_select,
                "All projects",
                "Project: ",
                "Search projects…",
                f.project.clone(),
                cx,
            ))
            .child(search_picker(
                "argo-type",
                &self.type_select,
                "All types",
                "Type: ",
                "Search types…",
                if f.on_tag && f.kind.is_none() { Some(ON_TAG.to_string()) } else { f.kind.clone() },
                cx,
            ))
            .when(*f != Filter::default(), |h| {
                // An icon, so a filter turned on doesn't make the toolbar wrap (#1146).
                h.child(
                    Button::new("argo-clear-filters")
                        .small()
                        .ghost()
                        .icon(Lucide::FunnelX)
                        .tooltip("Clear filters")
                        .accessibility_label("Clear filters")
                        .on_click(cx.listener(|this, _, window, cx| this.clear_filters(window, cx))),
                )
            })
            .child(div().flex_1())
            .child(group_picker(self.group_by, view))
            .child(
                Button::new("argo-collapse")
                    .small()
                    .ghost()
                    .label(fold_label)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))),
            )
    }
}

/// The widest a filter picker gets: a long project or type name ends in "…", and its tooltip
/// (and screen readers) say it whole.
const PICKER_MAX: f32 = 190.;
/// A picker's menu, wider than it: names are seen whole there.
const PICKER_MENU: f32 = 320.;
/// A picker that is off: room for "All projects" and its caret, so the toolbar keeps one line.
const PICKER_OFF: f32 = 128.;

/// The room the state badges take on a row: the two widest shown together ("Sync failed" and
/// `OutOfSync`, about 95 px each at the small text size) and the "+N" chip, with their gaps.
const BADGES: f32 = 240.;
/// Badges shown on a row, at most; the others are counted in a "+N" chip that names them all.
const BADGES_SHOWN: usize = 2;

/// One thing wrong with an environment, declared worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Badge {
    Failed,
    Degraded,
    OutOfSync,
    Syncing,
}

impl Badge {
    fn label(self) -> &'static str {
        match self {
            Self::Failed => "Sync failed",
            Self::Degraded => "Degraded",
            Self::OutOfSync => "OutOfSync",
            Self::Syncing => "Syncing",
        }
    }

    fn color(self, cx: &App) -> Hsla {
        match self {
            Self::Failed | Self::Degraded => cx.theme().danger,
            Self::OutOfSync => cx.theme().warning,
            Self::Syncing => Tone::Busy.color(cx),
        }
    }
}

/// What is wrong with an environment, worst first: its sync failed, Degraded, out of sync,
/// one running.
fn badges_of(s: envs::State) -> Vec<Badge> {
    [
        (s.failed, Badge::Failed),
        (s.any_degraded(), Badge::Degraded),
        (s.out_of_sync, Badge::OutOfSync),
        (s.running, Badge::Syncing),
    ]
    .into_iter()
    .filter_map(|(on, b)| on.then_some(b))
    .collect()
}

/// The badges a row shows (the `BADGES_SHOWN` worst, in order) and how many more there are,
/// so a badge is never cut by the column's edge (#1153).
fn capped(all: &[Badge]) -> (&[Badge], usize) {
    let shown = all.len().min(BADGES_SHOWN);
    (&all[..shown], all.len() - shown)
}

/// An environment's state column on row `i`: its worst badges, then "+N" naming them all.
fn state_badges(i: usize, s: envs::State, cx: &App) -> Div {
    let badge = |text: SharedString, color: Hsla| {
        div()
            .flex_none()
            .px_1p5()
            .rounded(px(4.))
            .border_1()
            .border_color(color.opacity(0.5))
            .text_xs()
            .text_color(color)
            .whitespace_nowrap()
            .child(selectable(text))
    };
    let all = badges_of(s);
    let (shown, more) = capped(&all);
    let muted = cx.theme().muted_foreground;
    let tip: SharedString = all.iter().map(|b| b.label()).collect::<Vec<_>>().join(", ").into();
    h_flex()
        .w(px(BADGES))
        .flex_none()
        .gap_1()
        .overflow_hidden()
        .children(shown.iter().map(|b| badge(b.label().into(), b.color(cx))))
        .when(more > 0, |d| {
            d.child(
                badge(format!("+{more}").into(), muted)
                    .id(("argo-state-more", i))
                    .role(Role::Label)
                    .aria_label(SharedString::from(format!("{more} more: {tip}")))
                    .hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx)),
            )
        })
}

/// The height of a row's line of image chips (`text_xs`), the second line hidden.
const IMAGE_LINE: f32 = 18.;

/// An environment's images on its row: the product's first, at most `IMAGES_SHOWN` (component,
/// short tag; the newest when it runs several), how many more, and what the tooltip says
/// (`envs::image_tip`).
fn image_summary(env: &Env) -> (Vec<(String, String)>, usize, String) {
    let product = env.images.iter().filter(|(own, _)| *own).count();
    let pool = if product > 0 { product } else { env.images.len() };
    let shown: Vec<(String, String)> = env
        .images
        .iter()
        .take(pool.min(envs::IMAGES_SHOWN))
        .map(|(_, i)| {
            let newest = i.tags.last().map_or_default(|t| envs::short_tag(t));
            let tag = if i.tags.len() > 1 { format!("{newest} +{}", i.tags.len() - 1) } else { newest };
            (i.component.clone(), tag)
        })
        .collect();
    let more = env.images.len() - shown.len();
    (shown, more, envs::image_tip(&env.images))
}

/// A filter's picker, searchable: type to narrow its choices. On, it says so: highlighted, and
/// what it keeps named (`Project: shop`, whole on hover); its cross clears it.
fn search_picker(
    id: &'static str,
    state: &Picker,
    all: &'static str,
    prefix: &'static str,
    search: &'static str,
    current: Option<String>,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let on = current.is_some();
    // As wide as what it says (about 7 px a character, the cross and the padding), within
    // bounds: a filter on doesn't make the toolbar wrap.
    let width = current.as_ref().map_or(PICKER_OFF, |v| {
        (44. + 7. * (prefix.chars().count() + v.chars().count()) as f32).clamp(PICKER_OFF, PICKER_MAX)
    });
    let select = Select::new(state)
        .small()
        .placeholder(all)
        .title_prefix(prefix)
        .search_placeholder(search)
        .cleanable(true)
        .menu_width(px(PICKER_MENU))
        .menu_max_h(px(420.))
        .accessibility_label(prefix.trim_end_matches([':', ' ']).to_string())
        .when(on, |s| s.border_color(theme.primary).bg(theme.primary.opacity(0.14)).font_weight(FontWeight::MEDIUM));
    let tip = current.map(|v| SharedString::from(format!("{prefix}{v}")));
    div()
        .id(id)
        .flex_none()
        .w(px(width))
        .child(select)
        .when_some(tip, |d, tip| d.hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx)))
}

/// The label of the type filter's "on a version tag" choice.
const ON_TAG: &str = "On a version tag";

/// How the list is grouped: by project then type, by project, or not.
fn group_picker(current: GroupBy, view: WeakEntity<ArgoView>) -> impl IntoElement {
    Button::new("argo-group-by").small().ghost().icon(Lucide::Layers).label(current.label()).dropdown_menu(
        move |menu, _, _| {
            [GroupBy::Type, GroupBy::Project, GroupBy::None].into_iter().fold(menu, |menu, by| {
                let view = view.clone();
                menu.item(PopupMenuItem::new(by.label()).checked(by == current).on_click(
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        let _ = view.update(cx, |this, cx| this.set_group_by(by, cx));
                    },
                ))
            })
        },
    )
}

/// What a row's menu offers beyond Refresh and Sync, from the Application as listed. Its
/// dialog reads the Application again and says what Argo CD would refuse.
#[derive(Clone, Copy)]
struct Offers {
    /// An operation runs: it can be terminated.
    terminate: bool,
    /// Auto-sync is off and a deployment precedes the newest: Argo CD allows a rollback.
    roll_back: bool,
}

impl Offers {
    fn of(app: &Summary) -> Self {
        Self { terminate: app.in_progress, roll_back: !app.automated && app.history.len() >= 2 }
    }
}

/// A row's menu: open it in Argo CD's web UI or where it deploys,
/// pick its environment's Applications (`group`: the environment, when it has several), refresh,
/// hard refresh, sync, terminate, roll back. Its actions find the Application again by its
/// key: the list may have been read again since it was drawn.
fn row_menu(
    k: &Key,
    has_destination: bool,
    offers: Offers,
    group: Option<usize>,
    view: WeakEntity<ArgoView>,
) -> impl IntoElement {
    let k = k.clone();
    let id = SharedString::from(format!("argo-menu-{}-{}-{}", k.0, k.1, k.2));
    Button::new(id).xsmall().ghost().icon(Lucide::Ellipsis).accessibility_label("More actions").dropdown_menu(
        move |menu: PopupMenu, _, _| {
            let open = {
                let (view, k) = (view.clone(), k.clone());
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    let _ = view.update(cx, |this, cx| this.open(&k, cx));
                }
            };
            let board = {
                let (view, k) = (view.clone(), k.clone());
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    let _ = view.update(cx, |this, cx| this.open_dashboard(&k, cx));
                }
            };
            let destination = {
                let (view, k) = (view.clone(), k.clone());
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    let _ = view.update(cx, |this, cx| this.open_destination(&k, cx));
                }
            };
            let pick_group = {
                let view = view.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(ix) = group {
                        let _ = view.update(cx, |this, cx| this.pick_env(ix, cx));
                    }
                }
            };
            let act = |action: ArgoAction| {
                let (view, k) = (view.clone(), k.clone());
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let _ = view.update(cx, |this, cx| this.act(&k, action, window, cx));
                }
            };
            let open_item = PopupMenuItem::new("Open in Argo CD").icon(Lucide::ExternalLink);
            let menu = menu
                .item(PopupMenuItem::new("Dashboard").icon(Lucide::LayoutDashboard).on_click(board))
                .item(open_item.on_click(open))
                .item(
                    PopupMenuItem::new("Open destination namespace")
                        .icon(Lucide::FolderOpen)
                        .disabled(!has_destination)
                        .on_click(destination),
                );
            let menu = if group.is_some() {
                menu.item(PopupMenuItem::new("Pick its Applications").icon(Lucide::ListChecks).on_click(pick_group))
            } else {
                menu
            };
            menu.separator()
                .item(PopupMenuItem::new("Refresh…").icon(Lucide::RefreshCw).on_click(act(ArgoAction::Refresh)))
                .item(
                    PopupMenuItem::new("Hard refresh…")
                        .icon(Lucide::RefreshCcwDot)
                        .on_click(act(ArgoAction::HardRefresh)),
                )
                .item(PopupMenuItem::new("Sync…").icon(Lucide::GitBranch).on_click(act(ArgoAction::Sync)))
                .item(
                    PopupMenuItem::new("Terminate…")
                        .icon(Lucide::CircleStop)
                        .disabled(!offers.terminate)
                        .on_click(act(ArgoAction::Terminate)),
                )
                .item(
                    PopupMenuItem::new("Roll back to the previous deployment…")
                        .icon(Lucide::Undo2)
                        .disabled(!offers.roll_back)
                        .on_click(act(ArgoAction::Rollback(None))),
                )
        },
    )
}

impl Render for ArgoView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.journal.is_some() {
            return v_flex().size_full().p_2().child(self.journal_view(cx));
        }
        if self.sync.as_ref().is_some_and(|g| g.shown) {
            return v_flex().size_full().p_2().child(self.sync_view(cx));
        }
        if self.grouped.is_some() {
            return v_flex().size_full().p_2().child(self.grouped_view(cx));
        }
        if self.dashboard.is_some() {
            return v_flex().size_full().p_2().child(self.dashboard_view(cx));
        }
        self.sync_pickers(window, cx);
        let theme = cx.theme().clone();
        let body: AnyElement = match &self.rows {
            None => {
                div().p_4().text_color(theme.muted_foreground).child(selectable("Reading Argo CD…")).into_any_element()
            }
            Some(rows) if rows.fleet.servers.is_empty() => self.no_server(&rows.fleet, cx),
            // No list in yet: no count, no tile, no filter at 0 (unknown is not none, #1124).
            Some(rows) if rows.fleet.apps.is_empty() && rows.fleet.read().is_empty() => div()
                .p_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(selectable(if rows.fleet.reading.is_empty() {
                    "No Argo CD server could be read, so its Applications are unknown: why is said above.".to_string()
                } else {
                    envs::summary(0, None, 0, &rows.fleet)
                }))
                .into_any_element(),
            Some(rows) => {
                let count = self.lines.len();
                let kept = (self.filter != Filter::default()).then_some(self.kept);
                let mut summary = envs::summary(rows.envs.len(), kept, rows.fleet.apps.len(), &rows.fleet);
                if kept.is_some() {
                    summary.push_str(" · filtered");
                }
                let type_errors = rows.types.errors.clone();
                let tab = |id: &'static str, label: &'static str, list: bool, cx: &mut Context<Self>| {
                    Button::new(id)
                        .small()
                        .when(self.list_shown == list, ButtonVariants::primary)
                        .when(self.list_shown != list, ButtonVariants::ghost)
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| this.show_list(list, cx)))
                };
                let top = v_flex()
                    .child(
                        h_flex()
                            .px_2()
                            .pb_2()
                            .gap_1()
                            .child(tab("argo-tab-overview", "Overview", false, cx))
                            .child(tab("argo-tab-list", "Environments", true, cx))
                            .child(div().pl_2().text_sm().child(selectable(summary))),
                    )
                    .children((!type_errors.is_empty()).then(|| {
                        div().px_2().pb_2().text_xs().text_color(theme.warning).child(selectable(format!(
                            "Environment types that don't read (Settings → Argo CD), left out: {}",
                            type_errors.join("; ")
                        )))
                    }));
                if !self.list_shown {
                    return self.page(
                        v_flex().size_full().child(top).child(div().flex_1().min_h_0().child(self.overview_view(cx))),
                        cx,
                    );
                }
                v_flex()
                    .size_full()
                    .child(top)
                    .child(div().pb_1().child(self.selection_bar(cx)))
                    .child(self.header(cx))
                    .child(
                        // Only the rows on screen are laid out: an Argo CD can hold hundreds of Applications.
                        uniform_list(
                            "argo-apps",
                            count,
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .filter_map(|i| {
                                        this.lines.get(i).copied().map(|line| match line {
                                            Line::Heading(h) => match this.headings.get(h) {
                                                Some(h) => this.heading_row(i, h, cx),
                                                None => div().into_any_element(),
                                            },
                                            Line::Env(e) => this.env_row(i, e, cx),
                                            Line::App(e, m) => this.app_row(i, e, m, cx),
                                        })
                                    })
                                    .collect()
                            }),
                        )
                        .flex_1()
                        .min_h_0(),
                    )
                    .into_any_element()
            }
        };
        self.page(body, cx)
    }
}

impl ArgoView {
    /// Show the list (`list`) or the overview, and remember which.
    fn show_list(&mut self, list: bool, cx: &mut Context<Self>) {
        self.list_shown = list;
        self.remember();
        cx.notify();
    }

    /// The page around `body`: the toolbar and the servers that could not be read.
    fn page(&self, body: impl IntoElement, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let errors = self.rows.as_ref().map_or_else(Vec::new, |r| r.fleet.errors.clone());
        let relogin = self.rows.as_ref().map_or_else(Vec::new, |r| r.fleet.relogin.clone());
        let none_read = self.rows.as_ref().is_some_and(|r| r.fleet.none_read());
        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .child(self.toolbar(cx))
            .when(!errors.is_empty(), |d| {
                d.child(
                    v_flex()
                        .px_2()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(selectable(if none_read {
                            "No Argo CD server could be read:"
                        } else {
                            "Some Argo CD servers could not be read:"
                        }))
                        .children(errors.into_iter().map(|e| div().child(selectable(e))))
                        .when(!relogin.is_empty(), |d| {
                            d.child(h_flex().gap_1().pt_1().children(relogin.into_iter().enumerate().map(
                                |(i, (base, insecure))| {
                                    let name =
                                        argo::server::Server::parse(&base).map_or_else(|_| base.clone(), |s| s.name());
                                    Button::new(("argo-reconnect", i))
                                        .xsmall()
                                        .outline()
                                        .label(format!("Reconnect {name}"))
                                        .on_click(move |_, window, cx| {
                                            crate::ui::argo_connect::open(Some((base.clone(), insecure)), window, cx);
                                        })
                                },
                            )))
                        }),
                )
            })
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the standard one.
    use super::envs::State;
    use super::{Badge, INDENT, LEAD, NAME, NAME_MIN, badges_of, capped, name_cell, name_shrink, tree_order};

    fn by_index(a: usize, b: usize) -> std::cmp::Ordering {
        a.cmp(&b)
    }

    #[test]
    fn applications_are_grouped_under_their_app_of_apps() {
        // 0: root, made 2 and 3; 3 made 1; 4 stands alone.
        let parents = [None, Some(3), Some(0), Some(0), None];
        assert_eq!(tree_order(&parents, by_index), [(0, 0), (2, 1), (3, 1), (1, 2), (4, 0)]);
        // Siblings follow the order given (by name on the page).
        let reversed = tree_order(&parents, |a, b| b.cmp(&a));
        assert_eq!(reversed, [(4, 0), (0, 0), (3, 1), (1, 2), (2, 1)]);
    }

    #[test]
    fn a_loop_of_parents_still_shows_each_application_once() {
        // 0 and 1 name each other, 2 names itself, 3 names one that isn't there.
        let parents = [Some(1), Some(0), Some(2), Some(9)];
        let order = tree_order(&parents, by_index);
        let mut seen: Vec<usize> = order.iter().map(|(i, _)| *i).collect();
        seen.sort_unstable();
        assert_eq!(seen, [0, 1, 2, 3]);
    }

    #[test]
    fn a_row_shows_its_two_worst_badges_and_counts_the_others() {
        let all = State { out_of_sync: true, degraded: true, failed: true, running: true, ..State::default() };
        let badges = badges_of(all);
        assert_eq!(badges, [Badge::Failed, Badge::Degraded, Badge::OutOfSync, Badge::Syncing]);
        assert_eq!(capped(&badges), (&[Badge::Failed, Badge::Degraded][..], 2));
        // Out of sync and running: both fit, no "+N".
        let two = badges_of(State { out_of_sync: true, running: true, ..State::default() });
        assert_eq!(capped(&two), (&[Badge::OutOfSync, Badge::Syncing][..], 0));
        // Failed comes before out of sync whatever else is on; a degraded tree counts.
        let three = badges_of(State { out_of_sync: true, failed: true, tree_degraded: true, ..State::default() });
        assert_eq!(capped(&three), (&[Badge::Failed, Badge::Degraded][..], 1));
        assert_eq!(capped(&badges_of(State::default())), (&[][..], 0));
    }

    #[test]
    fn name_cells_end_where_the_header_s_does() {
        // Environments sit up to two headings deep, their Applications a few levels more.
        for depth in 0..=5 {
            let indent = INDENT * depth as f32;
            assert_eq!(indent + LEAD + name_cell(indent), NAME, "depth {depth}");
        }
    }

    /// In a narrow window, every name cell gives up as much as the header's (its share is its
    /// shrink factor times its width) and ends where the header's does at the narrowest, so
    /// the columns after them stay lined up instead of being cut at the row's edge.
    #[test]
    fn name_cells_shrink_alike_and_stop_where_the_header_s_does() {
        let (header_shrink, header_min) = name_shrink(NAME);
        assert_eq!(header_min, NAME_MIN);
        for depth in 0..=5 {
            let indent = INDENT * depth as f32;
            let width = name_cell(indent);
            let (shrink, min) = name_shrink(width);
            assert!((shrink * width - header_shrink * NAME).abs() < 1e-3, "depth {depth}");
            assert_eq!(indent + LEAD + min, NAME_MIN, "depth {depth}");
            assert!(min < width, "depth {depth}");
        }
        // As much as a Destination column (220 px, it shrinks too).
        assert!((header_shrink * NAME - 220.).abs() < 1e-3);
    }
}

/// Rules that hold for any parents, however tangled.
#[cfg(test)]
mod properties {
    use super::envs::State;
    use super::{BADGES_SHOWN, badges_of, capped, tree_order};
    use proptest::prelude::*;

    proptest! {
        /// No more than `BADGES_SHOWN` badges, the worst ones in order, and the rest counted.
        #[test]
        fn badges_are_capped_worst_first(out_of_sync: bool, degraded: bool, failed: bool, running: bool, tree_degraded: bool) {
            let all = badges_of(State { out_of_sync, degraded, failed, running, tree_degraded, ..State::default() });
            let (shown, more) = capped(&all);
            prop_assert!(shown.len() <= BADGES_SHOWN);
            prop_assert_eq!(shown.len() + more, all.len());
            prop_assert_eq!(shown, &all[..shown.len()]);
            prop_assert!(all.windows(2).all(|p| p[0] < p[1]));
        }

        /// Every Application is listed once, under its parent when it has one outside a loop.
        #[test]
        fn every_application_is_shown_once(parents in proptest::collection::vec(proptest::option::of(0usize..12), 0..12)) {
            let order = tree_order(&parents, |a, b| a.cmp(&b));
            let mut ixs: Vec<usize> = order.iter().map(|(i, _)| *i).collect();
            ixs.sort_unstable();
            prop_assert_eq!(ixs, (0..parents.len()).collect::<Vec<_>>());
            // A child right after a shallower row is one level below it.
            for pair in order.windows(2) {
                prop_assert!(pair[1].1 <= pair[0].1 + 1);
            }
        }
    }
}

// View tests need the toolkit's test support, which the `dev` feature turns on.
#[cfg(all(test, feature = "dev"))]
mod wake_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use gpui_kit::TestAppContext;

    use super::{TICK, news_or_tick};

    /// The page looks at its feeds the moment one has news, not on its next tick: the first
    /// rows show as soon as Argo CD answered (#1249). With no news, the tick still comes.
    #[gpui_kit::test]
    fn the_page_wakes_on_news_and_on_its_tick(cx: &mut TestAppContext) {
        let (send, mut news) = tokio::sync::watch::channel(0u64);
        let exec = cx.executor();
        let woke = Arc::new(AtomicUsize::new(0));
        let seen = woke.clone();
        cx.executor()
            .spawn(async move {
                news_or_tick(&exec, &mut news).await;
                seen.store(1, Ordering::SeqCst);
                news_or_tick(&exec, &mut news).await;
                seen.store(2, Ordering::SeqCst);
            })
            .detach();
        cx.run_until_parked();
        assert_eq!(woke.load(Ordering::SeqCst), 0, "woke with no news and no tick");
        send.send_modify(|n| *n += 1);
        cx.run_until_parked();
        assert_eq!(woke.load(Ordering::SeqCst), 1, "news waited for the tick");
        cx.executor().advance_clock(TICK - Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(woke.load(Ordering::SeqCst), 1, "woke before its tick with no news");
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(woke.load(Ordering::SeqCst), 2, "no news, and the tick never came");
    }
}
