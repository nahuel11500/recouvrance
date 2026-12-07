//! The dashboard's Versions card: the product's images only, one chip per component with its
//! release version (red, with the newer one, when its registry has a newer release tag), then
//! one line, who released it and the previous release; and Roll back, to that previous release,
//! its dialog saying what changes (see `k8s::argo::release`).
//!
//! The previous release is the last deployment of the history whose product versions differ
//! from those running. A deployment's versions come from the images its sources pin, else from
//! the manifests Argo CD renders at its revision (read one deployment at a time, newest first,
//! until one differs). The registry is read for the environment types Settings → Argo CD says
//! (see `crate::registry`).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use jiff::Timestamp;

use super::{ArgoView, Dashboard, Key, frame_toned};
use crate::details::{ArgoAction, ArgoExtra};
use crate::k8s;
use crate::k8s::argo::dashboard::{Cards, split_image};
use crate::k8s::argo::diagnosis::span_text;
use crate::k8s::argo::release::{self, Change, Chip, Names, Pick, Release};
use crate::k8s::argo::{api, environments, short_revision, sync_diff};
use crate::registry::{self, Status};
use crate::ui::selectable::selectable;

/// Deployments looked through for the previous release, at most.
const LOOK_BACK: usize = 10;

/// What the Versions card reads besides the cards: the images of earlier deployments, and the
/// registries' tags.
#[derive(Default)]
pub(super) struct State {
    /// The images each deployment ran, rendered at its revision: by Application, deployment id
    /// and the Application's sources (their hash).
    images: HashMap<(Key, i64, u64), Result<Vec<String>, String>>,
    /// The deployment whose images are being read.
    reading: Option<(Key, i64, u64)>,
    load: crate::latest::Latest,
    /// A check of the registries runs.
    checking: bool,
    registry: crate::latest::Latest,
}

#[cfg(feature = "dev")]
impl State {
    /// An earlier deployment's images or the registries are being read.
    pub(super) fn busy(&self) -> bool {
        self.reading.is_some() || self.checking
    }
}

/// The previous release, as far as known.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Previous {
    /// The deployment of this id, at this index of those before the newest, and what it ran.
    Found { id: i64, at: usize, release: Release },
    /// Being found: the images of the deployment of this id are to be read.
    Reading(i64),
    /// It can't be told: why.
    Unknown(String),
    /// Every deployment in the history runs these versions.
    None,
}

/// What the Versions card says.
struct Model {
    chips: Vec<Chip>,
    current: Release,
    previous: Previous,
    /// The deployment that released what runs (its id).
    released: Option<i64>,
}

/// The images running: those of the workloads, else every image Argo CD lists.
fn running(c: &Cards) -> Vec<String> {
    match &c.workloads {
        Some((live, _)) if !live.is_empty() => live.clone(),
        _ => {
            c.versions
                .images
                .iter()
                .map(|i| {
                    if i.tag.starts_with('@') {
                        format!("{}{}", i.repo, i.tag)
                    } else {
                        format!("{}:{}", i.repo, i.tag)
                    }
                })
                .collect()
        }
    }
}

/// The image a chip's version was read from: (repository, tag), its own repository first.
fn deployed(chip: &Chip) -> Option<(String, String)> {
    let mut found: Vec<(String, String)> = chip
        .refs
        .iter()
        .map(|r| split_image(r))
        .filter(|(_, t)| release::version_of(t).text == chip.version.text)
        .collect();
    found.sort_by_key(|(r, _)| *r != chip.repo);
    found.into_iter().next()
}

impl ArgoView {
    /// The product's images as the page guesses them: those of its environment known as the
    /// product's (see `own_images`), only those named after its project or product when some
    /// are (a third-party image whose tags differ between environments isn't one).
    fn product_guess(&self, d: &Dashboard, c: &Cards) -> HashSet<String> {
        let product = d.title.split('-').next().unwrap_or_default().to_string();
        let mut project = String::new();
        let mut own = HashSet::new();
        if let Some(k) = d.current() {
            if let Some(a) = self.find(k) {
                project.clone_from(&a.app.project);
            }
            own = self.own_images(k);
        }
        if own.is_empty() {
            own = c.versions.images.iter().map(|i| i.repo.clone()).collect();
        }
        let named_after = |r: &String| {
            environments::named_after(r, &product) || (!project.is_empty() && environments::named_after(r, &project))
        };
        let named: HashSet<String> = own.iter().filter(|r| named_after(r)).cloned().collect();
        if named.is_empty() && d.current().is_some() { own } else { named }
    }

