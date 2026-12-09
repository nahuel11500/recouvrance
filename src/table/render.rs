//! Drawing the table: columns, cells (status dots, usage bars, links) and the row menu.

use crate::ui::selectable::selectable;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::ColumnSort;
use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Col, ResourceTable, normalized};
use crate::k8s;
use crate::k8s::{ColumnDef, Row};
use crate::status::tone;
use crate::ui::ToneColor as _;

/// Keep the highlight on the selected object after its rows moved (an update, a filter,
/// a sort), and the row menu's highlight on its row. The table reports the move as a
/// selection: returns the row it moved to, for the app to skip (not a click).
pub fn follow_selection(
    t: &mut TableState<ResourceTable>,
    cx: &mut Context<TableState<ResourceTable>>,
) -> Option<usize> {
    let menu_open = t.right_clicked_row().is_some();
    let selected = t.delegate().selected.clone();
    let moved = match selected.and_then(|(c, uid)| t.delegate().visible_index_of(c, &uid)) {
        Some(ix) if t.selected_row() != Some(ix) => {
            // Without scrolling to it (which selecting does): the user may
            // have scrolled away, and rows moving must not pull the list back.
            let pending = t.vertical_scroll_handle.0.borrow_mut().deferred_scroll_to_item.take();
            t.set_selected_row(ix, cx);
            t.vertical_scroll_handle.0.borrow_mut().deferred_scroll_to_item = pending;
            Some(ix)
        }
        // Its row is gone or filtered out: no other row takes the highlight.
        None if t.selected_row().is_some() => {
            t.clear_selection(cx);
            None
        }
        _ => None,
    };
    // The row menu's highlight follows its row too (selecting clears it).
    if menu_open {
        let ix = t.delegate().menu_row.as_ref().and_then(|(c, uid)| t.delegate().visible_index_of(*c, uid));
        t.set_right_clicked_row(ix, cx);
    }
    moved
}

impl TableDelegate for ResourceTable {
    fn columns_count(&self, _: &App) -> usize {
        self.cols.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.visible.len()
    }

    fn column(&self, col_ix: usize, cx: &App) -> Column {
        let col = self.cols[col_ix];
        if col == Col::Check {
            return Column::new("check", "").width(px(36. * crate::app::zoom(cx))).resizable(false);
        }
        let name = self.header(col).to_string();
        let bars = matches!(col, Col::Cpu | Col::Memory) && (self.capacity.is_some() || self.pods);
        let shape = if self.nodes {
            Shape::Nodes
        } else if self.pods {
            Shape::Pods
        } else {
            Shape::Other
        };
        let width = self.widths.get(&name).copied().unwrap_or_else(|| default_width(col, &name, shape, bars));
        // Room for the usage bars: widths saved before they existed were 90.
        let width = if bars { width.max(bar_min(shape)) } else { width };
        // Not `.sort()`: the table's own control shows a two-way arrow on every column.
        // `render_th` sorts on a click and shows one arrow, on the sorted column only.
        Column::new(format!("c{col_ix}"), name).width(px(width * crate::app::zoom(cx))).movable(!self.is_fixed(col))
    }

