//! What the developer tools' Argo CD timings (`RECOUVRANCE_ARGOTIME`, `src/dev/argo_time.rs`)
//! read of the page and do on it, as the user would: the list shown, a search typed, a filter
//! changed, an environment opened, its Sync popup and its dialogs. Nothing is sent to Argo CD
//! but reads.

use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::*;

use super::{ArgoView, key};

/// The reads of the rows: the last started and the last landed (`ArgoView::rebuild`), how
/// many landed, and the time spent working them out (off the UI thread) and taking them in
/// (on it: the filter, the lines, the overview).
static STARTED: AtomicU64 = AtomicU64::new(0);
static LANDED: AtomicU64 = AtomicU64::new(0);
static COUNT: AtomicU64 = AtomicU64::new(0);
static BUILD_MICROS: AtomicU64 = AtomicU64::new(0);
static TAKE_MICROS: AtomicU64 = AtomicU64::new(0);

/// A read of the rows starts: its number.
pub(super) fn started() -> u64 {
    STARTED.fetch_add(1, Ordering::Relaxed) + 1
}

pub(super) fn built(took: Duration) {
    BUILD_MICROS.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
}

pub(super) fn landed(run: u64, took: Duration) {
    LANDED.store(run, Ordering::Relaxed);
    COUNT.fetch_add(1, Ordering::Relaxed);
    TAKE_MICROS.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
}

/// The reads of the rows landed so far, the time spent working them out off the UI thread,
/// and taking them in on it.
pub fn rebuilds() -> (u64, Duration, Duration) {
    (
        COUNT.load(Ordering::Relaxed),
        Duration::from_micros(BUILD_MICROS.load(Ordering::Relaxed)),
        Duration::from_micros(TAKE_MICROS.load(Ordering::Relaxed)),
    )
}

/// The list as the timings see it.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListState {
    /// Lines on the list (headings, environments, Applications unfolded).
    pub lines: usize,
    pub envs: usize,
    /// The environments the filter keeps.
    pub kept: usize,
    pub apps: usize,
    /// Every server's feed listed, the rows worked out from all it holds, none being worked out.
    pub complete: bool,
}

/// The environment page as the timings see it.
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvState {
    /// Its cards are shown (true), or its read failed (false); None while the first runs.
    pub cards: Option<bool>,
    pub loading: bool,
    /// The Versions card reads an earlier deployment or the registries.
    pub versions: bool,
}

impl ArgoView {
    pub fn bench_list(&self) -> ListState {
        let Some(rows) = &self.rows else { return ListState::default() };
        let mut held = 0;
        let mut listed = !self.watches.is_empty();
        for w in &self.watches {
            let state = w.state.lock().unwrap_or_else(PoisonError::into_inner);
            listed &= state.listed;
            held += state.apps.len();
        }
        let idle = STARTED.load(Ordering::Relaxed) == LANDED.load(Ordering::Relaxed);
        ListState {
            lines: self.lines.len(),
            envs: rows.envs.len(),
            kept: self.kept,
            apps: rows.fleet.apps.len(),
            complete: listed && idle && rows.fleet.apps.len() == held,
        }
    }

    /// Show the list, not the overview.
    pub fn bench_show_list(&mut self, cx: &mut Context<Self>) {
        self.show_list(true, cx);
    }

    /// The search as typed: its box and the list.
    pub fn bench_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        let query = text.to_lowercase();
        if query != self.filter.query {
            self.filter.query = query;
            self.refilter(cx);
            cx.notify();
        }
    }

    /// Keep only the environments out of sync, as its filter does.
    pub fn bench_filter(&mut self, cx: &mut Context<Self>) {
        self.change_filter(|f| f.out_of_sync = true, cx);
    }

    pub fn bench_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_filters(window, cx);
    }

    /// Open the environment named `name`, else the one of the most Applications (the first of
    /// them in the list): its name.
    pub fn bench_open_env(&mut self, name: Option<&str>, cx: &mut Context<Self>) -> Option<String> {
        let rows = self.rows.as_ref()?;
        let env = if let Some(n) = name {
            rows.envs.iter().find(|e| e.name == n)?
        } else {
            let most = rows.envs.iter().map(|e| e.members.len()).max()?;
            self.env_order.iter().map(|&e| &rows.envs[e]).find(|e| e.members.len() == most)?
        };
        let (k, name) = (key(&rows.fleet.apps[env.main]), env.name.clone());
        self.open_dashboard(&k, cx);
        Some(name)
    }

    pub fn bench_env(&self) -> Option<EnvState> {
        self.dashboard_bench()
    }

    /// Open the Sync popup of the Application shown, as its Sync… button does.
    pub fn bench_sync_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_popup_bench(window, cx);
    }

    /// The Sync popup's read of the Application: None while it runs, else whether it read.
    pub fn bench_sync_ready(&self) -> Option<bool> {
        self.sync.as_ref()?.first_check().map(|c| c.is_ok())
    }

    /// Open a detail of the environment page in its dialog: `diff` (Sync diff), `history`,
    /// `jobs`, `problems` or `pods`.
    pub fn bench_dialog(&mut self, which: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.detail_bench(which, window, cx);
    }
}