    /// The chips, the versions running, and the previous release as far as known.
    fn versions_model(&self, d: &Dashboard, c: &Cards) -> Model {
        let names = crate::settings::with(|s| Names::parse(&s.argocd_image_names));
        let guess = self.product_guess(d, c);
        let images = running(c);
        let chips = release::chips(&images, &names, |r| guess.contains(r));
        let current = release::release_in(&chips, &images);
        let entries = &c.history.entries;
        let newest = entries.last().map(|e| e.id);
        let all_before = &entries[..entries.len().saturating_sub(1)];
        let before = &all_before[all_before.len().saturating_sub(LOOK_BACK)..];
        let spec = c.history.spec.hash;
        let mut known: Vec<Option<Release>> = Vec::new();
        let mut failed: HashMap<usize, String> = HashMap::new();
        for (i, e) in before.iter().enumerate() {
            if let Some(r) = release::pinned_release(&chips, &release::pinned_images(&e.sources)) {
                known.push(Some(r));
                continue;
            }
            match d.current().and_then(|k| d.versions.images.get(&(k.clone(), e.id, spec))) {
                Some(Ok(images)) => known.push(Some(release::release_in(&chips, images))),
                Some(Err(why)) => {
                    failed.insert(i, why.clone());
                    known.push(None);
                }
                None => known.push(None),
            }
        }
        let previous = if chips.is_empty() {
            Previous::Unknown("no image of the product is known".into())
        } else {
            match release::previous_release(&current, &known) {
                Pick::Found(i) => {
                    Previous::Found { id: before[i].id, at: i, release: known[i].clone().unwrap_or_default() }
                }
                Pick::Needs(i) => match failed.remove(&i) {
                    Some(why) => Previous::Unknown(why),
                    None if d.example.is_some() => Previous::Unknown("a made-up example: nothing is rendered".into()),
                    None => Previous::Reading(before[i].id),
                },
                Pick::None => Previous::None,
            }
        };
        let released = match &previous {
            Previous::Found { at, .. } => before.get(at + 1).map(|e| e.id).or(newest),
            Previous::None => before.first().map(|e| e.id).or(newest),
            _ => newest,
        };
        Model { chips, current, previous, released }
    }

    /// After a read of the tab shown: read the images of the next deployment the previous
    /// release is looked for in, and check the registry of the chips not checked lately.
    pub(super) fn ask_versions(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.dashboard else { return };
        if d.example.is_some() {
            return;
        }
        let Some((k, Ok(cards))) = &d.cards else { return };
        if Some(k) != d.current() {
            return;
        }
        let (k, cards) = (k.clone(), cards.clone());
        let m = self.versions_model(d, &cards);
        let check = crate::settings::with(|s| release::checks_tags(&s.argocd_tag_check_types, &d.kind));
        let wanted: Vec<(String, String)> = if check && !d.versions.checking {
            m.chips
                .iter()
                .filter(|c| c.version.numeric())
                .filter_map(deployed)
                .filter(|(r, t)| registry::known(r, t).1)
                .collect()
        } else {
            Vec::new()
        };
        let spec = cards.history.spec;
        let read = match m.previous {
            Previous::Reading(id) if d.versions.reading != Some((k.clone(), id, spec.hash)) => {
                let entry = cards.history.entries.iter().find(|e| e.id == id).cloned();
                Some((id, entry))
            }
            _ => None,
        };
        let found = self.find(&k).map(|a| (a.server.clone(), a.app.namespace.clone(), a.app.name.clone()));
        let Some(d) = &mut self.dashboard else { return };
        if !wanted.is_empty() {
            d.versions.checking = true;
            d.versions.registry.spawn(cx, registry::check(wanted), |this: &mut Self, (), cx| {
                if let Some(d) = &mut this.dashboard {
                    d.versions.checking = false;
                }
                cx.notify();
            });
        }
        let Some((id, entry)) = read else { return };
        let key = (k, id, spec.hash);
        let fail = |why: String| -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>>>> {
            Box::pin(async move { Err(why) })
        };
        let work: Pin<Box<dyn Future<Output = Result<Vec<String>, String>>>> = match (entry, found) {
            (Some(e), Some((server, ns, name))) => match (sync_diff::plan(spec, &e, &e), e.revision.clone()) {
                (Ok(_), Some(revision)) => Box::pin(api::images_at(server, ns, name, spec.hash, revision)),
                (Err(why), _) => fail(why),
                (Ok(_), None) => fail(format!("#{id} has no revision recorded")),
            },
            _ => fail("This Application is no longer listed.".into()),
        };
        d.versions.reading = Some(key.clone());
        d.versions.load.spawn(cx, work, move |this: &mut Self, images, cx| {
            if let Some(d) = &mut this.dashboard {
                if d.versions.reading.as_ref() == Some(&key) {
                    d.versions.reading = None;
                }
                d.versions.images.insert(key, images);
            }
            cx.notify();
            this.ask_versions(cx);
        });
    }