    /// The header: a click sorts ascending, then descending, then back to the list order.
    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let col = self.cols[col_ix];
        if col == Col::Check {
            return div().into_any_element();
        }
        let sort = self.sort.filter(|(c, _)| *c == col).map(|(_, s)| s);
        // How old the usage is: worked out when the tooltip shows, not when the header was drawn.
        let usage = matches!(col, Col::Cpu | Col::Memory).then(|| cx.entity().downgrade());
        h_flex()
            .id(("th", col_ix))
            .size_full()
            .when_some(usage, |this, table| {
                this.hoverable_tooltip(move |w, cx| {
                    let text = table.upgrade().and_then(|t| t.read(cx).delegate().usage_age());
                    crate::ui::selectable::text_tip(text.unwrap_or_else(|| "usage from metrics-server".into()), w, cx)
                })
            })
            .gap_1()
            .justify_between()
            .child(div().overflow_hidden().text_ellipsis().child(selectable(self.header(col).to_string())))
            .when_some(sort, |this, s| {
                let icon = if s == ColumnSort::Ascending { Lucide::SortAscending } else { Lucide::SortDescending };
                this.child(Icon::new(icon).size_3().flex_none().text_color(cx.theme().secondary_foreground))
            })
            .on_click(cx.listener(move |t, _, _, cx| {
                let d = t.delegate_mut();
                d.sort = match sort {
                    None => Some((col, ColumnSort::Ascending)),
                    Some(ColumnSort::Ascending) => Some((col, ColumnSort::Descending)),
                    _ => None,
                };
                d.recompute();
                follow_selection(t, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    /// A press on the row itself (checkboxes, links and namespaces stop it first).
    fn render_tr(&mut self, row_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        div().id(("row", row_ix)).on_mouse_down(
            MouseButton::Left,
            cx.listener(|t, _, _, _| t.delegate_mut().row_pressed = Some(std::time::Instant::now())),
        )
    }

    fn move_column(&mut self, col_ix: usize, to_ix: usize, _: &mut Window, _: &mut Context<TableState<Self>>) {
        if col_ix < self.cols.len() && to_ix < self.cols.len() {
            let c = self.cols.remove(col_ix);
            self.cols.insert(to_ix, c);
        }
    }

    /// The width column `col_ix` needs to show its header and every row's cell whole
    /// (a double-click on its resize handle). Columns drawn as bars fill any width: left
    /// as they are.
    fn fit_column(&mut self, col_ix: usize, window: &mut Window, _: &mut Context<TableState<Self>>) -> Option<Pixels> {
        let col = *self.cols.get(col_ix)?;
        let bars = matches!(col, Col::Cpu | Col::Memory) && (self.capacity.is_some() || self.pods);
        if col == Col::Check || bars {
            return None;
        }
        let rem = window.rem_size();
        let style = window.text_style();
        let width = |text: &str, size: Rems, weight: FontWeight| {
            let font = Font { weight, ..style.font() };
            let run = TextRun { len: text.len(), font, ..style.to_run(text.len()) };
            window.text_system().shape_line(text.to_string().into(), size.to_pixels(rem), &[run], None).width
        };
        let header = self.header(col);
        let sorted = self.sort.is_some_and(|(c, _)| c == col);
        // The sort arrow: a 12 px icon after a 4 px gap.
        let mut widest = width(header, rems(0.875), style.font_weight) + if sorted { px(16.) } else { px(0.) };
        let weight = if col == Col::Cell(0) && header == "Name" { FontWeight::MEDIUM } else { style.font_weight };
        let ready_dots = self.pods && header == "Ready";
        let rows = self.visible.iter().map(|&i| (self.row_ctx[i], &self.rows[i]));
        // Shaping every row of a big list is slow: the widest text is among the longest.
        let mut texts: Vec<(usize, String, usize)> = rows
            .map(|(ctx, row)| {
                let cell = self.cell(ctx, row, col);
                let shown = if header == "Restarts" { restart_count(&cell) } else { &cell };
                let text = shown_text(shown, row.deleting && col == Col::Cell(0));
                let dots = if ready_dots { ready_total(&cell).map_or(0, |n| n.min(8)) } else { 0 };
                (text.chars().count(), text, dots)
            })
            .collect();
        texts.sort_unstable_by_key(|t| std::cmp::Reverse(t.0));
        for (_, text, dots) in texts.into_iter().take(64) {
            let cell = if ready_dots {
                // Dots of 8 px, 4 px apart, then the count in small type.
                px(12. * dots as f32 + 4.) + width(&text, rems(0.75), style.font_weight)
            } else {
                width(&text, rems(0.875), weight)
            };
            widest = widest.max(cell);
        }
        // The dot before a status or a context.
        let lead = match (col, header) {
            (Col::Context, _) => px(16.),
            (_, "Status") => px(13.),
            _ => px(0.),
        };
        Some(widest + lead)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        #[cfg(feature = "dev")]
        let _t = crate::dev::timing::span("table cell");
        let (Some(row), Some(ctx)) = (self.row(row_ix), self.row_context(row_ix)) else {
            return div().into_any_element();
        };
        let col = self.cols[col_ix];
        if col == Col::Check {
            let uid = row.uid.clone();
            let checked = self.is_marked(ctx, &uid);
            return div()
                .id(SharedString::from(format!("mark-{ctx}-{uid}")))
                .size_full()
                .flex()
                .items_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |t, _, _, cx| {
                    t.delegate_mut().toggle_mark(ctx, &uid);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(Checkbox::new(SharedString::from(format!("cb-{ctx}-{}", row.uid))).checked(checked))
                .into_any_element();
        }
        if let (Col::Cpu | Col::Memory, Some(cap)) = (col, self.capacity_of(ctx, row))
            && let Some(used) = self.usage_of(ctx, row)
        {
            let (value, max, color) = match col {
                Col::Cpu => (used.0, cap.0, cx.theme().blue),
                _ => (used.1, cap.1, cx.theme().success),
            };
            let pct = if max > 0.0 { (value / max).clamp(0.0, 1.0) } else { 0.0 };
            // A short figure keeps the bars lined up (`433Gi`, not `433.09Gi`, which ran under
            // the bar); a wider one pushes the bar rather than going under it. Exact on hover.
            let (short, exact) = match col {
                Col::Cpu => (k8s::short_cpu(value), k8s::format_cores(value)),
                _ => (k8s::short_bytes(value), k8s::format_bytes(value)),
            };
            let total = if col == Col::Cpu { k8s::format_cores(max) } else { k8s::format_bytes(max) };
            let tip = format!("using {exact} of {total} allocatable");
            let id = format!("{}-{ctx}-{}", if col == Col::Cpu { "node-cpu" } else { "node-mem" }, row.uid);
            return div()
                .id(SharedString::from(id))
                .hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .min_w(px(56.))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_right()
                                .child(selectable(short)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h(px(6.))
                                .rounded_full()
                                .bg(cx.theme().secondary)
                                .child(div().h_full().rounded_full().bg(color).w(relative(pct as f32))),
                        )
                        .child(
                            div()
                                .w(px(34.))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(selectable(format!("{:.0}%", pct * 100.0))),
                        ),
                )
                .into_any_element();
        }
        if let (Col::Cpu | Col::Memory, true) = (col, self.pods)
            && let Some(used) = self.usage_of(ctx, row)
        {
            let res = self.resources_of(ctx, row);
            return usage_bar(&row.uid, col, used, res, cx);
        }
        let cell = self.cell(ctx, row, col);
        let theme = cx.theme();
        // Clicking a namespace shows only that namespace.
        if col == Col::Namespace && !cell.is_empty() {
            let ns = cell.into_owned();
            let text = ns.clone();
            return div()
                .id(SharedString::from(format!("ns-{}", row.uid)))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(Styled::underline)
                .when(row.deleting, |d| d.opacity(0.5))
                .on_click(cx.listener(move |t, _, _, cx| {
                    let d = t.delegate_mut();
                    // The press was not on the row itself: a selection by arrow key right after must not open it.
                    d.row_pressed = None;
                    d.pending_namespace = Some(ns.clone());
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(selectable(text))
                .into_any_element();
        }
        // An Ingress's hosts open the site, https when it serves 443 (kubectl's Ports column).
        if self.ingresses && self.header(col) == "Hosts" {
            let https = self.cells_text(row, "Ports").is_some_and(|p| p.split(", ").any(|p| p == "443"));
            let hosts = ingress_hosts(&cell);
            if hosts.iter().any(|(h, _)| crate::forwards::host_url(h, "/", https).is_some()) {
                let last = hosts.len() - 1;
                return h_flex()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .when(row.deleting, |d| d.opacity(0.5))
                    .children(hosts.into_iter().enumerate().map(|(i, (host, more))| {
                        let sep = if i < last { "," } else { "" };
                        let url = crate::forwards::host_url(&host, "/", https);
                        h_flex()
                            .min_w_0()
                            .child(
                                div()
                                    .id(SharedString::from(format!("host-{}-{i}", row.uid)))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .when_some(url, |d, url| {
                                        d.text_color(theme.blue).cursor_pointer().hover(Styled::underline).on_click(
                                            move |_, window, cx| {
                                                crate::forwards::open_url(&url, window, cx);
                                                cx.stop_propagation();
                                            },
                                        )
                                    })
                                    .child(selectable(host)),
                            )
                            .child(selectable(format!("{sep}{more}")))
                    }))
                    .into_any_element();
            }
        }
        // Cells that name another object (a CRD's Secret, a pod's Node…) open it.
        if let Some(kind) = self.link_kind(col).filter(|_| linkable(&cell)) {
            let (target, ns) = (cell.into_owned(), row.namespace.clone());
            let text = target.clone();
            return div()
                .id(SharedString::from(format!("lnk-{}-{col_ix}", row.uid)))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(theme.blue)
                .cursor_pointer()
                .hover(Styled::underline)
                .when(row.deleting, |d| d.opacity(0.5))
                .on_click(cx.listener(move |t, _, _, cx| {
                    let d = t.delegate_mut();
                    d.row_pressed = None;
                    d.pending_open = Some((ctx, kind.to_string(), target.clone(), ns.clone()));
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(selectable(text))
                .into_any_element();
        }
        let header = self.header(col);
        // Pods: one dot per container (green ready, red when the pod has a problem, grey
        // while it starts). The Problems page's judgment decides, so the two agree: running
        // but not ready for 5 minutes is red, like a crash loop.
        if self.pods
            && header == "Ready"
            && let Some((ready, total)) =
                cell.split_once('/').and_then(|(r, t)| Some((r.parse::<usize>().ok()?, t.parse::<usize>().ok()?)))
        {
            let status = self.cells_text(row, "Status").unwrap_or_default();
            let failing = matches!(
                crate::problems::judge_pod(&self.defs, row),
                Some((crate::problems::Severity::Critical | crate::problems::Severity::Warning, _))
            );
            let done = matches!(status, "Completed" | "Succeeded");
            return h_flex()
                .gap_1()
                .when(row.deleting, |d| d.opacity(0.5))
                .children((0..total.min(8)).map(|i| {
                    let c = if done {
                        theme.muted_foreground
                    } else if i < ready {
                        theme.success
                    } else if failing {
                        theme.danger
                    } else {
                        theme.muted_foreground.opacity(0.5)
                    };
                    div().size(px(8.)).rounded_sm().bg(c)
                }))
                .child(div().pl_1().text_xs().text_color(theme.muted_foreground).child(selectable(cell.into_owned())))
                .into_any_element();
        }
        if col == Col::Context {
            let dot: Hsla =
                crate::settings::context_color(&cell).map_or(theme.muted_foreground.opacity(0.4), |c| rgb(c).into());
            // The short name on screen (and to sort by), the full one on hover and in `context:` filters.
            let short = k8s::short_names::short_name(&cell);
            let full = (short != *cell).then(|| SharedString::from(cell.into_owned()));
            let drawn = h_flex()
                .gap_2()
                .overflow_hidden()
                .child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(dot))
                .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(selectable(short)));
            return match full {
                Some(full) => drawn
                    .id(SharedString::from(format!("cx-{ctx}-{}-{col_ix}", row.uid)))
                    .hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(full.clone(), w, cx))
                    .into_any_element(),
                None => drawn.into_any_element(),
            };
        }
        let mut color = None;
        let mut weight = None;
        // "3 (2d4h ago)" -> "3".
        let mut shown: &str = &cell;
        match (col, header) {
            (Col::Cell(0), "Name") => {
                color = Some(theme.blue);
                weight = Some(FontWeight::MEDIUM);
            }
            (Col::Age(_), _) => color = Some(theme.muted_foreground),
            (_, "Status") => color = status_color(&cell, self.nodes, cx),
            (_, "Type") if cell == "Warning" => color = Some(theme.warning),
            (_, "Type") if cell == "Normal" => color = Some(theme.muted_foreground),
            (_, "Reason") if self.cells_text(row, "Type") == Some("Warning") => color = Some(theme.warning),
            (_, "Ready") => color = ready_color(&cell, row, &self.defs, cx),
            (_, "Restarts") => {
                // Orange only when recent or frequent.
                let last = cell.split_once('(').map(|(_, r)| r.trim_end_matches(')'));
                shown = restart_count(&cell);
                let count: i64 = shown.parse().unwrap_or(0);
                let recent = last.is_some_and(|l| !l.contains('h') && !l.contains('d'));
                color = Some(if count >= 5 || (count > 0 && recent) {
                    theme.warning
                } else if count > 0 {
                    theme.foreground
                } else {
                    theme.muted_foreground
                });
            }
            _ => {}
        }
        let dot = (header == "Status" && !shown.is_empty()).then_some(color).flatten();
        // A status can outgrow its column (a node's trouble taints): the whole of it on hover.
        let tip = (header == "Status" && !shown.is_empty()).then(|| shown.to_string());
        let text = shown_text(shown, row.deleting && col == Col::Cell(0));
        let drawn = h_flex()
            .gap_1p5()
            .overflow_hidden()
            .when(row.deleting, |d| d.opacity(0.5))
            .when_some(dot, |d, c| d.child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(c)))
            .child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .when_some(color, Styled::text_color)
                    .when_some(weight, Styled::font_weight)
                    .child(selectable(text)),
            );
        match tip {
            Some(tip) => drawn
                .id(SharedString::from(format!("st-{ctx}-{}-{col_ix}", row.uid)))
                .hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx))
                .into_any_element(),
            None => drawn.into_any_element(),
        }
    }

    fn context_menu(
        &mut self,
        _row_ix: usize,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        use crate::app::{
            RowCopyName, RowDelete, RowEvents, RowFavorite, RowLogs, RowOpen, RowOpenTab, RowRestart, RowRun, RowScale,
            RowShell, RowYaml,
        };
        let menu = match &self.app_focus {
            Some(f) => menu.action_context(f.clone()),
            None => menu,
        };
        // Text selected in the rows first: what a right-click on it is most likely for.
        let selected = base::TextSelection::selected_text(window, cx).trim().to_string();
        let menu = menu
            .when(!selected.is_empty(), |m| {
                m.item(
                    PopupMenuItem::new("Copy")
                        .icon(Lucide::Copy)
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(selected.clone()))),
                )
                .separator()
            })
            .menu_with_icon("Open", Lucide::PanelRightOpen, Box::new(RowOpen))
            .menu_with_icon("Open in new tab", Lucide::SquarePlus, Box::new(RowOpenTab))
            .when(self.pods, |m| {
                m.menu_with_icon("Logs", Lucide::ScrollText, Box::new(RowLogs)).menu_with_icon(
                    "Shell",
                    Lucide::SquareTerminal,
                    Box::new(RowShell),
                )
            })
            .menu_with_icon("YAML", Lucide::FileCode, Box::new(RowYaml))
            .menu_with_icon("Events", Lucide::Bell, Box::new(RowEvents))
            .separator()
            .menu_with_icon("Copy name", Lucide::Copy, Box::new(RowCopyName))
            .menu_with_icon("Add to favorites", Lucide::Star, Box::new(RowFavorite));
        let acts = &self.row_actions;
        menu.when(!acts.is_empty(), PopupMenu::separator)
            .when(acts.contains(&"run"), |m| m.menu_with_icon("Run now…", Lucide::Play, Box::new(RowRun)))
            .when(acts.contains(&"scale"), |m| m.menu_with_icon("Scale…", Lucide::ArrowUpDown, Box::new(RowScale)))
            .when(acts.contains(&"restart"), |m| m.menu_with_icon("Restart…", Lucide::RotateCw, Box::new(RowRestart)))
            .when(acts.contains(&"delete"), |m| m.menu_with_icon("Delete…", Lucide::Trash, Box::new(RowDelete)))
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let msg = if self.forbidden && self.rows.is_empty() {
            "Your access does not allow listing this type here"
        } else if self.loading && self.rows.is_empty() {
            "Loading…"
        } else if self.rows.is_empty() {
            "No resources"
        } else {
            "No matches"
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child(selectable(msg))
    }
}

/// A node's status is read by its own rule: a taint's label (`CiliumAgentNotReady`) is not
/// the node's state.
fn status_color(status: &str, node: bool, cx: &App) -> Option<Hsla> {
    let judged = if node { crate::status::node_tone(status) } else { tone(status) };
    Some(judged?.color(cx))
}

/// Green when all replicas/containers are ready, amber otherwise; muted for finished pods.
fn ready_color(text: &str, row: &Row, defs: &[ColumnDef], cx: &App) -> Option<Hsla> {
    let t = cx.theme();
    Some(match ready_tone(text, row, defs)? {
        ReadyTone::Muted => t.muted_foreground,
        ReadyTone::Ready => t.success,
        ReadyTone::Short => t.warning,
    })
}

/// How a Ready cell ("2/3") reads: all ready, some missing, or muted (a finished pod, none
/// wanted). None when it is not a count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadyTone {
    Muted,
    Ready,
    Short,
}

fn ready_tone(text: &str, row: &Row, defs: &[ColumnDef]) -> Option<ReadyTone> {
    let (ready, total) = text.split_once('/')?;
    let (ready, total) = (ready.parse::<u32>().ok()?, total.parse::<u32>().ok()?);
    let finished = defs
        .iter()
        .position(|d| d.name == "Status")
        .and_then(|i| row.cells.get(i))
        .is_some_and(|s| s == "Completed" || s == "Succeeded");
    Some(if finished {
        ReadyTone::Muted
    } else if ready == total && total > 0 {
        ReadyTone::Ready
    } else if total == 0 {
        ReadyTone::Muted
    } else {
        ReadyTone::Short
    })
}

/// The kind a column's values name, from its header ("Secret", "`SecretName`", "Node",
/// "ClusterIssuer"…); None for plain values. "Issuer" and "Store" are not links: they may
/// name the namespaced kind or its cluster-wide twin (a ClusterIssuer, a ClusterSecretStore).
pub(super) fn link_kind_of(header: &str) -> Option<&'static str> {
    Some(match normalized(header).as_str() {
        "secret" | "secretname" | "secretref" | "targetsecret" | "tlssecret" => "secrets",
        "configmap" | "configmapname" => "configmaps",
        "service" | "servicename" => "services",
        "serviceaccount" | "serviceaccountname" => "serviceaccounts",
        "node" | "nodename" => "nodes",
        "pod" | "podname" => "pods",
        "deployment" => "deployments",
        "statefulset" => "statefulsets",
        "pvc" | "claim" | "persistentvolumeclaim" => "persistentvolumeclaims",
        "volume" | "persistentvolume" => "persistentvolumes",
        "storageclass" => "storageclasses",
        "clusterissuer" => "clusterissuers",
        "secretstore" => "secretstores",
        "clustersecretstore" => "clustersecretstores",
        _ => return None,
    })
}

