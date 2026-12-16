//! Text the mouse can select and Ctrl+C copy, on gpui-kit's window-wide text selection.
//!
//! - [`SelectableLine`]: styled lines with highlights (colors, find matches), as in the logs.
//!   A drag selects across lines, copied in their `order`.
//! - [`selectable`]: plain text on a page (a detail page's fields, lists, conditions). A drag
//!   from one to another selects both and every text drawn between them, copied in the order
//!   they are drawn, like a web page.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::{
    TextSelection, TextSelectionHandle, TextSelectionRegistration, TextSelectionRun, TextSelectionSnapshot,
};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;

pub struct SelectableLine {
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    order: u64,
}

impl SelectableLine {
    /// `text` as line `order`; `id` must stay the same from one frame to the next.
    pub fn new(
        id: impl Into<ElementId>,
        order: u64,
        text: impl Into<SharedString>,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
    ) -> Self {
        let text = text.into();
        Self { id: id.into(), styled: StyledText::new(text.clone()).with_highlights(highlights), text, order }
    }
}

impl IntoElement for SelectableLine {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SelectableLine {
    /// The line's selection participant, kept from frame to frame in the element's state.
    type RequestLayoutState = TextSelectionHandle;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, TextSelectionHandle) {
        let id = global_id.expect("a SelectableLine has an id");
        let handle = window.with_element_state(id, |kept: Option<TextSelectionHandle>, _| {
            let handle = kept.unwrap_or_else(|| TextSelectionHandle::new(self.text.clone(), cx));
            (handle.clone(), handle)
        });
        let (layout, ()) = self.styled.request_layout(global_id, inspector_id, window, cx);
        (layout, handle)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        handle: &mut TextSelectionHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.styled.prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox, bounds)
            .with_document_order(self.order)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(handle, window, cx);
        handle.register(registration, window, cx);
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        handle: &mut TextSelectionHandle,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled.layout().clone();
        let before = TextSelection::selected_text(window, cx);
        let run = TextSelectionRun::new(self.text.clone(), layout.clone(), bounds).with_document_order(self.order);
        let projection = handle.update_runs(&[run], cx);
        if before != TextSelection::selected_text(window, cx) {
            window.refresh();
        }
        let color = cx.theme().selection;
        for range in projection.ranges().iter().flatten() {
            paint_selection(&layout, range.clone(), color, window);
        }
        self.styled.paint(global_id, inspector_id, bounds, &mut (), &mut (), window, cx);
    }
}

/// Plain text the mouse can select along with the rest of the page; see [`selectable`].
pub struct Selectable {
    text: SharedString,
    styled: StyledText,
}

/// `text`, drawn as a plain string child would be (it takes the font, color, wrapping and
/// ellipsis of its parent), that a drag selects and Ctrl+C copies.
///
/// It needs no id: a text keeps its selection from one frame to the next by its content and
/// how many times the same text came before it in the window. Its place in the selection
/// is the order it is drawn in, so a drag from a label to a value further down selects the
/// texts between them, as on a web page. Text cut short with an ellipsis is selected, and
/// copied, whole. Text off screen takes no part unless it is selected, so a long page costs
/// the selection only what is on screen.
pub fn selectable(text: impl Into<SharedString>) -> Selectable {
    let text = text.into();
    Selectable { styled: StyledText::new(text.clone()), text }
}

impl Selectable {
    /// Parts of the text in their own style (a color, a weight, faded): one text where a row
    /// of small ones, each in its own element, would cost a layout of its own on every frame.
    pub fn with_highlights(mut self, highlights: Vec<(Range<usize>, HighlightStyle)>) -> Self {
        self.styled = StyledText::new(self.text.clone()).with_highlights(highlights);
        self
    }
}

/// A right-click menu with "Copy" for the text selected in the window (disabled when there
/// is none), for `context_menu` on a page of selectable text.
pub fn copy_menu(menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let text = TextSelection::selected_text(window, cx).trim().to_string();
    let none = text.is_empty();
    menu.item(
        PopupMenuItem::new("Copy")
            .icon(Lucide::Copy)
            .disabled(none)
            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
    )
}

