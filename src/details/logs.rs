//! Log viewer: merged streams of one or more pods, filters, find, histogram.

use crate::ui::selectable::selectable;
use futures::StreamExt as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::Select;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use kube::Client;

use crate::k8s;
use crate::k8s::TaskGuard;
use crate::ui::container_select::{ContainerSelect, container_select};
use crate::ui::selectable::SelectableLine;

mod model;
use model::*;

pub(super) const MAX_LOG_LINES: usize = 50_000;

/// Pods one page follows at most: each is a connection and its own tail of lines.
pub(super) const MAX_LOG_PODS: usize = 50;
/// The most stream messages taken in one update.
const MSG_BATCH: usize = 1024;

/// The pods whose logs a page follows: all of them, or past the limit the running ones
/// first, newest first.
pub(super) fn followed_pods(pods: &[serde_json::Value]) -> Vec<&serde_json::Value> {
    follow_first(pods.iter().collect(), |p: &&serde_json::Value| {
        let running = p.pointer("/status/phase").and_then(|v| v.as_str()) == Some("Running");
        let created = p.pointer("/metadata/creationTimestamp").and_then(|v| v.as_str()).unwrap_or_default();
        (running, created.to_string())
    })
}

/// `pods` as a page follows them: all of them in their order, or past `MAX_LOG_PODS` the
/// running ones first, newest first. `key` says whether a pod runs and when it was made
/// (RFC 3339, which sorts as text).
pub(super) fn follow_first<T>(mut pods: Vec<T>, key: impl Fn(&T) -> (bool, String)) -> Vec<T> {
    if pods.len() > MAX_LOG_PODS {
        pods.sort_by_cached_key(|p| std::cmp::Reverse(key(p)));
        pods.truncate(MAX_LOG_PODS);
    }
    pods
}

/// Distinct colors for pod prefixes in multi-pod logs.
pub(super) fn pod_color(ix: usize, cx: &App) -> Hsla {
    let t = cx.theme();
    [t.blue, t.success, t.warning, t.danger, hsla(0.78, 0.6, 0.6, 1.), hsla(0.5, 0.6, 0.45, 1.)][ix % 6]
}

/// One row's height in a uniform list whose content is `rows` rows of `contents` in all.
fn row_height(contents: Pixels, rows: usize) -> Option<Pixels> {
    (rows > 0 && contents > px(0.)).then(|| contents * (1. / rows as f32))
}

pub(super) const SINCE: [(&str, Option<i64>); 6] = [
    ("Tail", None),
    ("5m", Some(300)),
    ("15m", Some(900)),
    ("1h", Some(3600)),
    ("6h", Some(21600)),
    ("24h", Some(86400)),
];

/// Where a pod of a view of pods from several places is: its cluster and namespace.
#[derive(Clone)]
pub(crate) struct PodPlace {
    pub(crate) context: String,
    pub(crate) client: Client,
    pub(crate) ns: String,
}

/// A pod to follow in a view of pods from several places (the logs of checked rows): where
/// it is, its name and its containers, default first.
#[derive(Clone)]
pub(crate) struct PlacedPod {
    pub(crate) place: PodPlace,
    pub(crate) name: String,
    pub(crate) containers: Vec<String>,
}

/// The container picker's first choice in a view of pods from several places: each pod
/// reads its own default container. Container names never have spaces.
const EACH_DEFAULT: &str = "Each pod's default";

/// The widest the column of tags gets, and the width of one of its characters.
const TAG_MAX_WIDTH: f32 = 360.;
const TAG_CHAR_WIDTH: f32 = 7.2;

pub struct LogsView {
    /// Minimum level shown; None shows every line.
    pub(super) min_level: Option<Level>,
    pub(super) since: Option<i64>,
    pub(super) client: Client,
    pub(super) ns: String,
    /// Each pod's cluster and namespace when they are not all in `client` and `ns` (the
    /// logs of checked rows); empty on an object's page.
    pub(super) places: Vec<PodPlace>,
    /// With `places`: what each pod's lines say they come from (`source_tags`), and the
    /// width of their column.
    pub(super) tags: Vec<SharedString>,
    tag_width: f32,
    /// One pod or all pods of a workload.
    pub(super) pods: Vec<String>,
    /// Pods past `MAX_LOG_PODS`, not followed; the status line says so.
    pub(super) left_out: usize,
    /// Each pod's containers, default first (empty when not known).
    pub(super) pod_containers: Vec<Vec<String>>,
    /// The first pod's containers; the chosen one is read from every pod that has it.
    pub(super) containers: Option<ContainerSelect>,
    /// The containers the picker offers (`set_containers`).
    pub(super) container_names: Vec<String>,
    pub(super) _containers_sub: Option<Subscription>,
    pub(super) container: Option<String>,
    pub(super) previous: bool,
    pub(super) follow: bool,
    pub(super) search: Entity<InputState>,
    /// Find: highlights matches in the shown lines, Enter / Shift+Enter move between them.
    pub(super) find: Entity<InputState>,
    pub(super) find_case: bool,
    pub(super) find_regex: bool,
    pub(super) find_re: Option<regex::Regex>,
    pub(super) find_error: Option<SharedString>,
    /// The current find hit (index into the buffer's hits).
    pub(super) find_cur: usize,
    /// The lines, the shown rows and the find hits.
    pub(super) buf: LogBuffer,
    /// Where each pod's stream is (connecting, reconnecting, ended…).
    pub(super) pod_states: Vec<StreamState>,
    /// Why the container list could not be read; it is read again when streams restart.
    pub(super) status: Option<SharedString>,
    pub(super) reload_containers: bool,
    pub(super) scroll: UniformListScrollHandle,
    /// Rows in the unwrapped list at its last layout (its content height is this many rows).
    pub(super) uniform_rows: usize,
    /// The shown lines are not all from today: their times say the date.
    pub(super) dated: bool,
    /// Wrap long lines (variable-height list).
    pub(super) wrap: bool,
    pub(super) wrap_list: ListState,
    /// Show JSON lines as "message key=value…".
    pub(super) pretty_json: bool,
    /// Not streaming: never shown yet, or its page is hidden.
    pub(super) paused: bool,
    pub(super) streams: Vec<TaskGuard>,
    pub(super) _merge: Option<Task<()>>,
    pub(super) _subs: Vec<Subscription>,
    pub(super) _load: Option<Task<()>>,
}