/// The hosts of kubectl's Ingress Hosts column ("a.com,b.com,c.com + 2 more..."), each
/// with the text that follows it (" + 2 more..." after the last).
pub(super) fn ingress_hosts(cell: &str) -> Vec<(String, String)> {
    cell.split(',')
        .map(|h| {
            let h = h.trim();
            let (host, more) = h.split_once(' ').map_or((h, ""), |(h, m)| (h, m));
            (host.to_string(), if more.is_empty() { String::new() } else { format!(" {more}") })
        })
        .filter(|(h, _)| !h.is_empty())
        .collect()
}

/// Whether a cell names one object: lists, `<none>` and `-` are not links.
pub(super) fn linkable(value: &str) -> bool {
    let v = value.trim();
    !(v.is_empty() || v == "<none>" || v == "-" || v.contains([',', ' ', '/']))
}

/// A pod's CPU or memory: its usage as the bar, a dark tick at its request and a red one
/// at its limit. Orange above the request, red near the limit; exact figures on hover.
fn usage_bar(
    uid: &str,
    col: Col,
    used: (f64, f64),
    res: Option<k8s::PodResources>,
    cx: &mut Context<TableState<ResourceTable>>,
) -> AnyElement {
    let theme = cx.theme();
    let cpu = col == Col::Cpu;
    let format: fn(f64) -> String = if cpu { k8s::format_cpu } else { k8s::format_bytes };
    let (value, color) = if cpu { (used.0, theme.blue) } else { (used.1, theme.success) };
    let (request, limit) = res.map_or_default(|r| if cpu { r.cpu } else { r.mem });
    // Short figures keep the bars lined up; never clipped if one is wider. Exact ones on hover.
    let short = if cpu { k8s::short_cpu(value) } else { k8s::short_bytes(value) };
    let figure = div().min_w(px(52.)).flex_shrink_0().whitespace_nowrap().text_right().child(selectable(short));
    if request.is_none() && limit.is_none() {
        // Nothing to measure it against: a bar would only show the scale.
        let note = if res.is_some() { "no request" } else { "" };
        return h_flex()
            .size_full()
            .gap_2()
            .child(figure)
            .child(div().text_xs().text_color(theme.muted_foreground).whitespace_nowrap().child(selectable(note)))
            .into_any_element();
    }
    // The scale leaves room past the furthest mark, so none sits on the edge.
    let max = [Some(value), request, limit].into_iter().flatten().fold(0.0, f64::max).max(1e-9) * 1.15;
    let at = |v: f64| relative((v / max).clamp(0.0, 1.0) as f32);
    let fill = match (request, limit) {
        (_, Some(l)) if value >= l * 0.9 => theme.danger,
        (Some(r), _) if value > r => theme.warning,
        _ => color,
    };
    let tip = [
        Some(format!("using {}", format(value))),
        request.map(|r| format!("request {}", format(r))),
        Some(limit.map_or("no limit".to_string(), |l| format!("limit {}", format(l)))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let tick =
        |v: f64, color: Hsla| div().absolute().top(px(-3.)).h(px(12.)).w(px(2.)).rounded_sm().bg(color).left(at(v));
    h_flex()
        .id(SharedString::from(format!("{}-{uid}", if cpu { "cpu" } else { "mem" })))
        .size_full()
        .gap_2()
        .hoverable_tooltip(move |w, cx| crate::ui::selectable::text_tip(tip.clone(), w, cx))
        .child(figure)
        .child(
            div()
                .relative()
                .flex_1()
                .h(px(6.))
                .rounded_full()
                .bg(theme.secondary)
                .child(div().absolute().left_0().top_0().h_full().rounded_full().bg(fill).w(at(value)))
                .when_some(request, |d, r| d.child(tick(r, theme.foreground.opacity(0.7))))
                .when_some(limit, |d, l| d.child(tick(l, theme.danger))),
        )
        .into_any_element()
}

/// "3 (2d4h ago)" -> "3": the restart count a Restarts cell shows.
fn restart_count(cell: &str) -> &str {
    cell.split_once(' ').map_or(cell, |(n, _)| n)
}

/// A cell's text as drawn: a row being deleted says so next to its name.
fn shown_text(shown: &str, deleting_name: bool) -> String {
    if deleting_name { format!("{shown}  (deleting)") } else { shown.to_string() }
}

/// The container count of a pod's Ready cell ("1/2" -> 2).
fn ready_total(cell: &str) -> Option<usize> {
    cell.split_once('/')?.1.parse().ok()
}

/// The narrowest a usage bar column gets: its figure, a gap and a bar still worth reading.
/// A node's cell also shows a 34 px percentage, so it needs more than a pod's.
fn bar_min(shape: Shape) -> f32 {
    if shape == Shape::Pods { 140. } else { 170. }
}

/// The padding `DataTable::small()` puts inside every cell, left and right, within the column
/// width (`Size::Small.table_cell_padding()`).
#[cfg(test)]
const CELL_PADDING: f32 = 12.;

/// The kind a table lists, as far as its default widths go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Pods,
    Nodes,
    Other,
}

/// A column's width (at zoom 1) before the user resizes it.
fn default_width(col: Col, name: &str, shape: Shape, bars: bool) -> f32 {
    let pods = shape == Shape::Pods;
    match (col, name) {
        // Pods: Name gives up a little so Status, Restarts and Age fit the default window.
        (_, "Name") if pods => 300.,
        (_, "Name") => 340.,
        (_, "Message") => 640.,
        (_, "Object") => 320.,
        (_, "Last Seen" | "Type") => 90.,
        (Col::Namespace | Col::Context, _) => 170.,
        (Col::Cpu | Col::Memory, _) if bars && pods => 150.,
        (Col::Cpu | Col::Memory, _) if bars => 190.,
        // kubectl's words ("NotReady,SchedulingDisabled") and then the trouble taints.
        (_, "Status") if shape == Shape::Nodes => 230.,
        // The words people open the pods list for: "CrashLoopBackOff", "ContainerCreating".
        (_, "Status") if pods => 160.,
        // One 8 px dot a container, then the count: four containers (an app and its sidecars).
        (_, "Ready") if pods => 85.,
        (_, "Age") if pods => 70.,
        (_, "Age" | "Ready" | "Restarts" | "Status" | "CPU" | "Memory") => 90.,
        _ => 150.,
    }
}

#[cfg(test)]
mod width_tests {
    use super::{CELL_PADDING, Col, Shape, bar_min, default_width};

    /// About 7.5 px a character at 14 px, after the 13 px status dot and the cell's padding.
    fn needed(text: &str) -> f32 {
        text.chars().count() as f32 * 7.5 + 13. + CELL_PADDING
    }

    #[test]
    fn pod_ready_fits_four_containers() {
        // Per container an 8 px dot and a 4 px gap, then 4 px before the "4/4" count in
        // extra-small text (about 7 px a character).
        let containers = 4.;
        let content = containers * (8. + 4.) + 4. + 3. * 7.;
        let ready = default_width(Col::Cell(1), "Ready", Shape::Pods, false);
        assert!(ready >= content + CELL_PADDING, "{ready}");
    }

    #[test]
    fn node_bars_keep_room_for_the_percentage() {
        // A node's bar cell: a 56 px figure, a 34 px percentage, two 8 px gaps and a bar.
        let fixed = 56. + 34. + 2. * 8. + CELL_PADDING;
        assert!(bar_min(Shape::Nodes) - fixed >= 50.);
        assert!(bar_min(Shape::Pods) <= bar_min(Shape::Nodes));
    }

    #[test]
    fn node_status_fits_kubectl_words() {
        let node = default_width(Col::Cell(1), "Status", Shape::Nodes, false);
        assert!(node >= needed("NotReady,SchedulingDisabled"), "{node}");
        // Other kinds keep a narrow Status ("Running", "Bound").
        assert!(default_width(Col::Cell(1), "Status", Shape::Other, false) < node);
    }

    #[test]
    fn pod_status_fits_kubectl_words() {
        let status = default_width(Col::Cell(2), "Status", Shape::Pods, false);
        for word in [
            "CrashLoopBackOff",
            "ImagePullBackOff",
            "ContainerCreating",
            "PodInitializing",
            "ErrImagePull",
            "Terminating",
        ] {
            assert!(status >= needed(word), "{word}: {status}");
        }
    }

    #[test]
    fn pods_table_fits_the_default_window() {
        // kubectl's pod columns with every namespace shown, the checkbox and the usage bars,
        // in the order `insert_usage_cols` puts them.
        let cols = [
            (Col::Namespace, "Namespace"),
            (Col::Cell(0), "Name"),
            (Col::Cell(1), "Ready"),
            (Col::Cell(2), "Status"),
            (Col::Cell(3), "Restarts"),
            (Col::Age(4), "Age"),
            (Col::Cpu, "CPU"),
            (Col::Memory, "Memory"),
        ];
        let bars = |col: Col| matches!(col, Col::Cpu | Col::Memory);
        let total: f32 =
            36. + cols.iter().map(|(col, name)| default_width(*col, name, Shape::Pods, bars(*col))).sum::<f32>();
        // The page beside the default sidebar, less a scrollbar.
        let room = crate::settings::WINDOW_SIZE.0 - crate::settings::SIDEBAR_WIDTH - 16.;
        assert!(total <= room, "{total} > {room}");
        for col in [Col::Cpu, Col::Memory] {
            assert!(default_width(col, "", Shape::Pods, true) >= bar_min(Shape::Pods));
        }
    }
}

#[cfg(test)]
mod link_tests {
    use super::{link_kind_of, linkable};

    #[test]
    fn ingress_hosts_split() {
        use super::ingress_hosts;
        let own = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        assert_eq!(ingress_hosts("a.com"), own(&[("a.com", "")]));
        assert_eq!(ingress_hosts("a.com,b.com"), own(&[("a.com", ""), ("b.com", "")]));
        assert_eq!(
            ingress_hosts("a.com,b.com,c.com + 2 more..."),
            own(&[("a.com", ""), ("b.com", ""), ("c.com", " + 2 more...")])
        );
        assert!(ingress_hosts("").is_empty());
    }

    #[test]
    fn links() {
        assert_eq!(link_kind_of("Secret Name"), Some("secrets"));
        assert_eq!(link_kind_of("NODE"), Some("nodes"));
        assert_eq!(link_kind_of("Status"), None);
        // An Issuer or a Store may be cluster-wide: no link that could open the wrong kind.
        assert_eq!(link_kind_of("Issuer"), None);
        assert_eq!(link_kind_of("Store"), None);
        assert_eq!(link_kind_of("ClusterIssuer"), Some("clusterissuers"));
        assert!(linkable("db-creds"));
        assert!(!linkable("<none>") && !linkable("a,b") && !linkable(" ") && !linkable("ns/name"));
    }

    #[test]
    fn cells_as_drawn() {
        use super::{ready_total, restart_count, shown_text};
        assert_eq!(restart_count("3 (2d4h ago)"), "3");
        assert_eq!(restart_count("0"), "0");
        assert_eq!(ready_total("1/2"), Some(2));
        assert_eq!(ready_total("Running"), None);
        assert_eq!(shown_text("web", true), "web  (deleting)");
    }
}

#[cfg(test)]
mod tone_tests {
    use super::{Col, ReadyTone, Shape, default_width, link_kind_of, ready_tone};
    use crate::k8s::{ColumnDef, Row};

    fn row(status: &str) -> (Row, Vec<ColumnDef>) {
        let defs = ["Name", "Ready", "Status"].map(|n| ColumnDef { name: n.into(), priority: 0 }).to_vec();
        let row = Row {
            uid: "u".into(),
            name: "x".into(),
            namespace: None,
            created: None,
            cells: vec!["x".into(), String::new(), status.into()],
            labels: "".into(),
            deleting: false,
            deleted_at: None,
        };
        (row, defs)
    }

    #[test]
    fn ready_counts_read_as_ready_short_or_muted() {
        let tone = |text: &str, status: &str| {
            let (row, defs) = row(status);
            ready_tone(text, &row, &defs)
        };
        assert_eq!(tone("2/2", "Running"), Some(ReadyTone::Ready));
        assert_eq!(tone("1/2", "Running"), Some(ReadyTone::Short));
        assert_eq!(tone("2/1", "Running"), Some(ReadyTone::Short));
        assert_eq!(tone("0/0", "Running"), Some(ReadyTone::Muted));
        // A finished pod: its containers are not ready, and need not be.
        assert_eq!(tone("0/1", "Completed"), Some(ReadyTone::Muted));
        assert_eq!(tone("0/1", "Succeeded"), Some(ReadyTone::Muted));
        assert_eq!(tone("0/1", "Error"), Some(ReadyTone::Short));
        assert_eq!(tone("Running", "Running"), None);
    }

    #[test]
    fn columns_that_name_objects_link_to_them() {
        for (header, kind) in [
            ("ConfigMapName", "configmaps"),
            ("Service", "services"),
            ("ServiceAccount", "serviceaccounts"),
            ("Pod", "pods"),
            ("Deployment", "deployments"),
            ("StatefulSet", "statefulsets"),
            ("Claim", "persistentvolumeclaims"),
            ("Volume", "persistentvolumes"),
            ("StorageClass", "storageclasses"),
            ("SecretStore", "secretstores"),
            ("ClusterSecretStore", "clustersecretstores"),
        ] {
            assert_eq!(link_kind_of(header), Some(kind), "{header}");
        }
        assert_eq!(link_kind_of("Age"), None);
    }

    #[test]
    fn wide_columns_for_long_values() {
        let w = |col, name| default_width(col, name, Shape::Other, false);
        assert_eq!(w(Col::Cell(0), "Name"), 340.);
        assert_eq!(w(Col::Cell(5), "Message"), 640.);
        assert_eq!(w(Col::Cell(4), "Object"), 320.);
        assert_eq!(w(Col::Cell(1), "Last Seen"), 90.);
        assert_eq!(w(Col::Cell(2), "Type"), 90.);
        assert_eq!(w(Col::Namespace, "Namespace"), 170.);
        assert_eq!(w(Col::Context, "Context"), 170.);
    }
}