    /// As in the mockup: the title, then a column per component of the product (its name, its
    /// version in big, what its registry says), a line (who released it, the previous
    /// release), and at the card's foot what reached the cluster: the commit Argo CD deployed
    /// last, its author and when, its sha. Each part across the card under a thin line. Roll
    /// back is the action bar's.
    pub(super) fn versions_card(&self, d: &Dashboard, c: &Cards, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let now = Timestamp::now();
        let ago = |t: Timestamp| format!("{} ago", span_text(now.as_second() - t.as_second()));
        let m = self.versions_model(d, c);
        let check = crate::settings::with(|s| release::checks_tags(&s.argocd_tag_check_types, &d.kind));
        let chips: Vec<Stateful<Div>> =
            m.chips.iter().enumerate().map(|(i, chip)| version_chip(i, chip, check, cx)).collect();
        let mut line = Vec::new();
        let dot = m.released.and_then(|id| c.history.dots.iter().find(|x| x.id == Some(id)));
        if let Some(dot) = dot {
            let mut released = String::from("Released");
            if let Some(t) = dot.at {
                released.push_str(&format!(" {}", ago(t)));
            }
            if let Some(by) = &dot.by {
                released.push_str(&format!(" by {by}"));
            }
            line.push(released);
        }
        match &m.previous {
            Previous::Found { release: before, .. } => {
                let text = release::previous_text(&release::changes(&m.chips, &m.current, before));
                if !text.is_empty() {
                    line.push(format!("previous: {text}"));
                }
            }
            Previous::Reading(_) => line.push("previous: reading…".into()),
            Previous::None if c.history.entries.len() > 1 => line.push("no previous release in the history".into()),
            _ => {}
        }
        let empty = if c.versions.images.is_empty() {
            "Argo CD lists no image."
        } else {
            "No image of the product is known: name them in Settings → Argo CD."
        };
        let part = || div().px_5().py_2p5().border_t_1().border_color(theme.border);
        // What reached the cluster: the commit of each source Argo CD deployed last.
        let in_cluster = c.deployed.iter().enumerate().map(|(i, (dep, commit))| {
            let commit = commit.as_ref().and_then(|r| r.as_ref().ok());
            let subject = commit.map_or_else(
                || "its revision".to_string(),
                |k| k.message.lines().next().unwrap_or_default().to_string(),
            );
            let mut said = Vec::new();
            // Its author's name, without the address git adds: `Dev User <dev@example.com>`.
            if let Some(author) = commit.and_then(|k| k.author.as_deref()) {
                let name = author.split('<').next().unwrap_or_default().trim();
                said.push(if name.is_empty() { author.to_string() } else { name.to_string() });
            }
            if let Some(t) = commit.and_then(|k| k.date) {
                said.push(ago(t));
            }
            let said = (!said.is_empty()).then(|| format!("· {}", said.join(" · ")));
            h_flex()
                .gap_2p5()
                .items_center()
                .px_5()
                .py_2p5()
                .border_t_1()
                .border_color(theme.border)
                .when(i == 0, Styled::mt_auto)
                .child(
                    div()
                        .flex_none()
                        .size(px(28.))
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(Lucide::GitMerge).size_4().text_color(muted)),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(div().flex_none().text_color(muted).child("In cluster:"))
                        .child(div().min_w_0().truncate().font_weight(FontWeight::BOLD).child(selectable(subject)))
                        .children(said.map(|s| div().flex_none().text_color(muted).child(selectable(s)))),
                )
                .child(
                    div()
                        .flex_none()
                        .px_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .text_sm()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(muted)
                        .child(selectable(short_revision(&dep.revision))),
                )
        });
        frame_toned(None, cx)
            .p_0()
            .gap_0()
            .child(
                div()
                    .px_5()
                    .pt_3()
                    .pb_2()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child("VERSIONS"),
            )
            .when(m.chips.is_empty(), |v| v.child(part().text_sm().text_color(muted).child(empty)))
            .when(!chips.is_empty(), |v| {
                v.child(h_flex().items_stretch().border_t_1().border_color(theme.border).children(chips))
            })
            .when(!line.is_empty(), |v| {
                v.child(part().text_color(muted).text_size(px(15.)).child(selectable(line.join(" · "))))
            })
            .children(in_cluster)
    }

    /// Where Roll back… goes: the previous release, or why there is none to go to (auto-sync
    /// on, no deployment before, still being found). When the previous release can't be told,
    /// the deployment before the newest. With its button's label.
    pub(super) fn rollback_choice(&self, d: &Dashboard, c: &Cards) -> (Option<i64>, Option<String>, String) {
        let m = self.versions_model(d, c);
        let fallback = c.versions.rollback_to;
        let (target, why): (Option<i64>, Option<String>) = if c.versions.auto_sync {
            (None, Some("Auto-sync is on: Argo CD allows no rollback.".into()))
        } else if c.history.entries.len() < 2 {
            (None, Some("No previous release: the history has no deployment before this one.".into()))
        } else {
            match &m.previous {
                Previous::Found { id, .. } => (Some(*id), None),
                Previous::Reading(_) => {
                    (None, Some("Finding the previous release: the versions of earlier deployments are read.".into()))
                }
                Previous::None => (
                    None,
                    Some(format!(
                        "No previous release: the last {} ran these versions.",
                        crate::plural::count(c.history.entries.len().min(LOOK_BACK + 1), "deployment")
                    )),
                ),
                Previous::Unknown(_) => (fallback, None),
            }
        };
        let label = match (&m.previous, target) {
            (Previous::Found { .. }, Some(_)) => "Roll back to the previous release…".to_string(),
            (_, Some(id)) => format!("Roll back to #{id}…"),
            _ => "Roll back to the previous release…".to_string(),
        };
        (target, why, label)
    }

    /// Confirm, then roll the tab shown back to the deployment `id`: its dialog says which
    /// deployment, what changes (each chip's version now and after), and what to know first.
    pub(super) fn confirm_rollback(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_rollback_with(id, false, window, cx);
    }

    /// The versions the deployment `id` ran, when they are known (pinned in its sources, or
    /// its images read).
    fn release_of(&self, d: &Dashboard, c: &Cards, m: &Model, id: i64) -> Option<Release> {
        let e = c.history.entries.iter().find(|e| e.id == id)?;
        if let Some(r) = release::pinned_release(&m.chips, &release::pinned_images(&e.sources)) {
            return Some(r);
        }
        match d.versions.images.get(&(d.current()?.clone(), id, c.history.spec.hash)) {
            Some(Ok(images)) => Some(release::release_in(&m.chips, images)),
            _ => None,
        }
    }

    /// [`Self::confirm_rollback`], its list of other deployments unfolded when `picking`.
    fn confirm_rollback_with(&mut self, id: i64, picking: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &self.dashboard else { return };
        let Some(Ok(c)) = d.shown() else { return };
        let Some(k) = d.current().cloned() else { return };
        let Some(a) = self.find(&k).cloned() else { return };
        let m = self.versions_model(d, &c);
        let after = match &m.previous {
            Previous::Found { id: found, release, .. } if *found == id => Ok(release.clone()),
            _ => match self.release_of(d, &c, &m, id) {
                Some(r) => Ok(r),
                None => match &m.previous {
                    Previous::Unknown(why) => Err(format!("The versions it ran can't be told: {why}.")),
                    _ => Err("The versions it ran aren't known yet.".to_string()),
                },
            },
        };
        // Every deployment Argo CD keeps, newest first, to pick another: its number, when, who,
        // its revision, the versions it ran against those running, and how long it ran.
        let previous_id = match &m.previous {
            Previous::Found { id, .. } => Some(*id),
            _ => None,
        };
        let now = Timestamp::now();
        let dots: Vec<_> = c.history.dots.iter().filter(|x| x.ok && x.id.is_some()).collect();
        let newest = dots.last().and_then(|x| x.id);
        let picks: Vec<PickRow> = dots
            .iter()
            .enumerate()
            .rev()
            .map(|(i, x)| {
                let pid = x.id.unwrap_or_default();
                let live = match dots.get(i + 1).and_then(|n| n.at).or(Some(now)) {
                    Some(end) => x.at.map(|t| span_text(end.as_second() - t.as_second())),
                    None => None,
                };
                let versions = self.release_of(d, &c, &m, pid).map(|r| {
                    release::changes(&m.chips, &m.current, &r)
                        .into_iter()
                        .map(|ch| (ch.name.clone(), ch.after.clone().unwrap_or_default(), ch.changed()))
                        .collect()
                });
                PickRow {
                    id: pid,
                    when: x.at.map_or_default(|t| format!("{} ago", span_text(now.as_second() - t.as_second()))),
                    by: x.by.clone().unwrap_or_default(),
                    sha: short_revision(&x.revision),
                    previous: Some(pid) == previous_id,
                    running: Some(pid) == newest,
                    live,
                    versions,
                }
            })
            .collect();
        // What git asks for, of what the rollback changes: what the next sync deploys again.
        let git = c.workloads.as_ref().map(|(_, target)| release::release_in(&m.chips, target));
        let git_text = match (&after, &git) {
            (Ok(back), Some(git)) => {
                let text = release::changes(&m.chips, back, git)
                    .iter()
                    .filter(|ch| ch.changed())
                    .map(|ch| format!("{} {}", ch.name, ch.after.clone().unwrap_or_else(|| "none".into())))
                    .collect::<Vec<_>>()
                    .join(", ");
                (!text.is_empty()).then_some(text)
            }
            _ => None,
        };
        let changes = after.map(|r| release::changes(&m.chips, &m.current, &r));
        // The hooks the last sync ran: none of them runs on a rollback.
        let hooks: Vec<String> = c
            .sync_phases
            .iter()
            .flat_map(|s| s.phases.iter())
            .flat_map(|p| p.hooks.iter().map(|h| h.res.name.clone()))
            .collect();
        let dot = c.history.dots.iter().find(|x| x.id == Some(id));
        let mut intro = format!("Argo CD deploys #{id} of {} again", a.app.name);
        let mut said = Vec::new();
        if let Some(dot) = dot {
            if !dot.revision.is_empty() {
                said.push(format!("git {}", short_revision(&dot.revision)));
            }
            if let Some(t) = dot.at {
                said.push(format!("deployed {} ago", k8s::age(t)));
            }
            if let Some(by) = &dot.by {
                said.push(format!("by {by}"));
            }
        }
        if !said.is_empty() {
            intro.push_str(&format!(" ({})", said.join(", ")));
        }
        intro.push_str(
            ", from its git revision, without hooks and without pruning. It becomes a new entry of the history.",
        );
        let title = format!("Roll back {}", d.title);
        let typed = environments::is_production(&d.kind).then(|| d.title.clone());
        let info = RollbackInfo { app: a.app.name.clone(), git: git_text, hooks };
        let picker = Picker {
            target: id,
            rows: picks,
            open: Rc::new(std::cell::Cell::new(picking)),
            view: cx.entity().downgrade(),
        };
        let body: Rc<dyn Fn(&App) -> AnyElement> = Rc::new(move |cx: &App| {
            v_flex().gap_1().child(picker.render(cx)).child(rollback_body(&changes, &info, cx)).into_any_element()
        });
        let extra = ArgoExtra {
            title: Some(title),
            note: Some(intro),
            body: Some(body),
            typed,
            ok: Some(format!("Roll back to #{id}")),
            ..ArgoExtra::default()
        };
        crate::details::confirm_api_action_with(
            &a.server,
            &a.app.namespace,
            &a.app.name,
            ArgoAction::Rollback(Some(id)),
            extra,
            window,
            cx,
        );
    }

    /// What the last sync deployed, for the Sync dialog: each version it changed (none: config
    /// only), or None when it can't be told yet. While a sync runs, or after one failed, what
    /// git asks for against what runs.
    pub(super) fn last_sync_versions(&self, running_or_failed: bool) -> Option<Vec<Change>> {
        if running_or_failed {
            return Some(self.sync_versions().into_iter().filter(Change::changed).collect());
        }
        let d = self.dashboard.as_ref()?;
        let Some(Ok(c)) = d.shown() else { return None };
        let m = self.versions_model(d, &c);
        let newest = c.history.entries.last().map(|e| e.id);
        match &m.previous {
            // The newest deployment released what runs: it changed these versions.
            Previous::Found { release: before, .. } if m.released == newest => {
                Some(release::changes(&m.chips, before, &m.current).into_iter().filter(Change::changed).collect())
            }
            Previous::Found { .. } | Previous::None => Some(Vec::new()),
            Previous::Reading(_) | Previous::Unknown(_) => None,
        }
    }

    /// Each chip's version running and after a sync of the tab shown (what git renders): what
    /// the Sync confirmation shows. Empty when the managed resources weren't read.
    pub(super) fn sync_versions(&self) -> Vec<Change> {
        let Some(d) = &self.dashboard else { return Vec::new() };
        let Some(Ok(c)) = d.shown() else { return Vec::new() };
        let Some((_, target)) = &c.workloads else { return Vec::new() };
        let m = self.versions_model(d, &c);
        let after = release::release_in(&m.chips, target);
        release::changes(&m.chips, &m.current, &after)
    }
}