impl LogsView {
    pub(super) fn new(
        client: Client,
        ns: String,
        pods: Vec<(String, Vec<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(client, ns, pods, window, cx);
        // Streams start when the Logs tab is first shown (`resume`).
        this.load_containers(window, cx);
        this
    }

    /// The logs of pods from several namespaces and clusters (the checked rows), `left_out`
    /// more not followed. Their containers are known: none are listed. Streams start when
    /// the page is first shown (`resume`). `home` stands in for a place when there are no
    /// pods.
    pub(crate) fn of_places(
        home: PodPlace,
        pods: Vec<PlacedPod>,
        left_out: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(home.client, home.ns, Vec::new(), window, cx);
        this.put_places(pods, left_out, window, cx);
        this
    }

    /// Follow other pods from several places (their pods found again); streams restart when
    /// they were running.
    pub(crate) fn set_places(
        &mut self,
        pods: Vec<PlacedPod>,
        left_out: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.put_places(pods, left_out, window, cx);
        // Lines point at pods by index: they belong to the old list.
        self.buf.clear();
        self.wrap_list.reset(0);
        if self.paused {
            self.recompute_matches(cx);
        } else {
            self.restart(cx);
        }
    }

    fn put_places(&mut self, pods: Vec<PlacedPod>, left_out: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.left_out = left_out;
        self.pods = pods.iter().map(|p| p.name.clone()).collect();
        self.pod_containers = pods.iter().map(|p| p.containers.clone()).collect();
        self.places = pods.into_iter().map(|p| p.place).collect();
        self.pod_states = vec![StreamState::Connecting; self.pods.len()];
        self.buf.set_merge(self.pods.len() > 1);
        // Every container of the pods, each once: the one picked is read from the pods
        // that have it, the others read their default one.
        let mut names: Vec<String> = Vec::new();
        for c in self.pod_containers.iter().flatten() {
            if !names.contains(c) {
                names.push(c.clone());
            }
        }
        if self.container.as_ref().is_some_and(|c| !names.contains(c)) {
            self.container = None;
        }
        let offered: Vec<String> = std::iter::once(EACH_DEFAULT.to_string()).chain(names.iter().cloned()).collect();
        let current = self.container.clone().unwrap_or_else(|| EACH_DEFAULT.to_string());
        let picker = if names.len() > 1 {
            container_select(&offered, Some(current.as_str()), window, cx, |this, name, _, cx| {
                this.container = (name != EACH_DEFAULT).then_some(name);
                this.restart(cx);
            })
        } else {
            None
        };
        (self.containers, self._containers_sub) = picker.unzip();
        self.container_names = names;
        self.update_tags();
        cx.notify();
    }

    /// The tags of a view of pods from several places, for the containers read now.
    fn update_tags(&mut self) {
        if self.places.is_empty() {
            return;
        }
        let reads = self.reads();
        let sources: Vec<Source<'_>> = self
            .places
            .iter()
            .zip(&reads)
            .map(|(place, (pod, container))| Source {
                context: &place.context,
                namespace: &place.ns,
                pod,
                container: container.as_deref(),
            })
            .collect();
        let tags = source_tags(&sources);
        let longest = tags.iter().map(|t| t.chars().count()).max().unwrap_or(0);
        self.tag_width = (longest as f32 * TAG_CHAR_WIDTH + 8.).min(TAG_MAX_WIDTH);
        self.tags = tags.into_iter().map(Into::into).collect();
    }

    fn build(
        client: Client,
        ns: String,
        pods: Vec<(String, Vec<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (pods, pod_containers): (Vec<String>, Vec<Vec<String>>) = pods.into_iter().unzip();
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Find in logs… (several words; !word excludes)"));
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find…"));
        let subs = vec![
            cx.subscribe_in(&search, window, |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.recompute_matches(cx);
                }
            }),
            cx.subscribe_in(&find, window, |this, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::Change => {
                    this.find_cur = 0;
                    this.compile_find(cx);
                    this.jump_to_hit(cx);
                }
                InputEvent::PressEnter { shift, .. } => this.step_find(if *shift { -1 } else { 1 }, cx),
                _ => {}
            }),
        ];
        let mut buf = LogBuffer::new(MAX_LOG_LINES);
        buf.set_merge(pods.len() > 1);
        Self {
            min_level: None,
            since: None,
            client,
            ns,
            places: Vec::new(),
            tags: Vec::new(),
            tag_width: 0.,
            pod_states: vec![StreamState::Connecting; pods.len()],
            pods,
            left_out: 0,
            pod_containers,
            containers: None,
            container_names: Vec::new(),
            _containers_sub: None,
            container: None,
            previous: false,
            follow: true,
            search,
            find,
            find_case: false,
            find_regex: false,
            find_re: None,
            find_error: None,
            find_cur: 0,
            buf,
            status: None,
            reload_containers: false,
            scroll: UniformListScrollHandle::new(),
            uniform_rows: 0,
            dated: false,
            wrap: cfg!(feature = "dev") && std::env::var("RECOUVRANCE_LOG_WRAP").is_ok(),
            wrap_list: ListState::new(0, ListAlignment::Top, px(400.)),
            pretty_json: true,
            paused: true,
            streams: Vec::new(),
            _merge: None,
            _subs: subs,
            _load: None,
        }
    }

    /// Stop streaming (lines are kept).
    pub fn pause(&mut self) {
        if !self.paused {
            self.paused = true;
            self.streams.clear();
            self._merge = None;
        }
    }

    /// Start or restart streaming.
    pub fn resume(&mut self, cx: &mut Context<Self>) {
        if self.paused {
            self.restart(cx);
        }
    }

    /// Follow another set of pods (a workload's after a rollout or a scale), each with its
    /// containers; streams restart when they were running. Same pods in another order
    /// change nothing.
    pub(super) fn set_pods(
        &mut self,
        mut pods: Vec<(String, Vec<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        pods.sort();
        let mut current: Vec<(String, Vec<String>)> =
            self.pods.iter().cloned().zip(self.pod_containers.iter().cloned()).collect();
        current.sort();
        if pods == current {
            return;
        }
        let before = self.reads();
        let first = self.pod_containers.first().cloned();
        (self.pods, self.pod_containers) = pods.into_iter().unzip();
        // A container listing still running is for the old first pod.
        self._load = None;
        // A rollout can rename the containers: choose among the new first pod's.
        if let Some(names) =
            self.pod_containers.first().filter(|n| !n.is_empty() && Some(*n) != first.as_ref()).cloned()
        {
            self.set_containers(names, window, cx);
        }
        // Only the containers were filled in (a pod page's first read): the streams read
        // the same, and the lines they brought stay.
        if same_reads(&before, &self.reads(), &self.pod_containers) {
            return;
        }
        self.buf.set_merge(self.pods.len() > 1);
        self.pod_states = vec![StreamState::Connecting; self.pods.len()];
        // Lines point at pods by index: they belong to the old list.
        self.buf.clear();
        self.wrap_list.reset(0);
        if self.paused {
            self.recompute_matches(cx);
        } else {
            self.restart(cx);
        }
    }

    pub(super) fn load_containers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Pods from several places come with their containers.
        let Some(first) = self.pods.first().filter(|_| self.places.is_empty()) else { return };
        let fut = k8s::containers(self.client.clone(), self.ns.clone(), first.clone());
        self._load = Some(cx.spawn_in(window, async move |this, cx| {
            let result = fut.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(names) => {
                    this.status = None;
                    let before = this.reads();
                    // The listing is the first pod's.
                    let mut known = this.pod_containers.clone();
                    if let Some(first) = known.first_mut().filter(|k| k.is_empty()) {
                        first.clone_from(&names);
                    }
                    this.set_containers(names, window, cx);
                    if !this.paused && !same_reads(&before, &this.reads(), &known) {
                        this.restart(cx);
                    }
                }
                Err(e) => {
                    this.status = Some(format!("Containers not listed: {}", k8s::short_error(&e)).into());
                    cx.notify();
                }
            });
        }));
    }

    /// What each stream reads: its pod and the container named.
    fn reads(&self) -> Vec<(String, Option<String>)> {
        let containers = |ix: usize| self.pod_containers.get(ix).map_or(&[][..], Vec::as_slice);
        let pods = self.pods.iter().enumerate();
        pods.map(|(ix, pod)| (pod.clone(), container_for(self.container.as_deref(), containers(ix)))).collect()
    }

    /// The containers to choose from (the pod's default one first, as `k8s::containers` and
    /// the pod lists give them); the choice stays when the new list has it, else the default.
    fn set_containers(&mut self, names: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if names == self.container_names {
            return;
        }
        let default = names.first();
        if self.container.as_ref().is_none_or(|c| !names.contains(c)) {
            self.container = default.cloned();
        }
        let picker = container_select(&names, self.container.as_deref(), window, cx, |this, name, _, cx| {
            this.container = Some(name);
            this.restart(cx);
        });
        (self.containers, self._containers_sub) = picker.unzip();
        self.container_names = names;
        cx.notify();
    }

    pub(super) fn restart(&mut self, cx: &mut Context<Self>) {
        self.paused = false;
        self.buf.clear();
        // Rows start over: remeasure the wrapped list.
        self.wrap_list.reset(0);
        // The next render reads the container list again (it needs the window).
        self.reload_containers = self.status.is_some();
        self.pod_states = vec![StreamState::Connecting; self.pods.len()];
        self.streams.clear();
        self.update_tags();
        let mut receivers = Vec::new();
        // The chosen container from each pod that has it; the others show their default one.
        let home = (self.client.clone(), self.ns.clone());
        let places: Vec<(Client, String)> = self.places.iter().map(|p| (p.client.clone(), p.ns.clone())).collect();
        for (ix, ((client, ns), pod, container)) in stream_plan(&home, &places, self.reads()).into_iter().enumerate() {
            let (guard, rx) = k8s::stream_logs(client, ns, pod, container, self.previous, self.since);
            self.streams.push(guard);
            receivers.push(rx.map(move |m| (ix, m)).boxed());
        }
        // Every message ready by the time the view runs is taken in one update: one merge a
        // pod and one redraw, however many single lines the pods sent.
        let mut merged = futures::stream::select_all(receivers).ready_chunks(MSG_BATCH);
        let task = cx.spawn(async move |this, cx| {
            while let Some(batch) = merged.next().await {
                let alive = this.update(cx, |this, cx| {
                    let Coalesced { lines, states } = coalesce(batch);
                    for (ix, state) in states {
                        if let Some(s) = this.pod_states.get_mut(ix) {
                            *s = state;
                        }
                    }
                    for (ix, lines) in lines {
                        this.add_lines(ix, lines, cx);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        self._merge = Some(task);
        cx.notify();
    }

    /// New lines from pod `ix`: only they are filtered and searched.
    fn add_lines(&mut self, ix: usize, lines: Vec<String>, cx: &mut Context<Self>) {
        // Where the reader is, to keep it on the same lines when rows move: the top row
        // of each list and the current hit's row.
        let top = self.wrap_list.logical_scroll_top();
        let uniform_top = self.uniform_top();
        let hit = self.buf.hits().get(self.find_cur).copied();
        let mut rows = [Some(top.item_ix), uniform_top, hit];
        let before = self.buf.shown_len();
        let pushed = self.buf.push_keeping(ix, lines, &mut rows);
        let count = self.buf.shown_len();
        if pushed.dropped_rows > 0 || pushed.merged {
            // Rows moved: their measured heights no longer apply; put the view back.
            self.wrap_list.reset(count);
            let [wrap_row, uniform_row, hit_row] = rows;
            if hit.is_some() {
                self.find_cur = hit_at(self.buf.hits(), hit_row.unwrap_or(0));
            }
            self.keep_view(top, wrap_row, uniform_top.map(|before| (before, uniform_row.unwrap_or(0))));
        } else {
            // Appended (or rows after `first_row` refiltered): measured rows above stay.
            let from = pushed.first_row.min(before);
            self.wrap_list.splice(from..before, count - from);
        }
        self.after_rows_changed(cx);
    }

    /// The row at the top of the (unwrapped) list, from its scroll offset.
    fn uniform_top(&self) -> Option<usize> {
        let h = self.uniform_row_height()?;
        let offset = self.scroll.0.borrow().base_handle.offset();
        Some((-offset.y / h).max(0.) as usize)
    }

    /// One row's height in the unwrapped list, from its last layout.
    fn uniform_row_height(&self) -> Option<Pixels> {
        let contents = self.scroll.0.borrow().last_item_size?.contents.height;
        row_height(contents, self.uniform_rows)
    }

    /// After rows moved (lines merged in or dropped): keep the view on the same lines.
    /// `top` is the wrapped list's scroll top from before and `wrap_row` its row now
    /// (None when that line went away); `uniform` the unwrapped list's top row before
    /// and now.
    pub(super) fn keep_view(&mut self, top: ListOffset, wrap_row: Option<usize>, uniform: Option<(usize, usize)>) {
        if self.follow {
            return;
        }
        if let (Some(h), Some((before, now))) = (self.uniform_row_height(), uniform) {
            let base = self.scroll.0.borrow().base_handle.clone();
            let mut offset = base.offset();
            offset.y = (offset.y - h * (now as f32 - before as f32)).min(px(0.));
            base.set_offset(offset);
        }
        let (item_ix, offset_in_item) = match wrap_row {
            Some(ix) => (ix, top.offset_in_item),
            None => (0, px(0.)),
        };
        self.wrap_list.scroll_to(ListOffset { item_ix, offset_in_item });
    }

    /// The search or level changed: every line is filtered again.
    pub(super) fn recompute_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_string();
        self.buf.set_filter(&query, self.min_level);
        self.wrap_list.reset(self.buf.shown_len());
        self.after_rows_changed(cx);
    }

    /// Keep the current hit in range and, when following, the last line in view.
    fn after_rows_changed(&mut self, cx: &mut Context<Self>) {
        let hits = self.buf.hits().len();
        if self.find_cur >= hits {
            self.find_cur = hits.saturating_sub(1);
        }
        let count = self.buf.shown_len();
        if self.follow && count > 0 {
            self.scroll.scroll_to_item(count - 1, ScrollStrategy::Bottom);
            self.wrap_list.scroll_to_reveal_item(count - 1);
        }
        cx.notify();
    }

    /// Build the find matcher from the input and toggles, then locate the hits.
    pub(super) fn compile_find(&mut self, cx: &mut Context<Self>) {
        let q = self.find.read(cx).value().to_string();
        self.find_error = None;
        self.find_re = if q.is_empty() {
            None
        } else {
            // Find searches the shown text, where readable JSON keeps value spaces non-breaking.
            let pattern = nbsp_tolerant(&if self.find_regex { q } else { regex::escape(&q) });
            match regex::RegexBuilder::new(&pattern).case_insensitive(!self.find_case).build() {
                Ok(re) => Some(re),
                Err(e) => {
                    self.find_error =
                        Some(e.to_string().lines().last().unwrap_or("invalid regex").trim().to_string().into());
                    None
                }
            }
        };
        self.buf.set_find(self.find_re.clone(), self.pretty_json);
        if self.find_cur >= self.buf.hits().len() {
            self.find_cur = self.buf.hits().len().saturating_sub(1);
        }
        cx.notify();
    }

    pub(super) fn step_find(&mut self, by: isize, cx: &mut Context<Self>) {
        let n = self.buf.hits().len();
        if n == 0 {
            return;
        }
        self.find_cur = (self.find_cur as isize + by).rem_euclid(n as isize) as usize;
        self.jump_to_hit(cx);
    }

    /// Scroll to the current hit; following stops so the view stays there.
    pub(super) fn jump_to_hit(&mut self, cx: &mut Context<Self>) {
        if let Some(&row) = self.buf.hits().get(self.find_cur) {
            self.follow = false;
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
            self.wrap_list.scroll_to_reveal_item(row);
        }
        cx.notify();
    }

    /// Find matches as highlight ranges over `text` (the current hit stronger).
    pub(super) fn find_highlights(&self, text: &str, row: usize) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
        let Some(re) = &self.find_re else { return Vec::new() };
        let current = self.buf.hits().get(self.find_cur) == Some(&row);
        // The bright amber in both themes: the light theme's own is deep, made for text, and
        // the line's text would not read on it.
        let amber = crate::app::bright_status().warning;
        let bg = if current { amber.opacity(0.75) } else { amber.opacity(0.3) };
        re.find_iter(text)
            .filter(|m| !m.is_empty())
            .map(|m| (m.range(), HighlightStyle { background_color: Some(bg), ..Default::default() }))
            .collect()
    }

    /// One log row: time, pod, then the line (JSON made readable when enabled).
    pub(super) fn render_line(&self, i: usize, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let Some(l) = self.buf.shown(i) else { return div().into_any_element() };
        let time = l.time.map_or_default(|t| log_time(t, self.dated, &jiff::tz::TimeZone::system()));
        let tag = (self.pods.len() > 1).then(|| self.short_tag(l.src));
        let base = match l.level {
            Some(Level::Error) => Some(theme.danger),
            Some(Level::Warn) => Some(theme.warning),
            _ => None,
        };
        let text: AnyElement = if let Some((line, fields_at)) = self.pretty_json.then(|| l.readable()).flatten() {
            let mut highlights = Vec::new();
            if let Some(c) = base {
                highlights.push((0..fields_at, HighlightStyle { color: Some(c), ..Default::default() }));
            }
            // Keys in blue.
            let mut pos = fields_at;
            for part in line[fields_at..].split(' ') {
                if let Some(eq) = part.find('=') {
                    highlights
                        .push((pos..pos + eq + 1, HighlightStyle { color: Some(theme.blue), ..Default::default() }));
                }
                pos += part.len() + 1;
            }
            let found = self.find_highlights(line, i);
            SelectableLine::new(
                ElementId::NamedInteger("log-line".into(), l.id),
                i as u64,
                line.clone(),
                merge_highlights(highlights, found),
            )
            .into_any_element()
        } else {
            let colored = base.map(|c| (0..l.text.len(), HighlightStyle { color: Some(c), ..Default::default() }));
            let found = self.find_highlights(&l.text, i);
            let highlights = merge_highlights(colored.into_iter().collect(), found);
            SelectableLine::new(ElementId::NamedInteger("log-line".into(), l.id), i as u64, l.text.clone(), highlights)
                .into_any_element()
        };
        h_flex()
            .id(i)
            .gap_2()
            .items_start()
            .when(!self.wrap, Styled::whitespace_nowrap)
            .when(crate::settings::get().log_timestamps, |d| {
                let w = if self.dated { 108. } else { 56. };
                d.child(div().w(px(w)).flex_shrink_0().text_color(theme.muted_foreground).child(selectable(time)))
            })
            .when_some(tag, |d, (tag, w)| {
                d.child(
                    div()
                        .w(px(w))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(pod_color(l.src, cx))
                        .child(selectable(tag)),
                )
            })
            .child(div().when(self.wrap, |d| d.flex_1().min_w_0()).child(text))
            .into_any_element()
    }
}

/// Combine color highlights with find backgrounds into sorted, non-overlapping ranges.
pub(super) fn merge_highlights(
    base: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    extra: Vec<(std::ops::Range<usize>, HighlightStyle)>,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    if extra.is_empty() {
        return base;
    }
    let mut cuts: Vec<usize> = base.iter().chain(&extra).flat_map(|(r, _)| [r.start, r.end]).collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let mut style = HighlightStyle::default();
        let mut any = false;
        for (r, s) in base.iter().chain(&extra) {
            if r.start <= a && b <= r.end {
                style = style.highlight(*s);
                any = true;
            }
        }
        if any {
            out.push((a..b, style));
        }
    }
    out
}

impl LogsView {
    /// What a row says its line comes from, and the width of that column: the end of the
    /// pod's name on an object's page, else its tag.
    fn short_tag(&self, src: usize) -> (SharedString, f32) {
        if let Some(tag) = self.tags.get(src).filter(|_| !self.places.is_empty()) {
            return (tag.clone(), self.tag_width);
        }
        let pod = self.pods.get(src).map_or_default(String::as_str);
        (pod.rsplit('-').next().unwrap_or(pod).to_string().into(), 48.)
    }

    /// Where a line comes from, in full: its pod, or its tag in a view of pods from several
    /// places.
    fn full_tag(&self, src: usize) -> &str {
        if !self.places.is_empty()
            && let Some(tag) = self.tags.get(src)
        {
            return tag.as_ref();
        }
        self.pods.get(src).map_or_default(String::as_str)
    }

    /// The lines currently shown (after search and level filters), with time and pod.
    pub(super) fn shown_text(&self) -> String {
        let multi = self.pods.len() > 1;
        self.buf
            .shown_lines()
            .map(|l| {
                let time = l.time.map_or_default(|t| t.to_string());
                let pod = self.full_tag(l.src);
                if multi { format!("{time} {pod} {}", l.text) } else { format!("{time} {}", l.text) }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn save_to_downloads(&self) -> std::io::Result<std::path::PathBuf> {
        use std::io::Write as _;
        let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S");
        let name = match self.pods.as_slice() {
            [one] => one.clone(),
            many if !self.places.is_empty() => format!("logs-{}pods", many.len()),
            many => format!("{}-{}pods", self.ns, many.len()),
        };
        // Private (logs often hold tokens) and never over an earlier save.
        let (mut f, path) =
            crate::private_files::create_new_in(&crate::paths::downloads_dir(), &format!("{name}-{stamp}.log"))?;
        f.write_all(self.shown_text().as_bytes())?;
        Ok(path)
    }

    /// Line counts over time (computed once per change of the shown lines).
    pub(super) fn render_histogram(&mut self, cx: &App) -> AnyElement {
        let tz = jiff::tz::TimeZone::system();
        let Some((buckets, first, last)) = self.buf.histogram() else {
            self.dated = false;
            return div().into_any_element();
        };
        let dated = needs_date(*first, *last, &tz, jiff::Timestamp::now().to_zoned_datetime(tz.clone()).date());
        let max = buckets.iter().map(|b| b.0).max().unwrap_or(1).max(1) as f32;
        let theme = cx.theme();
        let fmt = |t: jiff::Timestamp| log_time(t, dated, &tz);
        let out = v_flex()
            .gap_0p5()
            .child(h_flex().h(px(36.)).items_end().gap(px(1.)).children(buckets.iter().map(|&(total, errors)| {
                let h = total as f32 / max;
                let err = if total > 0 { errors as f32 / total as f32 } else { 0. };
                v_flex()
                    .flex_1()
                    .h(relative(h.max(if total > 0 { 0.04 } else { 0. })))
                    .rounded_t_sm()
                    .overflow_hidden()
                    .bg(theme.blue.opacity(0.35))
                    .child(div().w_full().h(relative(1. - err)))
                    .child(div().w_full().flex_1().bg(theme.danger.opacity(0.8)))
            })))
            .child(
                h_flex()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(selectable(fmt(*first)))
                    .child(div().flex_1())
                    .child(selectable(fmt(*last))),
            )
            .into_any_element();
        self.dated = dated;
        out
    }

    /// The streams' state; pods from several places are named by their whole tag, so a
    /// failing cluster is told apart from another with pods of the same name.
    fn streams_status(&self) -> Option<String> {
        if self.places.is_empty() {
            stream_status(&self.pods, true, &self.pod_states)
        } else {
            stream_status(&self.tags, false, &self.pod_states)
        }
    }

    /// The status line: pods left out, the streams' state and a container list error.
    fn status_text(&self) -> Option<SharedString> {
        let followed = self.pods.len();
        let capped = (self.left_out > 0).then(|| format!("Following {followed} of {} pods", followed + self.left_out));
        let parts: Vec<String> = [capped, self.streams_status(), self.status.as_ref().map(ToString::to_string)]
            .into_iter()
            .flatten()
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · ").into())
    }
}

impl Render for LogsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.reload_containers) {
            self.load_containers(window, cx);
        }
        let count = self.buf.shown_len();
        if !self.wrap {
            self.uniform_rows = count;
        }
        let mono = cx.theme().mono_font_family.clone();
        let muted = cx.theme().muted_foreground;
        let multi = self.pods.len() > 1;
        let histogram = self.render_histogram(cx);
        let hits = self.buf.hits().len();
        v_flex()
            .size_full()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .when_some(self.containers.clone(), |d, s| {
                        d.child(div().w(px(180.)).child(Select::new(&s).small()))
                    })
                    .when(multi, |d| {
                        d.child(
                            div().text_xs().text_color(muted).child(selectable(format!("{} pods", self.pods.len()))),
                        )
                    })
                    .child(div().flex_1().child(Input::new(&self.search).small().cleanable(true)))
                    .child(Checkbox::new("follow").label("Follow").checked(self.follow).on_click(cx.listener(
                        |this, checked: &bool, _, cx| {
                            this.follow = *checked;
                            this.after_rows_changed(cx);
                        },
                    )))
                    .child(Checkbox::new("previous").label("Previous").checked(self.previous).on_click(cx.listener(
                        |this, checked: &bool, _, cx| {
                            this.previous = *checked;
                            this.restart(cx);
                        },
                    )))
                    .child(Checkbox::new("wrap").label("Wrap").checked(self.wrap).on_click(cx.listener(
                        |this, v: &bool, _, cx| {
                            this.wrap = *v;
                            this.wrap_list.reset(this.buf.shown_len());
                            this.after_rows_changed(cx);
                        },
                    )))
                    .child(Checkbox::new("pretty-json").label("Readable JSON").checked(self.pretty_json).on_click(
                        cx.listener(|this, v: &bool, _, cx| {
                            this.pretty_json = *v;
                            this.wrap_list.reset(this.buf.shown_len());
                            this.compile_find(cx);
                            this.after_rows_changed(cx);
                        }),
                    ))
                    .child(
                        Button::new("reload")
                            .small()
                            .ghost()
                            .label("Reload")
                            .on_click(cx.listener(|this, _, _, cx| this.restart(cx))),
                    )
                    .child(
                        Button::new("copy-logs")
                            .small()
                            .ghost()
                            .icon(assets::IconName::Copy)
                            .accessibility_label("Copy the shown lines")
                            .tooltip("Copy the shown lines")
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(this.shown_text()));
                            })),
                    )
                    .child(
                        Button::new("save-logs")
                            .small()
                            .ghost()
                            .icon(assets::IconName::Download)
                            .accessibility_label("Save the shown lines")
                            .tooltip("Save the shown lines to ~/Downloads")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let note = match this.save_to_downloads() {
                                    Ok(path) => crate::ui::selectable::success(format!("Saved {}", path.display())),
                                    Err(e) => crate::ui::selectable::error(format!("Could not save logs: {e}")),
                                };
                                window.push_notification(note, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .text_xs()
                    .child(div().text_color(muted).child(selectable("Level")))
                    .children(
                        [
                            ("All", None),
                            ("Debug+", Some(Level::Debug)),
                            ("Info+", Some(Level::Info)),
                            ("Warn+", Some(Level::Warn)),
                            ("Error", Some(Level::Error)),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(i, (label, lv))| {
                            Button::new(("lvl", i))
                                .xsmall()
                                .label(label)
                                .when(self.min_level == lv, ButtonVariants::primary)
                                .when(self.min_level != lv, ButtonVariants::ghost)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.min_level = lv;
                                    this.recompute_matches(cx);
                                }))
                        }),
                    )
                    .child(div().w(px(16.)))
                    .child(div().text_color(muted).child(selectable("Since")))
                    .children(SINCE.into_iter().enumerate().map(|(i, (label, secs))| {
                        Button::new(("since", i))
                            .xsmall()
                            .label(label)
                            .when(self.since == secs, ButtonVariants::primary)
                            .when(self.since != secs, ButtonVariants::ghost)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.since = secs;
                                this.restart(cx);
                            }))
                    })),
            )
            .child(
                h_flex()
                    .gap_1()
                    .text_xs()
                    .child(div().w(px(260.)).child(
                        Input::new(&self.find).small().cleanable(true).prefix(Icon::new(Lucide::Search).size_3p5()),
                    ))
                    .child(
                        Button::new("find-case")
                            .xsmall()
                            .label("Aa")
                            .tooltip("Match case")
                            .when(self.find_case, ButtonVariants::primary)
                            .when(!self.find_case, ButtonVariants::ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.find_case = !this.find_case;
                                this.compile_find(cx);
                            })),
                    )
                    .child(
                        Button::new("find-regex")
                            .xsmall()
                            .label(".*")
                            .tooltip("Regular expression")
                            .when(self.find_regex, ButtonVariants::primary)
                            .when(!self.find_regex, ButtonVariants::ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.find_regex = !this.find_regex;
                                this.compile_find(cx);
                            })),
                    )
                    .child(
                        Button::new("find-prev")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::ChevronUp)
                            .accessibility_label("Previous match")
                            .tooltip("Previous match (Shift+Enter)")
                            .on_click(cx.listener(|this, _, _, cx| this.step_find(-1, cx))),
                    )
                    .child(
                        Button::new("find-next")
                            .xsmall()
                            .ghost()
                            .icon(Lucide::ChevronDown)
                            .accessibility_label("Next match")
                            .tooltip("Next match (Enter)")
                            .on_click(cx.listener(|this, _, _, cx| this.step_find(1, cx))),
                    )
                    .child(div().text_color(if self.find_error.is_some() { cx.theme().danger } else { muted }).child(
                        selectable(match (&self.find_error, &self.find_re) {
                            (Some(e), _) => e.clone(),
                            (None, Some(_)) if hits == 0 => "No matches".into(),
                            (None, Some(_)) => format!("{} of {hits}", self.find_cur + 1).into(),
                            _ => SharedString::default(),
                        }),
                    )),
            )
            .when_some(self.status_text(), |d, s| d.child(div().text_xs().text_color(muted).child(selectable(s))))
            .child(histogram)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .p_1()
                    .font_family(mono)
                    .text_xs()
                    // Pressing on the lines (to select text) stops following: new lines would
                    // scroll them away under the pointer.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.follow {
                                this.follow = false;
                                cx.notify();
                            }
                        }),
                    )
                    .map(|d| {
                        if self.wrap {
                            let this = cx.entity().downgrade();
                            d.child(
                                list(self.wrap_list.clone(), move |i, _, cx| {
                                    this.upgrade()
                                        .map_or_else(|| div().into_any_element(), |t| t.read(cx).render_line(i, cx))
                                })
                                .size_full(),
                            )
                        } else {
                            d.child(
                                uniform_list(
                                    "log-lines",
                                    count,
                                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                        range.map(|i| this.render_line(i, cx)).collect()
                                    }),
                                )
                                .track_scroll(&self.scroll)
                                .size_full(),
                            )
                        }
                    }),
            )
    }
}