/// A tooltip of `text` that a drag selects and Ctrl+C copies, for `hoverable_tooltip`: the
/// tooltip stays open while the pointer is over it.
pub fn text_tip(text: impl Into<SharedString>, window: &mut Window, cx: &mut App) -> AnyView {
    let text = text.into();
    Tooltip::element(move |_, _| selectable(text.clone())).build(window, cx)
}

/// A notification whose message a drag selects and Ctrl+C copies (an error to paste into an
/// issue, a path just saved): `Notification::info` and the others draw theirs as plain text.
fn note(kind: NotificationType, message: impl Into<SharedString>) -> Notification {
    let message = message.into();
    Notification::new()
        .with_type(kind)
        .content(move |_, _, _| div().text_sm().child(selectable(message.clone())).into_any_element())
}

/// `Notification::info`, its message selectable.
pub fn info(message: impl Into<SharedString>) -> Notification {
    note(NotificationType::Info, message)
}

/// `Notification::success`, its message selectable.
pub fn success(message: impl Into<SharedString>) -> Notification {
    note(NotificationType::Success, message)
}

/// `Notification::warning`, its message selectable.
pub fn warning(message: impl Into<SharedString>) -> Notification {
    note(NotificationType::Warning, message)
}

/// `Notification::error`, its message selectable.
pub fn error(message: impl Into<SharedString>) -> Notification {
    note(NotificationType::Error, message)
}

/// Whether a click on something that holds selectable text (a link) ended a drag that
/// selected text: then it is not a click.
pub fn dragged(event: &ClickEvent) -> bool {
    match event {
        ClickEvent::Mouse(click) => moved(click.down.position, click.up.position),
        _ => false,
    }
}

/// Keeps a drag that selects text from also clicking what the text is in: a table row, a
/// card, a chip, a link. Mount one per window, painted after everything else (`deferred`, at
/// the highest priority), so that its handlers run after every other one in the capture
/// phase.
///
/// When the left button comes up away from where it went down (more than 3 px) and the drag
/// selected text, the release ends the selection and goes no further: no click fires. The
/// selection layer then never saw the release, so the next press clears the selection
/// itself, as the layer would have.
///
/// It also ends the selection's drag on every release of the left button, and on a move
/// with that button up after a press whose release never came: the selection layer ends it
/// only on a release that reaches it, and a click that stops the release (or a release
/// outside the window) would leave the pointer selecting text with no button held.
pub struct ClickGuard;

/// Where the left button went down in each window, and whether the last release was kept
/// from the rest of the window.
#[derive(Default)]
struct Presses(HashMap<WindowId, Press>);

#[derive(Default, Clone, Copy)]
struct Press {
    down: Option<Point<Pixels>>,
    swallowed: bool,
}

impl Global for Presses {}

/// Whether a release at `up` ends a drag from `down`, not a click (more than 3 px away).
pub fn moved(down: Point<Pixels>, up: Point<Pixels>) -> bool {
    (up.x - down.x).abs() > px(3.) || (up.y - down.y).abs() > px(3.)
}

impl IntoElement for ClickGuard {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for ClickGuard {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (window.request_layout(Style::default(), [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        _: &mut App,
    ) {
        let id = window.window_handle().window_id();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if !phase.capture() || event.button != MouseButton::Left {
                return;
            }
            let press = cx.default_global::<Presses>().0.entry(id).or_default();
            let swallowed = std::mem::take(&mut press.swallowed);
            press.down = Some(event.position);
            if swallowed {
                TextSelection::clear(window, cx);
            }
        });
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            // A press whose release never came (the button came up outside the window, or
            // something stopped the release in the capture phase): the drag ends here, or
            // the pointer would go on selecting with no button held.
            if !phase.capture() || event.pressed_button == Some(MouseButton::Left) {
                return;
            }
            let press = cx.default_global::<Presses>().0.get_mut(&id).and_then(|p| p.down.take());
            if press.is_some() {
                TextSelection::end(window, cx);
                window.refresh();
            }
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if !phase.capture() || event.button != MouseButton::Left {
                return;
            }
            // The selection ends its drag in the bubble phase, last of all: a click that
            // stops the release there (a link, a row) would leave the drag going, and the
            // pointer would select with no button held. End it here, before anyone can.
            TextSelection::end(window, cx);
            let down = cx.default_global::<Presses>().0.get_mut(&id).and_then(|p| p.down.take());
            let dragged = down.is_some_and(|down| moved(down, event.position));
            if !dragged || cx.has_active_drag() || TextSelection::selected_text(window, cx).trim().is_empty() {
                return;
            }
            TextSelection::end(window, cx);
            cx.default_global::<Presses>().0.entry(id).or_default().swallowed = true;
            window.refresh();
            cx.stop_propagation();
        });
    }
}