/// A component's column, as in the mockup: its name in small capitals, its release version in
/// big, then what its registry says (`● Latest`, or `● Behind` and the newer version, when it
/// was published), said on the card rather than on hover. A click copies the image references.
fn version_chip(i: usize, chip: &Chip, check: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let read = deployed(chip).filter(|_| check && chip.version.numeric()).map(|(r, t)| registry::known(&r, &t).0);
    let now = Timestamp::now();
    // The level (a dot and a word in its color), and the words under it.
    let (level, sub): (Option<(&str, Hsla)>, Option<AnyElement>) = match &read {
        Some(Some(c)) => match &c.status {
            Status::Newer { version, published, .. } => {
                let when = published
                    .map_or_default(|t| format!(", published {} ago", span_text(now.as_second() - t.as_second())));
                (
                    Some(("Behind", theme.danger)),
                    Some(
                        h_flex()
                            .child(
                                div().font_weight(FontWeight::SEMIBOLD).text_color(theme.danger).child(version.clone()),
                            )
                            .child(format!(" exists{when}"))
                            .into_any_element(),
                    ),
                )
            }
            Status::Latest => {
                (Some(("Latest", theme.success)), Some(format!("newest tag in {}", c.from).into_any_element()))
            }
            // Why it wasn't checked, said: what to fix is on the user's side.
            Status::NoCredentials(host) => (
                None,
                Some(
                    format!(
                        "newer tags not checked: no Docker login for {host}, and no GitLab project for it with glab's"
                    )
                    .into_any_element(),
                ),
            ),
            Status::Failed(why) => (None, Some(format!("newer tags not checked: {why}").into_any_element())),
            Status::NotAVersion => (None, None),
        },
        Some(None) => (None, Some("checking the registry…".into_any_element())),
        None => (None, None),
    };
    let copied = chip.refs.join("\n");
    div()
        .id(("argo-dash-version", i))
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(120.))
        .gap(px(3.))
        .px_5()
        .py_2p5()
        .when(i > 0, |d| d.border_l_1().border_color(theme.border))
        .cursor_pointer()
        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(chip.name.to_uppercase()))
        .child(
            div()
                .text_xl()
                .font_family(theme.mono_font_family.clone())
                .font_weight(FontWeight::BOLD)
                .child(chip.version.text.clone()),
        )
        .children(level.map(|(word, color)| {
            h_flex()
                .gap_1p5()
                .items_center()
                .text_size(px(15.))
                .font_weight(FontWeight::BOLD)
                .text_color(color)
                .child(div().size(px(8.)).rounded_full().bg(color))
                .child(word)
        }))
        .children(sub.map(|s| div().text_sm().text_color(muted).line_clamp(3).child(s)))
        .when(chip.several, |d| d.child(div().text_sm().text_color(muted).child("runs at several versions")))
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone())))
}

