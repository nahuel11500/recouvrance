//! The tables of the list dialogs (Pods, CronJobs): gpui-kit's table, as the resource pages
//! have it, so each column can be made wider or narrower with the mouse, its edge dragged in
//! the header. The widths stay while the environment's page is open: the rows change with
//! each read, the columns don't. A row can open an object: a click on a pod's row opens its
//! page in the app (`ArgoView::open_from_list`).

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ArgoView;
use crate::k8s::argo::diagnosis::Res;
use crate::status::Tone;
use crate::ui::selectable::selectable;

/// A row's height in the table, and its header's.
const ROW_H: f32 = 36.;
/// Rows seen at once; the others scroll.
const ROWS_SEEN: usize = 16;

/// What a cell shows: plain data, drawn on each frame.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Cell {
    /// Text: in the mono font, greyed, bold, in a color, as asked.
    Text {
        text: SharedString,
        mono: bool,
        muted: bool,
        bold: bool,
        color: Option<Hsla>,
    },
    /// An icon in `color`, and words in `text_color` (the icon's when None): a status, a name.
    Mark {
        icon: Lucide,
        color: Hsla,
        text: SharedString,
        text_color: Option<Hsla>,
        bold: bool,
    },
    /// A CronJob's runs, a square each, oldest first, and a dashed one for a run it missed.
    Runs {
        tones: Vec<Tone>,
        missed: bool,
    },
    /// A button showing `res` in the Events & logs panel.
    Open {
        label: SharedString,
        res: Res,
    },
    Empty,
}

impl Cell {
    pub(super) fn text(text: impl Into<SharedString>) -> Self {
        Self::Text { text: text.into(), mono: false, muted: false, bold: false, color: None }
    }

    pub(super) fn muted(text: impl Into<SharedString>) -> Self {
        Self::Text { text: text.into(), mono: false, muted: true, bold: false, color: None }
    }

    pub(super) fn mono(text: impl Into<SharedString>) -> Self {
        Self::Text { text: text.into(), mono: true, muted: false, bold: false, color: None }
    }
}

/// A column: its key, its name in the header, its width before the user drags it.
pub(super) struct Col(pub &'static str, pub &'static str, pub f32);

/// The rows of a list dialog, and its columns.
pub(super) struct ListTable {
    columns: Vec<Col>,
    rows: Vec<Vec<Cell>>,
    /// What a click on each row opens in the app, on the cluster it deploys to (None: nothing).
    opens: Vec<Option<Res>>,
    /// The page, for `Open` (the Events & logs panel is its own) and the rows that open.
    argo: WeakEntity<ArgoView>,
}

impl ListTable {
    /// A table of `columns`, showing what `argo` opens.
    pub(super) fn state(
        columns: Vec<Col>,
        argo: WeakEntity<ArgoView>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<TableState<Self>> {
        cx.new(|cx| {
            TableState::new(Self { columns, rows: Vec::new(), opens: Vec::new(), argo }, window, cx)
                .row_selectable(false)
                .col_movable(false)
                .sortable(false)
        })
    }
}

impl TableDelegate for ListTable {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let Col(key, name, width) = self.columns[col_ix];
        Column::new(key, name).width(px(width)).min_width(px(40.))
    }

    /// A row that opens an object: the pointer over it, a click opens it.
    fn render_tr(&mut self, row_ix: usize, _: &mut Window, _: &mut Context<TableState<Self>>) -> Stateful<Div> {
        let tr = div().id(("row", row_ix));
        let Some(res) = self.opens.get(row_ix).cloned().flatten() else { return tr };
        let argo = self.argo.clone();
        tr.cursor_pointer().on_click(move |_, window, cx| {
            let res = res.clone();
            let _ = argo.update(cx, |a, cx| a.open_from_list(res, window, cx));
        })
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let Some(cell) = self.rows.get(row_ix).and_then(|r| r.get(col_ix)).cloned() else {
            return div().into_any_element();
        };
        match cell {
            Cell::Text { text, mono, muted, bold, color } => div()
                .min_w_0()
                .truncate()
                .when(mono, |d| d.font_family(theme.mono_font_family.clone()).text_sm())
                .when(muted, |d| d.text_color(theme.muted_foreground))
                .when_some(color, Styled::text_color)
                .when(bold, |d| d.font_weight(FontWeight::SEMIBOLD))
                .child(selectable(text))
                .into_any_element(),
            Cell::Mark { icon, color, text, text_color, bold } => h_flex()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .child(Icon::new(icon).size_4().flex_none().text_color(color))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(text_color.unwrap_or(color))
                        .when(bold, |d| d.font_weight(FontWeight::BOLD))
                        .child(selectable(text)),
                )
                .into_any_element(),
            Cell::Runs { tones, missed } => h_flex()
                .gap(px(3.))
                .items_center()
                .children(tones.into_iter().map(|t| super::overview::run_square(t, cx)))
                .when(missed, |h| h.child(super::overview::missed_square(cx)))
                .into_any_element(),
            Cell::Open { label, res } => {
                let argo = self.argo.clone();
                Button::new(("argo-list-open", row_ix))
                    .xsmall()
                    .ghost()
                    .label(label)
                    .on_click(move |_, window, cx| {
                        let res = res.clone();
                        let _ = argo.update(cx, |a, cx| a.open_panel(res, window, cx));
                    })
                    .into_any_element()
            }
            Cell::Empty => div().into_any_element(),
        }
    }
}

/// The table of `state`, holding `rows`, a click on each opening what `opens` says for it
/// (empty: none opens): set when they changed (the widths the user gave the columns stay), as
/// high as its rows up to `ROWS_SEEN`, then it scrolls.
pub(super) fn list_table(
    state: &Entity<TableState<ListTable>>,
    rows: Vec<Vec<Cell>>,
    opens: Vec<Option<Res>>,
    cx: &mut App,
) -> Div {
    let seen = rows.len().clamp(1, ROWS_SEEN);
    state.update(cx, |t, cx| {
        let d = t.delegate_mut();
        if d.rows != rows || d.opens != opens {
            d.rows = rows;
            d.opens = opens;
            cx.notify();
        }
    });
    div().w_full().h(px(ROW_H * (seen + 1) as f32 + 4.)).child(DataTable::new(state).stripe(false).bordered(false))
}