/// Whether log times need their date: the lines from `first` to `last` are not all from
/// `today` (in `tz`).
fn needs_date(
    first: jiff::Timestamp,
    last: jiff::Timestamp,
    tz: &jiff::tz::TimeZone,
    today: jiff::civil::Date,
) -> bool {
    first.to_zoned_datetime(tz.clone()).date() != today || last.to_zoned_datetime(tz.clone()).date() != today
}

/// A log line's time: `09:33:20`, or `Nov 15 09:33:20` when the lines span other days.
fn log_time(t: jiff::Timestamp, dated: bool, tz: &jiff::tz::TimeZone) -> String {
    t.to_zoned_datetime(tz.clone()).strftime(if dated { "%b %d %H:%M:%S" } else { "%H:%M:%S" }).to_string()
}

#[cfg(test)]
mod tests {
    use super::{MAX_LOG_PODS, followed_pods, log_time, needs_date, px, row_height};

    #[test]
    fn times_say_the_date_when_the_lines_span_other_days() {
        let tz = jiff::tz::TimeZone::UTC;
        let t = |s: &str| s.parse::<jiff::Timestamp>().unwrap();
        let today = jiff::civil::date(2026, 11, 18);
        assert!(!needs_date(t("2026-11-18T00:00:00Z"), t("2026-11-18T23:59:59Z"), &tz, today));
        // The tail of a quiet pod: three days back, across midnight.
        assert!(needs_date(t("2026-11-15T09:33:20Z"), t("2026-11-18T10:06:50Z"), &tz, today));
        // All from another day (Previous logs of a pod gone yesterday).
        assert!(needs_date(t("2026-11-17T08:00:00Z"), t("2026-11-17T09:00:00Z"), &tz, today));
        assert_eq!(log_time(t("2026-11-15T09:33:20Z"), true, &tz), "Nov 15 09:33:20");
        assert_eq!(log_time(t("2026-11-18T10:06:50Z"), false, &tz), "10:06:50");
    }