impl IntoElement for Selectable {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Selectable {
    type RequestLayoutState = ();
    /// The text's participant and where it is; None when it takes no part this frame (off
    /// screen and not selected).
    type PrepaintState = Option<Placed>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.styled.request_layout(global_id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Placed> {
        self.styled.prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        let (participant, order, band) = participant(&self.text, window, cx);
        // Text selected stays in (a drag that scrolled past it); other text off screen is out.
        let selected = participant.handle.snapshot(cx).is_some();
        if !selected && !window.content_mask().bounds.intersects(&bounds) {
            return None;
        }
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        // While there is a selection, each participant registering goes over every other
        // one: a frame would cost the square of their number. So only the text near the
        // lines it spans, or under the pointer, registers; the rest does when pressed.
        let near = band.is_none_or(|(top, bottom)| bounds.bottom() >= top && bounds.top() <= bottom)
            || bounds.contains(&window.mouse_position());
        let placed = Placed { participant, order, hitbox, bounds, registered: selected || near };
        if placed.registered {
            placed.register(window, cx);
        }
        Some(placed)
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        state: &mut Option<Placed>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(placed) = state {
            placed.participant.paint(&self.text, self.styled.layout(), bounds, placed.order, window, cx);
            if !placed.registered {
                // Pressed: it joins before the selection looks for what is under the press.
                let placed = placed.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase.capture() && event.button == MouseButton::Left && placed.hitbox.is_hovered(window) {
                        placed.register(window, cx);
                    }
                });
            }
        }
        self.styled.paint(global_id, inspector_id, bounds, &mut (), &mut (), window, cx);
    }
}

/// A selectable text as drawn this frame.
#[derive(Clone)]
pub struct Placed {
    participant: Participant,
    /// Its place in the window's order.
    order: u64,
    hitbox: Hitbox,
    bounds: Bounds<Pixels>,
    /// It told the selection where it is this frame.
    registered: bool,
}

impl Placed {
    fn register(&self, window: &mut Window, cx: &mut App) {
        // Tied to the element: a frame replayed from a view gpui did not draw again keeps it,
        // and the selection it holds (a table's rows are, while a drag goes over them).
        // A drag scrolls the clip its anchor is drawn in when it nears that clip's top or
        // bottom (16 px in). A clip a line or two tall (a table cell, a chip cut short) is
        // not what scrolls: going by it scrolled the table on every drag over a cell, which
        // lost the selection. Then the window's edges are the ones that scroll.
        let mut hitbox = self.hitbox.clone();
        hitbox.content_mask.bounds = drag_scroll_clip(hitbox.content_mask.bounds, window.viewport_size());
        let registration = TextSelectionRegistration::new(hitbox, self.bounds)
            .with_document_order(self.order)
            .with_text_bounds(vec![self.bounds])
            .with_rendered_element(&self.participant.handle, window, cx);
        self.participant.handle.register(registration, window, cx);
    }
}

/// A selectable text's part in the window's selection, and what it copies.
#[derive(Clone)]
pub struct Participant {
    handle: TextSelectionHandle,
    /// What the text copies: the part of it that is selected, worked out as it is painted.
    copied: Rc<RefCell<String>>,
}

impl Participant {
    fn new(cx: &mut App) -> Self {
        let handle = TextSelectionHandle::new(String::new(), cx);
        let copied = Rc::new(RefCell::new(String::new()));
        let text = copied.clone();
        handle.copy_with(move |_| text.borrow().clone(), cx);
        Self { handle, copied }
    }

