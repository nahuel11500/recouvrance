//! Hooks for the off-screen snapshot harness (feature `snapshot`).

use gpui_kit::*;

use super::{AppView, Route};
use crate::details::DetailPanel;
use crate::k8s;

impl AppView {
    /// QA crawler: every resource type the sidebar lists, by kubectl name.
    pub fn qa_kinds(&self) -> Vec<String> {
        self.kinds.iter().filter(|k| k8s::in_sidebar(k)).map(k8s::Kind::kubectl_name).collect()
    }

    pub fn qa_select(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(k) = k8s::find_kind(&self.kinds, name).cloned() {
            self.select_kind(k, cx);
        }
    }

    /// (rows, still listing, status text) of the resource list.
    pub fn qa_list(&self, cx: &App) -> (usize, bool, Option<String>) {
        let rows = self.table.read(cx).delegate().total();
        (rows, self.list.is_loading(), self.status_line().map(|s| s.to_string()))
    }

    pub fn qa_back(&mut self, cx: &mut Context<Self>) {
        self.go(-1, cx);
    }

    pub fn qa_detail(&self) -> Option<Entity<DetailPanel>> {
        self.detail().cloned()
    }

    pub fn qa_page(&mut self, page: &str, window: &mut Window, cx: &mut Context<Self>) {
        match page {
            "workloads" => self.open_workloads(window, cx),
            "cluster" => self.open_cluster(window, cx),
            "problems" => self.open_problems(window, cx),
            "timeline" => self.open_timeline(window, cx),
            "access" => self.open_access(window, cx),
            "apply" => self.open_apply(window, cx),
            "helm" => self.open_helm(window, cx),
            "argo" => self.open_argo(window, cx),
            "assistant" => self.open_assistant(window, cx),
            "assistant-dock" => self.toggle_assistant(window, cx),
            "settings" => self.navigate(Route::Settings, cx),
            "agents" => self.navigate(Route::Agents, cx),
            "contexts" => self.navigate(Route::Contexts, cx),
            _ => {}
        }
    }

