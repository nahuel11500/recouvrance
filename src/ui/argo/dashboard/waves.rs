//! The waves of a sync, as the Sync card, the Sync dialog and Stop the sync show them: a
//! square per wave (round for a wave of hooks only), grouped by phase, the one running (or
//! where the sync stopped) larger with a halo; and the words that say where a sync is.

use crate::ui::selectable::selectable;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, Size, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::k8s::argo::sync_phases::{PhaseName, SyncPhases};
use crate::k8s::argo::sync_waves::{Member, Stage, SyncWaves, Wave, WaveState, kind_count};
use crate::status::Tone;

/// A wave's square in the strip, and the current one's.
const SQUARE: f32 = 13.;
const CURRENT: f32 = 17.;

/// A wave's color: green done, blue running, red failed, grey not reached.
pub(super) fn wave_color(state: WaveState, cx: &App) -> Hsla {
    match state {
        WaveState::Done => cx.theme().success,
        WaveState::Running => cx.theme().blue,
        WaveState::Failed => cx.theme().danger,
        WaveState::ToCome | WaveState::NotRun => idle(cx),
    }
}

/// The icon of a sync running, `size` pixels wide: `LoaderCircle` turning as the app's other
/// spinners do (gpui's animation; still when the system asks for less motion). Only drawn
/// while the sync runs, so it stops with it.
pub(super) fn turning(size: f32, color: Hsla) -> Spinner {
    Spinner::new().icon(Icon::new(Lucide::LoaderCircle)).with_size(Size::Size(px(size))).color(color)
}

/// The grey of a wave not reached.
pub(super) fn idle(cx: &App) -> Hsla {
    cx.theme().muted_foreground.opacity(0.5)
}

/// `wave 0` → `Wave 0`.
pub(super) fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_default(|f| f.to_uppercase().chain(c).collect())
}

/// The strip: per phase, its label (`Sync · wave 0 · 15 of 16`) over a square per wave.
pub(super) fn strip(w: &SyncWaves, cx: &App) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let groups = [Stage::PreSync, Stage::Sync, Stage::PostSync].into_iter().filter_map(|stage| {
        let waves: Vec<(usize, &Wave)> = w.of_stage(stage).collect();
        if waves.is_empty() {
            return None;
        }
        let label = h_flex().gap_1().text_sm().text_color(muted).whitespace_nowrap();
        let label = match (w.current(), w.place()) {
            (Some(c), Some((i, n))) if c.stage == stage && n > 1 => label
                .child(selectable(format!("{} ·", stage.title())))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(selectable(c.name.clone())),
                )
                .child(selectable(format!("· {i} of {n}"))),
            _ if stage == Stage::Sync => {
                label.child(selectable(format!("Sync · {}", crate::plural::count(waves.len(), "wave"))))
            }
            _ => label.child(selectable(stage.title())),
        };
        let squares = waves.iter().map(|(i, wave)| square(wave, w.current == Some(*i), cx));
        Some(
            v_flex()
                .gap_1()
                .min_w_0()
                .child(label)
                .child(h_flex().flex_wrap().gap(px(3.)).items_center().min_h(px(CURRENT + 6.)).children(squares)),
        )
    });
    h_flex().flex_wrap().items_end().gap_x_3().gap_y_1().children(groups)
}

/// A wave's square: filled when it ran, outlined when to come (dashed for the last sync's hooks),
/// greyed when not run; the current one larger, in a halo.
pub(super) fn square(wave: &Wave, current: bool, cx: &App) -> Div {
    let color = wave_color(wave.state, cx);
    let size = if current { CURRENT } else { SQUARE };
    let round = |d: Div| if wave.hooks_only() { d.rounded_full() } else { d.rounded(px(3.)) };
    let sq = round(div().flex_none().size(px(size)));
    let sq = match wave.state {
        WaveState::ToCome => sq.border_1().border_color(idle(cx)).when(wave.past_only(), Styled::border_dashed),
        WaveState::NotRun => sq.border_1().border_color(idle(cx)).bg(idle(cx).opacity(0.35)),
        _ => sq.bg(color),
    };
    if !current {
        return sq;
    }
    round(div().flex_none().p(px(3.)).mx(px(1.)).bg(color.opacity(0.28))).child(sq)
}

/// What the waves not reached hold, as said after where a sync is: `wave +10 (34 CronJobs) and
/// PostSync`, `the 7 waves after it (343 resources)`. None when every wave was reached.
pub(super) fn idle_text(w: &SyncWaves) -> Option<String> {
    let idle: Vec<&Wave> = w.idle().collect();
    if idle.is_empty() {
        return None;
    }
    if idle.len() > 3 {
        let resources: usize = idle.iter().map(|x| x.resources().count()).sum();
        return Some(format!("the {} waves after it ({})", idle.len(), crate::plural::count(resources, "resource")));
    }
    let said: Vec<String> = idle.iter().map(|x| describe(x)).collect();
    Some(join_and(&said))
}

/// A wave in a few words: `wave +10 (34 CronJobs)`, `PostSync`, `wave 0 (294 resources)`.
pub(super) fn describe(w: &Wave) -> String {
    let kinds = w.kinds();
    match kinds.as_slice() {
        [] => w.name.clone(),
        [(k, n)] => format!("{} ({})", w.name, kind_count(k, *n)),
        _ => format!("{} ({})", w.name, crate::plural::count(w.resources().count(), "resource")),
    }
}

/// `a`, `a and b`, `a, b and c`.
pub(super) fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What a wave waits for, or waited for when the sync stopped in it: what Argo CD's message
/// names when it is in the wave, else a broken workload of it, else the first not healthy.
pub(super) fn stuck(x: &Wave, p: Option<&SyncPhases>) -> Option<String> {
    let waiting: Vec<&Member> = x.members.iter().filter(|m| m.waiting()).collect();
    if let Some(w) = p.and_then(|p| p.waiting.as_ref())
        && x.members.iter().any(|m| m.res.kind == w.res.kind && m.res.name == w.res.name)
    {
        return Some(w.res.name.clone());
    }
    let broken = p
        .into_iter()
        .flat_map(|p| p.phases.iter())
        .filter(|ph| ph.name == PhaseName::Rollout)
        .flat_map(|ph| ph.workloads.iter())
        .filter(|wl| wl.tone == Tone::Bad);
    for wl in broken {
        if let Some(m) = waiting.iter().find(|m| m.res.same(&wl.res)) {
            return Some(m.res.name.clone());
        }
    }
    waiting.first().map(|m| m.res.name.clone())
}