    /// Paint the selection behind `text` and note what it copies.
    fn paint(
        &self,
        text: &SharedString,
        layout: &TextLayout,
        bounds: Bounds<Pixels>,
        order: u64,
        window: &mut Window,
        cx: &mut App,
    ) {
        let selection = self.handle.snapshot(cx);
        // Cut short with an ellipsis: what is drawn is not the text. Comparing the texts
        // allocates, so only while there is a selection to draw.
        let shortened = layout.len() != text.len() || (selection.is_some() && layout.text() != **text);
        let drawn: SharedString = if shortened && selection.is_some() { layout.text().into() } else { text.clone() };
        let run = TextSelectionRun::new(drawn, layout.clone(), bounds).with_document_order(order);
        let projection = self.handle.update_runs(&[run], cx);
        let color = cx.theme().selection;
        let mut copied = self.copied.borrow_mut();
        copied.clear();
        if shortened {
            if selection.is_some_and(|s| covers(&s, bounds)) {
                window.paint_quad(fill(bounds, color));
                copied.push_str(text);
            }
        } else {
            for range in projection.ranges().iter().flatten() {
                paint_selection(layout, range.clone(), color, window);
                copied.push_str(&text[range.clone()]);
            }
        }
    }
}

/// Whether a selection that reaches a text drawn at `bounds` covers some of it: the lines it
/// spans cross the text, and it is not a click (both ends at the same point). A participant
/// can be in a selection's order without being under it (another pane's text).
fn covers(selection: &TextSelectionSnapshot, bounds: Bounds<Pixels>) -> bool {
    let Some(points) = selection.window_points() else { return false };
    let (anchor, cursor) = (points.anchor(), points.cursor());
    anchor != cursor && bounds.bottom() > anchor.y.min(cursor.y) && bounds.top() <= anchor.y.max(cursor.y)
}

/// Each window's selectable texts, so that a text keeps its participant from one frame to
/// the next: by its content, then by how many times the same text came before it.
#[derive(Default)]
struct Texts(HashMap<WindowId, Frame>);

impl Global for Texts {}

#[derive(Default)]
struct Frame {
    /// The participants of the last frame, by text, in the order they were drawn.
    last: HashMap<SharedString, VecDeque<Participant>>,
    /// Those of the frame being drawn.
    this: HashMap<SharedString, VecDeque<Participant>>,
    /// The next text's place in the window's order.
    order: u64,
    /// A frame is being drawn: its end is already scheduled.
    open: bool,
    /// While there is a selection, the lines it spans (top and bottom, with a margin).
    band: Option<(Pixels, Pixels)>,
}

/// The smallest clip a drag scrolls (see `Placed::register`).
const MIN_SCROLL_CLIP: Pixels = px(64.);

/// The clip whose top and bottom edges scroll a drag that started in text drawn in `clip`:
/// `clip`, or the window when `clip` is too short to be a list or a page (a table cell).
fn drag_scroll_clip(clip: Bounds<Pixels>, viewport: Size<Pixels>) -> Bounds<Pixels> {
    if clip.size.height < MIN_SCROLL_CLIP { Bounds::new(point(px(0.), px(0.)), viewport) } else { clip }
}

/// How far around the lines a selection spans text stays ready to join it.
const BAND_MARGIN: Pixels = px(48.);

/// `text`'s participant (last frame's, when it was drawn then), its place in the order, and
/// the lines the selection spans.
fn participant(text: &SharedString, window: &mut Window, cx: &mut App) -> (Participant, u64, Option<(Pixels, Pixels)>) {
    let id = window.window_handle().window_id();
    if cx.default_global::<Texts>().0.get(&id).is_none_or(|frame| !frame.open) {
        let band = selection_band(id, cx);
        let frame = cx.default_global::<Texts>().0.entry(id).or_default();
        frame.open = true;
        frame.band = band;
        window.defer(cx, move |_, cx| end_frame(id, cx));
    }
    let frame = cx.default_global::<Texts>().0.entry(id).or_default();
    let (order, band) = (frame.order, frame.band);
    frame.order += 1;
    let kept = frame.last.get_mut(text).and_then(VecDeque::pop_front);
    let participant = kept.unwrap_or_else(|| Participant::new(cx));
    let frame = cx.default_global::<Texts>().0.entry(id).or_default();
    frame.this.entry(text.clone()).or_default().push_back(participant.clone());
    (participant, order, band)
}

/// The lines the selection of the window's texts spans, from what the last frame's texts
/// were told of it; None when there is none.
fn selection_band(id: WindowId, cx: &mut App) -> Option<(Pixels, Pixels)> {
    let handles: Vec<TextSelectionHandle> = cx
        .default_global::<Texts>()
        .0
        .get(&id)
        .map_or_default(|frame| frame.last.values().flatten().map(|p| p.handle.clone()).collect());
    let selection = handles.iter().find_map(|handle| handle.snapshot(cx))?;
    let points = selection.window_points()?;
    let (anchor, cursor) = (points.anchor().y, points.cursor().y);
    Some((anchor.min(cursor) - BAND_MARGIN, anchor.max(cursor) + BAND_MARGIN))
}