    /// The Argo CD page, when it is the one shown.
    #[cfg(feature = "dev")]
    pub fn demo_argo(&self) -> Option<Entity<crate::ui::argo::ArgoView>> {
        match self.route() {
            Route::Argo(page) => Some(page.clone()),
            _ => None,
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_type(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Route::Terminal(t) = self.route() {
            t.read(cx).type_text(text);
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_compare(&mut self, ctx: String, cx: &mut Context<Self>) {
        if let Some(d) = self.detail().cloned() {
            d.update(cx, |d, cx| {
                d.select_tab_named("compare", cx);
                d.compare_with_cluster(ctx, cx);
            });
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_run_cron(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.detail().cloned() {
            d.update(cx, |d, cx| d.demo_run_cron(window, cx));
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.put_filter(text.to_string(), window, cx);
    }

    /// Stop the problem badge's counts: their scans would hide the requests of the page on
    /// screen (see `RECOUVRANCE_REQUESTS`).
    #[cfg(feature = "dev")]
    pub fn demo_stop_badge(&mut self, cx: &mut Context<Self>) {
        self.problems.clear();
        cx.notify();
    }

    /// Check the first `n` rows, then optionally open a bulk confirmation (never confirmed).
    #[cfg(feature = "dev")]
    pub fn demo_mark(&mut self, n: usize, bulk: Option<&'static str>, window: &mut Window, cx: &mut Context<Self>) {
        self.table.update(cx, |t, cx| {
            let d = t.delegate_mut();
            let rows: Vec<(usize, String)> =
                (0..n).filter_map(|i| d.row_context(i).zip(d.row(i).map(|r| r.uid.clone()))).collect();
            for (ctx, uid) in rows {
                d.marked.entry(ctx).or_default().insert(uid);
            }
            cx.notify();
        });
        match bulk {
            Some("Logs") => self.open_checked_logs(window, cx),
            Some(a) => self.bulk_action(a, window, cx),
            None => {}
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_view(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.favorites.read(cx).views().iter().find(|v| v.name == name).cloned() {
            self.apply_view(&v, window, cx);
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_popover(&mut self, which: &str, cx: &mut Context<Self>) {
        match which {
            "ctx" => self.ctx_open = true,
            _ => self.ns_open = true,
        }
        cx.notify();
    }

    #[cfg(feature = "dev")]
    pub fn demo_restore_forwards(&mut self, cx: &mut Context<Self>) {
        self.restore_forwards(cx);
    }

    #[cfg(feature = "dev")]
    pub fn demo_helm(&mut self, query: &str, dry_run: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Route::HelmInstall(p) = self.route().clone() {
            p.update(cx, |p, cx| p.demo(query, dry_run, window, cx));
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_plugin(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.detail().cloned() {
            d.update(cx, |d, cx| d.demo_plugin(ix, window, cx));
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_ask(&mut self, q: &str, cx: &mut Context<Self>) {
        if let Route::Assistant(p) = self.route().clone() {
            p.update(cx, |p, cx| p.send(q.to_string(), cx));
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_rules_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.agents.update(cx, |a, cx| a.demo_code(window, cx));
    }

    /// Named app actions for off-screen checks.
    #[cfg(feature = "dev")]
    pub fn demo_act(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        match name {
            "csv" => self.export_csv(window, cx),
            "refresh" => self.refresh_page(window, cx),
            "sidebar" => {
                self.sidebar_hidden = !self.sidebar_hidden;
                cx.notify();
            }
            "yaml" => {
                if let Some(d) = self.detail().cloned() {
                    d.update(cx, |d, cx| d.download_yaml(window, cx));
                }
            }
            "filter-menu" => {
                crate::settings::remember_filter("status:Running restarts>0");
                crate::settings::update(|s| s.saved_searches = vec!["cpu>100m".into()]);
            }
            other if other.starts_with("filter:") => self.apply_filter_text(other[7..].to_string(), window, cx),
            other if other.starts_with("add-ns:") => {
                let ns = other[7..].to_string();
                self.ns_picker.update(cx, |p, cx| p.add_namespace(ns, cx));
            }
            "ns-open" => self.demo_popover("ns", cx),
            other if other.starts_with("ns-search:") => {
                let text = other["ns-search:".len()..].to_string();
                self.ns_picker.update(cx, |p, cx| p.demo_search(&text, window, cx));
            }
            "newtab" => self.new_tab(None, window, cx),
            // The Argo CD page's dashboard, on a made-up example (no real data).
            "argo-example" => {
                if let Route::Argo(page) = self.route().clone() {
                    page.update(cx, crate::ui::argo::ArgoView::demo_dashboard);
                }
            }
            // The example's dashboard on one of its views: `argo-example-view:resources` (or
            // `sync`, `history`, `details`), `:all` with every part unfolded.
            other if other.starts_with("argo-example-view:") => {
                if let Route::Argo(page) = self.route().clone() {
                    let view = other["argo-example-view:".len()..].to_string();
                    page.update(cx, |p, cx| p.demo_dashboard_view(&view, cx));
                }
            }
            // Its Sync dialog: `argo-example-sync:running` (or `failed`, `done`).
            other if other.starts_with("argo-example-sync:") => {
                if let Route::Argo(page) = self.route().clone() {
                    let which = other["argo-example-sync:".len()..].to_string();
                    page.update(cx, |p, cx| p.demo_sync_dialog(&which, window, cx));
                }
            }
            // Its Sync popup: `argo-example-sync-popup:plain` (or `prune`, `advanced`, `dry`).
            other if other.starts_with("argo-example-sync-popup:") => {
                if let Route::Argo(page) = self.route().clone() {
                    let how = other["argo-example-sync-popup:".len()..].to_string();
                    page.update(cx, |p, cx| p.demo_sync_popup(&how, window, cx));
                }
            }
            // The example's dashboard with a detail open in its dialog: `argo-example-dialog:diff`
            // (or `problems`, `pods`, `jobs`, `jobs-failed`, `history`).
            other if other.starts_with("argo-example-dialog:") => {
                if let Route::Argo(page) = self.route().clone() {
                    let which = other["argo-example-dialog:".len()..].to_string();
                    page.update(cx, |p, cx| p.demo_dashboard_dialog(&which, window, cx));
                }
            }
            // The same after a selective sync of the workload, newer than its newest deployment.
            "argo-example-selective" => {
                if let Route::Argo(page) = self.route().clone() {
                    page.update(cx, crate::ui::argo::ArgoView::demo_dashboard_selective);
                }
            }
            // The same after its login expired: the last read kept, a list's copy for the next tab.
            "argo-example-expired" => {
                if let Route::Argo(page) = self.route().clone() {
                    page.update(cx, crate::ui::argo::ArgoView::demo_dashboard_expired);
                }
            }
            // The Argo CD page's grouped diff, on a made-up example (no real data).
            "argo-example-diff" => {
                if let Route::Argo(page) = self.route().clone() {
                    page.update(cx, crate::ui::argo::ArgoView::demo_grouped);
                }
            }
            // The Argo CD page's sync journal, on a made-up example (no real data).
            "argo-journal-example" => {
                if let Route::Argo(page) = self.route().clone() {
                    page.update(cx, |p, cx| p.demo_journal(window, cx));
                }
            }
            // The Argo CD page's grouped sync, on a made-up example (no real data, nothing sent):
            // `argo-sync-example`, `-oos` (out of sync only), `-oos-armed` (the second click).
            other if other.starts_with("argo-sync-example") => {
                if let Route::Argo(page) = self.route().clone() {
                    let how = other["argo-sync-example".len()..].to_string();
                    page.update(cx, |p, cx| p.demo_sync(&how, cx));
                }
            }
            // The Argo CD page's list of environments, or its overview, on a made-up example
            // (no real data).
            "argo-example-list" | "argo-example-overview" => {
                let list = name == "argo-example-list";
                if let Route::Argo(page) = self.route().clone() {
                    page.update(cx, |p, cx| p.demo_list(list, cx));
                }
            }
            // What's new: this version's notes, or those shown after an update from a version.
            "whats-new" => crate::ui::whats_new::open_own(window, cx),
            other if other.starts_with("whats-new:") => {
                crate::ui::whats_new::open_after(&other["whats-new:".len()..], window, cx);
            }
            other if other.starts_with("page:") => self.qa_page(&other[5..], window, cx),
            other if other.starts_with("kubeconfig-paste:") => {
                let text = std::fs::read_to_string(&other["kubeconfig-paste:".len()..]).unwrap_or_default();
                self.settings_view.update(cx, |s, cx| s.demo_paste_kubeconfig(&text, window, cx));
            }
            other if other.starts_with("tab:") => self.switch_tab(other[4..].parse().unwrap_or(0), window, cx),
            other if other.starts_with("closetab:") => self.close_tab(other[9..].parse().unwrap_or(0), window, cx),
            other if other.starts_with("opentab:") => {
                self.open_detail(other[8..].parse().unwrap_or(0), window, cx);
                let detail = self.route().clone();
                self.go(-1, cx);
                self.history.truncate(self.pos + 1);
                self.new_tab(Some(detail), window, cx);
            }
            other if other.starts_with("kind:") => {
                if let Some(k) = k8s::find_kind(&self.kinds, &other[5..]).cloned() {
                    self.select_kind(k, cx);
                }
            }
            "who" => {
                if let Route::Access(page) = self.route().clone() {
                    page.update(cx, crate::ui::access_view::AccessView::ask_who);
                }
            }
            other if other.starts_with("timeline:") => {
                if let Route::Timeline(page) = self.route().clone() {
                    page.update(cx, |p, cx| p.demo_events(&other["timeline:".len()..], cx));
                }
            }
            other if other.starts_with("apply:") => {
                let Route::Apply(page) = self.route().clone() else { return };
                let arg = &other[6..];
                page.update(cx, |p, cx| match arg.split_once('=') {
                    Some(("tpl", name)) => p.use_template(name, window, cx),
                    Some(("text", t)) => p.set_text(t.replace("\\n", "\n"), window, cx),
                    Some(("file", path)) => p.load_paths(&[std::path::PathBuf::from(path)], window, cx),
                    Some(("form", kind)) => p.show_form(kind, window, cx),
                    Some(("fill", spec)) => {
                        if let Some(f) = p.form() {
                            f.update(cx, |f, cx| f.demo_fill(spec, window, cx));
                        }
                    }
                    Some(("save", _)) => {
                        if let Some(f) = p.form() {
                            f.update(cx, |f, cx| f.save(window, cx));
                        }
                    }
                    Some(("run", dry)) => p.run(dry == "dry", window, cx),
                    Some(("url", u)) => {
                        p.set_url(u, window, cx);
                        p.load_url(window, cx);
                    }
                    Some(("editor", _)) => p.open_external(window, cx),
                    Some(("sform", line)) => {
                        p.cursor_to(line.parse().unwrap_or(0), window, cx);
                        p.toggle_schema_form(window, cx);
                    }
                    Some(("sopen", path)) => {
                        if let Some(f) = p.schema_form() {
                            f.update(cx, |f, cx| {
                                f.open(
                                    path.split('.').filter(|s| !s.is_empty()).map(String::from).collect(),
                                    window,
                                    cx,
                                );
                            });
                        }
                    }
                    Some(("sset", kv)) => {
                        if let (Some(f), Some((k, v))) = (p.schema_form(), kv.split_once(':')) {
                            f.update(cx, |f, cx| f.demo_set(k, v, window, cx));
                        }
                    }
                    Some(("swrite", _)) => {
                        if let Some(f) = p.schema_form() {
                            f.update(cx, |f, cx| f.write(window, cx));
                        }
                    }
                    Some(("docs", line)) => {
                        p.toggle_docs(cx);
                        p.cursor_to(line.parse().unwrap_or(0), window, cx);
                    }
                    _ => {}
                });
            }
            other => {
                if let (Some(rest), Some(d)) = (other.strip_prefix("detail:"), self.detail().cloned()) {
                    d.update(cx, |d, cx| d.demo(rest, window, cx));
                }
            }
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_action(&mut self, action: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.detail().cloned() {
            d.update(cx, |d, cx| d.quick_action(action, window, cx));
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_palette(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(window, cx);
        if let Some(p) = self.palette.clone() {
            p.update(cx, |p, cx| p.set_query(query, window, cx));
        }
    }

    #[cfg(feature = "dev")]
    pub fn select_tab(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(d) = self.detail().cloned() {
            d.update(cx, |d, cx| d.select_tab_named(name, cx));
        }
    }

    #[cfg(feature = "dev")]
    pub fn demo_terminal(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if let Some(d) = self.detail().cloned() {
            d.update(cx, |d, cx| d.demo_terminal(bytes, cx));
        }
    }
}