/// A section's heading in a dialog.
fn heading(text: &str, cx: &App) -> Div {
    div()
        .pt_2()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text.to_uppercase())
}

/// Each chip's version before → after; those unchanged said so.
pub(in crate::ui::argo) fn changes_table(changes: &[Change], cx: &App) -> Div {
    let theme = cx.theme();
    let mono = theme.mono_font_family.clone();
    v_flex().gap_0p5().text_sm().children(changes.iter().map(|ch| {
        let side = |v: &Option<String>| v.clone().unwrap_or_else(|| "none".into());
        let row = h_flex()
            .gap_2()
            .min_w_0()
            .child(div().w(px(130.)).flex_none().truncate().font_weight(FontWeight::MEDIUM).child(ch.name.clone()));
        if ch.changed() {
            row.child(div().font_family(mono.clone()).text_color(theme.muted_foreground).child(side(&ch.before)))
                .child(div().text_color(theme.muted_foreground).child("→"))
                .child(
                    div()
                        .font_family(mono.clone())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.warning)
                        .child(side(&ch.after)),
                )
        } else {
            row.child(div().font_family(mono.clone()).child(side(&ch.before)))
                .child(div().text_xs().text_color(theme.muted_foreground).child("unchanged"))
        }
    }))
}

/// A deployment the rollback can go back to, as its list shows it.
struct PickRow {
    id: i64,
    when: String,
    by: String,
    sha: String,
    /// The previous release (the default target).
    previous: bool,
    /// The deployment running now (not a target).
    running: bool,
    /// How long it ran (till the next one).
    live: Option<String>,
    /// The versions it ran, each with whether it differs from what runs; None when unknown.
    versions: Option<Vec<(String, String, bool)>>,
}