/// After a frame: what it drew is what the next one looks up; texts it did not draw are
/// dropped, and so are the windows that closed.
fn end_frame(id: WindowId, cx: &mut App) {
    let open: HashSet<WindowId> = cx.windows().iter().map(AnyWindowHandle::window_id).collect();
    // A text the frame did not draw (it replayed the last one's) keeps its participants while
    // one of them holds the selection: dropping them would clear the selection.
    let kept: Vec<SharedString> = cx.try_global::<Texts>().and_then(|t| t.0.get(&id)).map_or_default(|frame| {
        frame
            .last
            .iter()
            .filter(|(text, _)| !frame.this.contains_key(*text))
            .filter(|(_, ps)| ps.iter().any(|p| p.handle.snapshot(cx).is_some()))
            .map(|(text, _)| text.clone())
            .collect()
    });
    let texts = cx.default_global::<Texts>();
    texts.0.retain(|window, _| open.contains(window));
    if let Some(frame) = texts.0.get_mut(&id) {
        for text in kept {
            if let Some(ps) = frame.last.remove(&text) {
                frame.this.insert(text, ps);
            }
        }
        frame.last = std::mem::take(&mut frame.this);
        frame.order = 0;
        frame.open = false;
    }
}

/// The selection's background behind `range`, over as many wrapped lines as it spans.
fn paint_selection(layout: &TextLayout, range: Range<usize>, color: Hsla, window: &mut Window) {
    let (Some(start), Some(end)) = (layout.position_for_index(range.start), layout.position_for_index(range.end))
    else {
        return;
    };
    let (bounds, line) = (layout.bounds(), layout.line_height());
    let mut quads = Vec::with_capacity(3);
    if start.y == end.y {
        quads.push(Bounds::from_corners(start, point(end.x, end.y + line)));
    } else {
        quads.push(Bounds::from_corners(start, point(bounds.right(), start.y + line)));
        if end.y > start.y + line {
            quads.push(Bounds::from_corners(point(bounds.left(), start.y + line), point(bounds.right(), end.y)));
        }
        quads.push(Bounds::from_corners(point(bounds.left(), end.y), point(end.x, end.y + line)));
    }
    for quad in quads {
        window.paint_quad(fill(quad, color));
    }
}

#[cfg(all(test, feature = "dev"))]
mod tests {
    use gpui_kit::base::{TextSelection, TextSelectionLayer};
    use gpui_kit::{
        AppContext as _, ClickEvent, Context, FocusHandle, HighlightStyle, InteractiveElement as _, IntoElement,
        Modifiers, MouseButton, MouseClickEvent, MouseDownEvent, MouseUpEvent, ParentElement as _, Render,
        StatefulInteractiveElement as _, Styled as _, TestAppContext, VisualTestContext, Window, div, point, px, red,
    };

    use super::{ClickGuard, SelectableLine, dragged, selectable};

    struct Lines;