    #[test]
    fn row_height_is_the_content_over_its_rows() {
        assert_eq!(row_height(px(2000.), 100), Some(px(20.)));
        assert_eq!(row_height(px(0.), 0), None);
        assert_eq!(row_height(px(2000.), 0), None);
    }

    #[test]
    fn follows_running_then_newest_pods_past_the_limit() {
        let pod = |name: String, phase: &str, created: &str| serde_json::json!({"metadata": {"name": name, "creationTimestamp": created}, "status": {"phase": phase}});
        let name = |p: &serde_json::Value| p["metadata"]["name"].as_str().unwrap_or_default().to_string();
        let few = vec![pod("a".into(), "Pending", "2026-01-01T00:00:00Z")];
        assert_eq!(followed_pods(&few).len(), 1);

        let mut many: Vec<_> =
            (0..MAX_LOG_PODS + 10).map(|i| pod(format!("old-{i}"), "Running", "2026-01-01T00:00:00Z")).collect();
        many.push(pod("new".into(), "Running", "2026-02-01T00:00:00Z"));
        many.push(pod("pending".into(), "Pending", "2026-03-01T00:00:00Z"));
        let followed: Vec<String> = followed_pods(&many).into_iter().map(name).collect();
        assert_eq!(followed.len(), MAX_LOG_PODS);
        assert_eq!(followed[0], "new");
        assert!(!followed.contains(&"pending".to_string()));
    }
}