/// `Back to`: the deployment the rollback goes to, and `Other deployments` to pick another
/// among all those Argo CD keeps (the dialog opens again on the one picked).
struct Picker {
    target: i64,
    rows: Vec<PickRow>,
    open: Rc<std::cell::Cell<bool>>,
    view: WeakEntity<ArgoView>,
}

impl Picker {
    fn render(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let tag = |text: &str, color: Hsla| {
            div()
                .text_xs()
                .px_1p5()
                .rounded_sm()
                .border_1()
                .border_color(color)
                .text_color(color)
                .child(text.to_string())
        };
        let open = self.open.get();
        let Some(t) = self.rows.iter().find(|r| r.id == self.target) else { return div().into_any_element() };
        let flag = self.open.clone();
        let head = h_flex()
            .id("argo-rollback-pick")
            .gap_2()
            .items_center()
            .flex_wrap()
            .px_2()
            .py_1p5()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .cursor_pointer()
            .text_sm()
            .child(div().font_weight(FontWeight::BOLD).child(format!("#{}", t.id)))
            .child(format!("{} · {}", t.when, t.by))
            .child(
                div()
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(muted)
                    .child(format!("git {}", t.sha)),
            )
            .when(t.previous, |h| h.child(tag("previous release", theme.blue)))
            .child(div().flex_1())
            .child(
                h_flex()
                    .gap_1()
                    .text_xs()
                    .text_color(muted)
                    .child(Icon::new(if open { Lucide::ChevronDown } else { Lucide::ChevronRight }).size_3p5())
                    .child(if open { "Hide" } else { "Other deployments" }),
            )
            .on_click(move |_, window, _| {
                flag.set(!flag.get());
                window.refresh();
            });
        let rows = open.then(|| {
            v_flex()
                .gap_0p5()
                .children(self.rows.iter().map(|r| {
                    let versions = r.versions.as_ref().map(|v| {
                        h_flex().gap_1().flex_wrap().text_xs().children(v.iter().map(|(name, version, differs)| {
                            div()
                                .when(*differs, |d| d.font_weight(FontWeight::BOLD))
                                .when(!*differs, |d| d.text_color(muted))
                                .child(format!("{name} {version}"))
                        }))
                    });
                    let (id, view) = (r.id, self.view.clone());
                    h_flex()
                        .id(("argo-rollback-row", r.id.unsigned_abs() as usize))
                        .gap_2()
                        .items_center()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .when(r.id == self.target, |h| h.bg(theme.blue.opacity(0.08)))
                        .text_sm()
                        .child(div().w(px(18.)).flex_none().children((!r.running).then(|| {
                            Radio::new(("argo-rollback-radio", r.id.unsigned_abs() as usize))
                                .checked(r.id == self.target)
                        })))
                        .child(div().w(px(48.)).flex_none().font_weight(FontWeight::BOLD).child(format!("#{}", r.id)))
                        .child(div().w(px(170.)).flex_none().truncate().child(format!("{} · {}", r.when, r.by)))
                        .child(
                            div()
                                .w(px(70.))
                                .flex_none()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(muted)
                                .child(r.sha.clone()),
                        )
                        .child(div().w(px(110.)).flex_none().children(if r.running {
                            Some(tag("running now", theme.success))
                        } else if r.previous {
                            Some(tag("previous release", theme.blue))
                        } else {
                            None
                        }))
                        .child(div().flex_1().min_w_0().children(versions))
                        .children(
                            r.live
                                .clone()
                                .filter(|_| !r.running)
                                .map(|l| div().flex_none().text_xs().text_color(muted).child(format!("live {l}"))),
                        )
                        .when(!r.running && r.id != self.target, |h| {
                            h.cursor_pointer().on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let _ = view.update(cx, |this, cx| this.confirm_rollback_with(id, true, window, cx));
                            })
                        })
                }))
                .child(
                    div()
                        .pl_6()
                        .pt_1()
                        .text_xs()
                        .text_color(muted)
                        .child("Argo CD keeps the last 10 deployments; older ones can't be rolled back to."),
                )
        });
        v_flex().gap_1().child(heading("Back to", cx)).child(head).children(rows).into_any_element()
    }
}