    impl Render for Lines {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let line = |i: usize, text: &'static str| {
                let red = HighlightStyle { color: Some(red()), ..Default::default() };
                div().h(px(20.)).child(SelectableLine::new(("line", i), i as u64, text, vec![(0..2, red)]))
            };
            let texts = ["alpha one", "beta two"];
            div().size_full().child(TextSelectionLayer).child(
                div().w(px(300.)).h(px(200.)).child(
                    gpui_kit::uniform_list("lines", 2, move |range, _, _| {
                        range.map(|i| line(i, texts[i]).into_any_element()).collect()
                    })
                    .size_full(),
                ),
            )
        }
    }

    #[gpui_kit::test]
    fn a_drag_selects_across_lines(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|_, _| Lines);
        cx.update(|window, cx| drop(window.draw(cx)));
        cx.simulate_mouse_down(point(px(1.), px(10.)), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(point(px(290.), px(30.)), Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(point(px(290.), px(30.)), MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| {
            drop(window.draw(cx));
            assert_eq!(TextSelection::selected_text(window, cx), "alpha one\nbeta two");
        });
    }

    /// Fields as a detail page draws them, a label above its value, then a value cut short.
    struct Fields(FocusHandle);

    impl Render for Fields {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let line = |text: &'static str| div().h(px(20.)).child(selectable(text));
            div()
                .track_focus(&self.0)
                .size_full()
                .flex()
                .flex_col()
                .child(line("Hostname"))
                .child(line("node-1"))
                .child(line("InternalIP"))
                .child(line("10.0.0.1"))
                .child(
                    div()
                        .w(px(80.))
                        .h(px(20.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(selectable("an-annotation-cut-short")),
                )
        }
    }

    /// The fields in a window as the app opens them (a Root, which copies on Ctrl+C), focused.
    fn fields(cx: &mut TestAppContext) -> &mut VisualTestContext {
        cx.update(gpui_kit::init);
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let fields = cx.new(|cx| Fields(cx.focus_handle()));
            view = Some(fields.clone());
            gpui_kit::base::Root::new(fields, window, cx)
        });
        let view = view.expect("the window was built");
        cx.update(|window, cx| {
            let focus = view.read(cx).0.clone();
            focus.focus(window, cx);
            drop(window.draw(cx));
        });
        cx
    }

    fn drag(cx: &mut VisualTestContext, from: (f32, f32), to: (f32, f32)) -> String {
        let (from, to) = (point(px(from.0), px(from.1)), point(px(to.0), px(to.1)));
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| {
            drop(window.draw(cx));
            TextSelection::selected_text(window, cx)
        })
    }

    #[gpui_kit::test]
    fn a_drag_over_a_value_selects_it_and_ctrl_c_copies_it(cx: &mut TestAppContext) {
        let cx = fields(cx);
        assert_eq!(drag(cx, (1., 30.), (190., 30.)), "node-1");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-c" } else { "ctrl-c" });
        assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("node-1"));
    }

    #[gpui_kit::test]
    fn a_drag_selects_the_fields_between_its_ends_in_order(cx: &mut TestAppContext) {
        let cx = fields(cx);
        assert_eq!(drag(cx, (1., 10.), (190., 70.)), "Hostname\nnode-1\nInternalIP\n10.0.0.1");
    }

    #[gpui_kit::test]
    fn text_cut_short_is_selected_whole(cx: &mut TestAppContext) {
        let cx = fields(cx);
        assert_eq!(drag(cx, (1., 90.), (70., 90.)), "an-annotation-cut-short");
    }

    #[gpui_kit::test]
    fn a_click_selects_nothing(cx: &mut TestAppContext) {
        let cx = fields(cx);
        assert_eq!(drag(cx, (7., 30.), (7., 30.)), "");
        assert_eq!(drag(cx, (7., 90.), (7., 90.)), "");
    }

    #[test]
    fn a_click_is_not_a_drag() {
        let click = |from: f32, to: f32| {
            ClickEvent::Mouse(MouseClickEvent {
                down: MouseDownEvent { position: point(px(from), px(10.)), ..Default::default() },
                up: MouseUpEvent { position: point(px(to), px(10.)), ..Default::default() },
            })
        };
        assert!(!dragged(&click(10., 10.)));
        assert!(!dragged(&click(10., 12.)));
        assert!(dragged(&click(10., 40.)));
    }

    /// A clickable row holding text, as a table or a list draws one, with the app's guard.
    struct Row {
        focus: FocusHandle,
        clicks: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            div()
                .track_focus(&self.focus)
                .size_full()
                .child(
                    div()
                        .id("row")
                        .w(px(300.))
                        .h(px(20.))
                        .on_click(move |_, _, _| clicks.set(clicks.get() + 1))
                        .child(selectable("argocd-server-7d9f")),
                )
                .child(gpui_kit::deferred(ClickGuard).with_priority(usize::MAX))
        }
    }

    fn row(cx: &mut TestAppContext) -> (&mut VisualTestContext, std::rc::Rc<std::cell::Cell<usize>>) {
        cx.update(gpui_kit::init);
        let clicks = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut view = None;
        let counted = clicks.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let row = cx.new(|cx| Row { focus: cx.focus_handle(), clicks: counted });
            view = Some(row.clone());
            gpui_kit::base::Root::new(row, window, cx)
        });
        let view = view.expect("the window was built");
        cx.update(|window, cx| {
            let focus = view.read(cx).focus.clone();
            focus.focus(window, cx);
            drop(window.draw(cx));
        });
        (cx, clicks)
    }

    /// A press, a move drawn as a real one is, and a release.
    fn press_move_release(cx: &mut VisualTestContext, from: (f32, f32), to: (f32, f32)) -> String {
        let (from, to) = (point(px(from.0), px(from.1)), point(px(to.0), px(to.1)));
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        cx.update(|window, cx| drop(window.draw(cx)));
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| {
            drop(window.draw(cx));
            TextSelection::selected_text(window, cx)
        })
    }

    #[gpui_kit::test]
    fn a_drag_that_selects_text_in_a_row_does_not_click_it(cx: &mut TestAppContext) {
        let (cx, clicks) = row(cx);
        assert_eq!(press_move_release(cx, (1., 10.), (290., 10.)), "argocd-server-7d9f");
        assert_eq!(clicks.get(), 0);
        cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-c" } else { "ctrl-c" });
        assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("argocd-server-7d9f"));
    }

    #[gpui_kit::test]
    fn a_click_on_text_in_a_row_still_clicks_it(cx: &mut TestAppContext) {
        let (cx, clicks) = row(cx);
        assert_eq!(press_move_release(cx, (20., 10.), (20., 10.)), "");
        assert_eq!(clicks.get(), 1);
    }

    #[gpui_kit::test]
    fn after_a_drag_the_next_click_clears_the_selection_and_clicks(cx: &mut TestAppContext) {
        let (cx, clicks) = row(cx);
        press_move_release(cx, (1., 10.), (290., 10.));
        assert_eq!(press_move_release(cx, (20., 10.), (20., 10.)), "");
        assert_eq!(clicks.get(), 1);
        // And a drag after that selects again.
        assert_eq!(press_move_release(cx, (1., 10.), (290., 10.)), "argocd-server-7d9f");
        assert_eq!(clicks.get(), 1);
    }

    /// A pod's page with a link to its node that opens the node's page in its place, as the
    /// app's links do. `stops`: the link's click stops the event there, as some do (a table's
    /// namespace link), so the selection never sees the release.
    struct Nav {
        focus: FocusHandle,
        node_page: bool,
        stops: bool,
    }

    impl Render for Nav {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let line = |text: &'static str| div().h(px(20.)).child(selectable(text));
            let page = if self.node_page {
                div().child(line("node-1")).child(line("Labels")).child(line("kubernetes.io/hostname=node-1"))
            } else {
                let stops = self.stops;
                div().child(line("web-7d9f")).child(line("Node")).child(
                    div()
                        .id("node-link")
                        .w(px(100.))
                        .h(px(20.))
                        .on_click(cx.listener(move |this, click, _, cx| {
                            if dragged(click) {
                                return;
                            }
                            this.node_page = true;
                            if stops {
                                cx.stop_propagation();
                            }
                            cx.notify();
                        }))
                        .child(selectable("node-1")),
                )
            };
            div()
                .track_focus(&self.focus)
                .size_full()
                .child(page)
                .child(gpui_kit::deferred(ClickGuard).with_priority(usize::MAX))
        }
    }

    fn nav(cx: &mut TestAppContext, stops: bool) -> &mut VisualTestContext {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let nav = cx.new(|cx| Nav { focus: cx.focus_handle(), node_page: false, stops });
            gpui_kit::base::Root::new(nav, window, cx)
        });
        cx.update(|window, cx| drop(window.draw(cx)));
        cx
    }

    /// The pointer moved with no button held, then what is selected.
    fn hover(cx: &mut VisualTestContext, to: (f32, f32)) -> String {
        cx.simulate_mouse_move(point(px(to.0), px(to.1)), None, Modifiers::default());
        cx.update(|window, cx| {
            drop(window.draw(cx));
            TextSelection::selected_text(window, cx)
        })
    }

    /// After a click on the link opened the node's page: moving the pointer with no button
    /// held selects nothing, and a drag on that page selects as it should.
    fn click_through(cx: &mut TestAppContext, stops: bool) {
        let cx = nav(cx, stops);
        assert_eq!(press_move_release(cx, (20., 50.), (20., 50.)), "");
        assert_eq!(hover(cx, (290., 50.)), "");
        assert_eq!(hover(cx, (290., 10.)), "");
        assert_eq!(press_move_release(cx, (1., 30.), (290., 50.)), "Labels\nkubernetes.io/hostname=node-1");
    }

    #[gpui_kit::test]
    fn after_a_link_opens_a_page_moving_the_pointer_selects_nothing(cx: &mut TestAppContext) {
        click_through(cx, false);
    }

    #[gpui_kit::test]
    fn after_a_link_that_stops_the_release_moving_the_pointer_selects_nothing(cx: &mut TestAppContext) {
        click_through(cx, true);
    }

    #[gpui_kit::test]
    fn a_release_the_window_never_saw_ends_the_drag(cx: &mut TestAppContext) {
        let cx = nav(cx, false);
        cx.simulate_mouse_down(point(px(1.), px(10.)), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(point(px(40.), px(10.)), Some(MouseButton::Left), Modifiers::default());
        let selected = cx.update(|window, cx| {
            drop(window.draw(cx));
            TextSelection::selected_text(window, cx)
        });
        assert!(!selected.is_empty());
        // The button came up outside the window, or the release went to something else: the
        // selection stays as it was, the pointer no longer moves it.
        assert_eq!(hover(cx, (290., 50.)), selected);
        assert_eq!(hover(cx, (290., 30.)), selected);
    }

    struct Pods;

    impl gpui_kit::component::table::TableDelegate for Pods {
        fn columns_count(&self, _: &gpui_kit::App) -> usize {
            2
        }
        fn rows_count(&self, _: &gpui_kit::App) -> usize {
            3
        }
        fn column(&self, ix: usize, _: &gpui_kit::App) -> gpui_kit::component::table::Column {
            gpui_kit::component::table::Column::new(if ix == 0 { "name" } else { "ns" }, "Name").width(px(200.))
        }
        fn render_td(
            &mut self,
            row: usize,
            col: usize,
            _: &mut Window,
            _: &mut Context<gpui_kit::component::table::TableState<Self>>,
        ) -> impl IntoElement {
            div().child(selectable(format!("pod-{row}-{col}")))
        }
    }

    struct PodTable(gpui_kit::Entity<gpui_kit::component::table::TableState<Pods>>, FocusHandle);

    impl Render for PodTable {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .track_focus(&self.1)
                .size_full()
                .child(gpui_kit::component::table::DataTable::new(&self.0))
                .child(gpui_kit::deferred(ClickGuard).with_priority(usize::MAX))
        }
    }

    #[gpui_kit::test]
    fn a_drag_over_a_table_cell_selects_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let table = cx.new(|cx| gpui_kit::component::table::TableState::new(Pods, window, cx));
            let view = cx.new(|cx| PodTable(table, cx.focus_handle()));
            gpui_kit::base::Root::new(view, window, cx)
        });
        cx.update(|window, cx| drop(window.draw(cx)));
        let mut found = None;
        // The first row, under the header.
        for y in (0..120).step_by(4) {
            let s = press_move_release(cx, (8., y as f32), (190., y as f32));
            if !s.is_empty() {
                found = Some((y, s));
                break;
            }
        }
        let (y, text) = found.expect("the first row's cell");
        assert_eq!(text, "pod-0-0");
        // Over two rows, a drag selects every cell between its ends, row by row.
        assert_eq!(
            press_move_release(cx, (8., y as f32), (300., y as f32 + 40.)),
            "pod-0-0\npod-0-1\npod-1-0\npod-1-1"
        );
    }

    #[test]
    fn a_drag_scrolls_a_list_not_a_cell() {
        use gpui_kit::{Bounds, size};
        let window = size(px(1500.), px(920.));
        let cell = Bounds::new(point(px(400.), px(107.)), size(px(140.), px(30.)));
        let list = Bounds::new(point(px(260.), px(100.)), size(px(1200.), px(800.)));
        assert_eq!(super::drag_scroll_clip(cell, window), Bounds::new(point(px(0.), px(0.)), window));
        assert_eq!(super::drag_scroll_clip(list, window), list);
        let edge = Bounds::new(point(px(0.), px(0.)), size(px(100.), super::MIN_SCROLL_CLIP));
        assert_eq!(super::drag_scroll_clip(edge, window), edge);
    }
}