/// What the rollback dialog says besides the versions: the Application, what git asks for of
/// what it changes (the next sync deploys it again), and the hooks the last sync ran.
struct RollbackInfo {
    app: String,
    git: Option<String>,
    hooks: Vec<String>,
}

/// What the rollback dialog shows under its note: what it deploys, what follows (`OutOfSync`
/// with git, auto-sync off), what it doesn't undo (hooks, deletions, data), and how to go forward
/// again. A point's mark says its weight: a warning, or a plain fact.
fn rollback_body(changes: &Result<Vec<Change>, String>, info: &RollbackInfo, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let what = match changes {
        Ok(c) if !c.is_empty() => changes_table(c, cx),
        Ok(_) => div().text_sm().text_color(muted).child("No image of the product is known."),
        Err(why) => div().text_sm().text_color(theme.warning).child(why.clone()),
    };
    let git = info.git.clone().unwrap_or_else(|| "its own versions".into());
    let point = |warn: bool, bold: String, rest: String| {
        h_flex()
            .gap_1p5()
            .items_start()
            .text_sm()
            .child(div().flex_none().text_color(if warn { theme.warning } else { muted }).child(if warn {
                "⚠"
            } else {
                "–"
            }))
            .child(
                h_flex()
                    .min_w_0()
                    .flex_wrap()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(bold))
                    .child(div().child(rest)),
            )
    };
    let hooks = if info.hooks.is_empty() {
        "no hook runs: a database migration of the newer version stays, check the older version works with it."
            .to_string()
    } else {
        format!(
            "{} don't run: a database migration of the newer version stays, check the older version works with it.",
            info.hooks.join(", ")
        )
    };
    v_flex()
        .gap_1()
        .child(heading("Deploys", cx))
        .child(what)
        .child(heading("After the rollback", cx))
        .child(point(
            true,
            "OutOfSync with git.".into(),
            format!(
                "Git still asks for {git}: the next Sync deploys it again. To keep this version, revert the change in \
                 git."
            ),
        ))
        .child(point(
            false,
            "Auto-sync stays off".into(),
            format!("on {}: nothing redeploys git on its own (Argo CD refuses a rollback while it is on).", info.app),
        ))
        .child(heading("Not undone", cx))
        .child(point(false, "No hook runs:".into(), hooks))
        .child(point(false, "Nothing is deleted:".into(), "what the newer version added stays (no Prune).".into()))
        .child(point(false, "Volumes, databases and secrets".into(), "stay as they are now.".into()))
        .child(
            div()
                .pt_2()
                .text_sm()
                .text_color(muted)
                .child(format!("To go forward again: a Sync deploys git's version ({git}).")),
        )
        .into_any_element()
}
