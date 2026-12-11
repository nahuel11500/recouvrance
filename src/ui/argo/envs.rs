//! The environments of the Argo CD page's list, worked out once per read of the feeds (off the
//! UI thread): each one's state, images, last sync and destination, the filter that keeps
//! them, and the lines of the list (project, type, environment, its Applications).

use std::collections::{HashMap, HashSet};

use crate::k8s::argo::environments::{self, EnvImage, EnvTypes};
use crate::k8s::argo::{self, FleetApp, Summary};
use crate::status::Tone;

/// Images shown on a row, at most; the others are counted, all named on hover.
pub const IMAGES_SHOWN: usize = 3;

/// What an environment's Applications are, at worst.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub out_of_sync: bool,
    /// Degraded (or Missing with auto-sync on).
    pub degraded: bool,
    /// Its last sync failed.
    pub failed: bool,
    /// An operation runs.
    pub running: bool,
    /// What makes it need a look (`argo::Look`, the rule every count of the page shares).
    pub look: argo::Look,
    /// An object below its Applications is in trouble, which Argo CD's health leaves out (a
    /// Job a CronJob made): known once its dashboard has read the resource tree.
    pub tree_degraded: bool,
}

impl State {
    pub fn of<'a>(apps: impl Iterator<Item = &'a Summary>) -> Self {
        let mut s = Self::default();
        for a in apps {
            s.out_of_sync |= a.sync == "OutOfSync";
            s.degraded |= argo::listed_health_tone(&a.health, a.automated) == Tone::Bad;
            s.failed |= argo::sync_failed(a);
            s.running |= a.in_progress
                || a.operation.as_ref().is_some_and(|(phase, _, _)| argo::operation_tone(phase) == Tone::Busy);
            s.look = s.look.add(argo::Look::of(a));
        }
        s
    }

    /// Worth a look at `now` (`argo::Look`): out of sync with auto-sync off is not. An
    /// object in trouble below its Applications is.
    pub fn needs_look(self, now: jiff::Timestamp) -> bool {
        self.look.needs_a_look(now) || self.tree_degraded
    }

    /// Degraded, as Argo CD says or as its resource tree does.
    pub fn any_degraded(self) -> bool {
        self.degraded || self.tree_degraded
    }
}

/// One Application of an environment as its verdict (`Verdict`) counts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberVerdict {
    /// Its color in a list of them (`argo::attention`), red when an object below it is in
    /// trouble.
    pub tone: Tone,
    pub look: argo::Look,
    /// An object below it is in trouble (its resource tree, as its dashboard read it).
    pub tree_bad: bool,
}

impl MemberVerdict {
    pub fn of(app: &Summary, tree_bad: bool) -> Self {
        Self { tone: if tree_bad { Tone::Bad } else { argo::attention(app) }, look: argo::Look::of(app), tree_bad }
    }

    /// Why it makes its environment need a look at `now`, worst first: empty when it doesn't.
    pub fn why(&self, now: jiff::Timestamp) -> Vec<(String, Tone)> {
        let mut out = self.look.why(now);
        if self.tree_bad {
            let at = out.iter().take_while(|(_, t)| *t == Tone::Bad).count();
            out.insert(at, ("Resources in trouble".to_string(), Tone::Bad));
        }
        out
    }
}

/// What an environment comes to, worst over all its Applications: their sync, health and last
/// operation (`argo::attention`, `argo::Look`), and the objects below them in trouble that
/// their dashboards read. The one verdict of its row on the list, *Needs a look*, and its page
/// (the Sync card and the Problems line), so the page never says good when the row doesn't.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub state: State,
    /// Red when one of them is, amber when one is on its way, green when all are (`group_tone`).
    pub tone: Tone,
    /// Each Application's, in the order given.
    pub members: Vec<MemberVerdict>,
}

impl Verdict {
    /// The verdict of an environment's Applications, each with whether an object below it is
    /// in trouble.
    pub fn of<'a>(members: impl IntoIterator<Item = (&'a Summary, bool)>) -> Self {
        let members: Vec<(&Summary, bool)> = members.into_iter().collect();
        let mut state = State::of(members.iter().map(|(a, _)| *a));
        state.tree_degraded = members.iter().any(|(_, bad)| *bad);
        let members: Vec<MemberVerdict> = members.iter().map(|(a, bad)| MemberVerdict::of(a, *bad)).collect();
        let tone = group_tone(members.iter().map(|m| m.tone));
        Self { state, tone, members }
    }

    /// The Applications that make it need a look at `now`, by position in the order given, the
    /// red ones first: none exactly when it doesn't.
    pub fn culprits(&self, now: jiff::Timestamp) -> Vec<usize> {
        let mut out: Vec<usize> = (0..self.members.len()).filter(|&i| !self.members[i].why(now).is_empty()).collect();
        out.sort_by_key(|&i| self.members[i].tone != Tone::Bad);
        out
    }
}

/// One environment of the list.
#[derive(Clone, Debug)]
pub struct Env {
    /// Its Applications (indexes in the fleet) in tree order, the root first, each with its
    /// depth under the root.
    pub members: Vec<(usize, usize)>,
    pub name: String,
    /// Its workload's project (`main`'s): the roots often sit in a project of their own.
    pub project: String,
    /// Every project of its Applications, its own first: the project filter keeps it for any.
    pub projects: Vec<String>,
    /// Its type, an index of the types (`EnvTypes`).
    pub kind: usize,
    /// Its verdict's color and state (`Verdict`).
    pub tone: Tone,
    pub state: State,
    /// Its product's images all carry a version tag.
    pub on_tag: bool,
    /// Its images, the product's first (see `environments::differing`).
    pub images: Vec<(bool, EnvImage)>,
    /// When its last operation ended.
    pub last_sync: Option<jiff::Timestamp>,
    /// Where its workload deploys (`workload_destination`): Argo CD's name of the cluster, and
    /// the namespace; the other clusters its workload deploys to, by name.
    pub cluster: String,
    pub namespace: String,
    pub more_clusters: Vec<String>,
    /// Its workload's destination as the Application writes it (a server URL or a name), and
    /// the context shown for it, if one reaches it: what the destination's tooltip says.
    pub dest_written: String,
    pub on: Option<String>,
    /// The Application of it that runs the most images (its workload), else its root.
    pub main: usize,
    /// What the search looks in, in lowercase: its Applications' names, namespaces, clusters,
    /// project, server and image tags.
    pub search: String,
}

impl Env {
    pub fn root(&self) -> usize {
        self.members[0].0
    }

    /// Its color, an object in trouble below its Applications counted.
    pub fn tone(&self) -> Tone {
        if self.state.tree_degraded { Tone::Bad } else { self.tone }
    }

    /// Take its verdict (`Verdict`) over `apps`, an object below each of them in trouble or
    /// not (`tree_bad`).
    pub fn judge(&mut self, apps: &[FleetApp], tree_bad: impl Fn(&FleetApp) -> bool) {
        let v = Verdict::of(self.members.iter().map(|(i, _)| (&apps[*i].app, tree_bad(&apps[*i]))));
        (self.tone, self.state) = (v.tone, v.state);
    }
}

/// The Application of an environment's members that runs the most images (its workload),
/// else its root.
fn main_of(apps: &[FleetApp], members: &[(usize, usize)]) -> usize {
    members
        .iter()
        .map(|(i, _)| *i)
        .max_by_key(|&i| (apps[i].app.images.len(), std::cmp::Reverse(i)))
        .filter(|&i| !apps[i].app.images.is_empty())
        .unwrap_or(members[0].0)
}

/// The color of a group: red when one of them is, amber when one is on its way, green when
/// all are.
pub fn group_tone(tones: impl Iterator<Item = Tone>) -> Tone {
    let tones: Vec<Tone> = tones.collect();
    if tones.contains(&Tone::Bad) {
        Tone::Bad
    } else if tones.contains(&Tone::Busy) {
        Tone::Busy
    } else if !tones.is_empty() && tones.iter().all(|t| *t == Tone::Good) {
        Tone::Good
    } else {
        Tone::Done
    }
}

/// A tag as shown: each commit sha in it cut to 7 characters (the shared
/// `argo::short_revision`), so `main-77b324b4…` reads `main-77b324b`.
pub fn short_tag(tag: &str) -> String {
    argo::short_revision(tag)
}

/// The product's images named in the list's tooltip, at most; the others counted.
const TIP_IMAGES: usize = 12;
/// Third-party images named in it, at most.
const TIP_OTHERS: usize = 6;

/// A tag as the tooltip says it: short, and a digest (no tag) as such, not its hex.
fn tip_tag(tag: &str) -> String {
    if tag.starts_with('@') { "by digest".to_string() } else { short_tag(tag) }
}

/// What the images cell's tooltip says (`images`: the environment's, the product's first): the
/// product's, each by its component with its short tags; then the third-party ones, counted
/// and named without their tags. No registry, no digest. Nothing known as the product's: the
/// first few images, as the product's.
pub fn image_tip(images: &[(bool, EnvImage)]) -> String {
    let own = images.iter().filter(|(own, _)| *own).count();
    let (mine, others): (Vec<&EnvImage>, Vec<&EnvImage>) = if own > 0 {
        (
            images.iter().filter(|(o, _)| *o).map(|(_, i)| i).collect(),
            images.iter().filter(|(o, _)| !o).map(|(_, i)| i).collect(),
        )
    } else {
        let n = images.len().min(TIP_IMAGES);
        (images[..n].iter().map(|(_, i)| i).collect(), images[n..].iter().map(|(_, i)| i).collect())
    };
    let mut lines: Vec<String> = mine
        .iter()
        .take(TIP_IMAGES)
        .map(|i| {
            let mut tags: Vec<String> = i.tags.iter().map(|t| tip_tag(t)).collect();
            tags.dedup();
            format!("{}: {}", i.component, tags.join(", "))
        })
        .collect();
    // Past the few named, the product's left are counted with the others.
    let left = mine.len().saturating_sub(TIP_IMAGES);
    if left > 0 {
        lines.push(format!("+{left} more"));
    }
    if !others.is_empty() {
        let mut names: Vec<&str> = others.iter().map(|i| i.component.as_str()).collect();
        names.dedup();
        let mut named = names.iter().take(TIP_OTHERS).copied().collect::<Vec<_>>().join(", ");
        if names.len() > TIP_OTHERS {
            named.push_str(", …");
        }
        lines.push(format!("+{} ({named})", crate::plural::count(others.len(), "other image")));
    }
    lines.join("\n")
}

/// The environments of `apps`, from the parents found (`parents`) and a tree order of them
/// (`order`), typed by `types`.
pub fn environments(
    apps: &[FleetApp],
    parents: &[Option<usize>],
    order: &[(usize, usize)],
    types: &EnvTypes,
) -> Vec<Env> {
    let roots = environments::roots(parents);
    let groups = environments::group(&roots, order);
    let images: Vec<Vec<EnvImage>> = groups
        .iter()
        .map(|m| environments::images(m.iter().flat_map(|(i, _)| apps[*i].app.images.iter().map(String::as_str))))
        .collect();
    // Each one's workload: its project is the environment's (an app of apps often sits in a
    // project of its own, `shop-platform` over `shop`).
    let mains: Vec<usize> = groups.iter().map(|m| main_of(apps, m)).collect();
    // The product's images: those whose tags differ between the project's environments, and
    // those named after the project; then every one of the registry folder most of them sit in,
    // and none outside it (`product_folder`).
    let mut by_project: HashMap<&str, Vec<usize>> = HashMap::new();
    for (e, &main) in mains.iter().enumerate() {
        by_project.entry(apps[main].app.project.as_str()).or_default().push(e);
    }
    let mut product: Vec<HashSet<String>> = vec![HashSet::new(); groups.len()];
    for (project, envs) in &by_project {
        let all: Vec<&[EnvImage]> = envs.iter().map(|&e| images[e].as_slice()).collect();
        let named = |r: &str| environments::named_after(r, project);
        let mut own = environments::differing(&all);
        own.extend(all.iter().flat_map(|i| i.iter()).filter(|i| named(&i.repo)).map(|i| i.repo.clone()));
        let own = environments::product_folder(&own, named, all.iter().flat_map(|i| i.iter()).map(|i| i.repo.as_str()));
        for &e in envs {
            product[e].clone_from(&own);
        }
    }
    groups
        .into_iter()
        .zip(images)
        .zip(product)
        .zip(mains)
        .map(|(((members, images), product), main)| {
            let root = &apps[members[0].0];
            let summaries = || members.iter().map(|(i, _)| &apps[*i].app);
            let on_tag = environments::on_tag(&images, &product);
            let project = apps[main].app.project.clone();
            let mut projects = vec![project.clone()];
            for a in summaries() {
                if !projects.contains(&a.project) {
                    projects.push(a.project.clone());
                }
            }
            let (dest, more_clusters) = workload_destination(
                &members,
                |i| apps[i].parent,
                |i| apps[i].app.images.len(),
                |i| apps[i].cluster.as_str(),
            );
            let last_sync =
                summaries().filter_map(|a| a.operation.as_ref()?.2.as_deref()?.parse::<jiff::Timestamp>().ok()).max();
            let images: Vec<(bool, EnvImage)> =
                environments::product_first(&images, &product, |r| environments::named_after(r, &project))
                    .into_iter()
                    .map(|(own, i)| (own, i.clone()))
                    .collect();
            let mut search: Vec<String> = Vec::new();
            for (i, _) in &members {
                let a = &apps[*i];
                search.extend([a.app.name.clone(), a.app.dest_namespace.clone(), a.cluster.clone()]);
                search.extend(a.on.clone());
            }
            search.extend([root.app.project.clone(), root.server.name()]);
            for (_, i) in &images {
                search.push(i.component.clone());
                for t in &i.tags {
                    search.extend([t.clone(), short_tag(t)]);
                }
            }
            let verdict = Verdict::of(summaries().map(|a| (a, false)));
            Env {
                name: root.app.name.clone(),
                project,
                projects,
                kind: types.of(&root.app.name, on_tag),
                tone: verdict.tone,
                state: verdict.state,
                on_tag,
                images,
                last_sync,
                cluster: apps[dest].cluster.clone(),
                namespace: apps[dest].app.dest_namespace.clone(),
                more_clusters,
                dest_written: written(&apps[dest].app),
                on: apps[dest].on.clone(),
                main,
                search: search.join(" ").to_lowercase(),
                members,
            }
        })
        .collect()
}

/// Where an environment's workload runs: its Applications that made none of the others (an
/// app of apps holds only Applications, and deploys them to Argo CD's own cluster), the one
/// with the most images first, then the one on the cluster most of them deploy to, then the
/// first in tree order. Gives that one (an index in the fleet) and the other clusters, by Argo
/// CD's name, that the others deploy to.
pub fn workload_destination<'a>(
    members: &[(usize, usize)],
    parent: impl Fn(usize) -> Option<usize>,
    images: impl Fn(usize) -> usize,
    cluster: impl Fn(usize) -> &'a str,
) -> (usize, Vec<String>) {
    let parents: HashSet<usize> = members.iter().filter_map(|(i, _)| parent(*i)).collect();
    let workload: Vec<usize> = members.iter().map(|(i, _)| *i).filter(|i| !parents.contains(i)).collect();
    // A loop of parents leaves none: the root then.
    let workload = if workload.is_empty() { vec![members[0].0] } else { workload };
    let mut per_cluster: HashMap<&str, usize> = HashMap::new();
    for &i in &workload {
        *per_cluster.entry(cluster(i)).or_default() += 1;
    }
    let dest = workload
        .iter()
        .enumerate()
        .max_by_key(|&(at, &i)| (images(i), per_cluster[cluster(i)], std::cmp::Reverse(at)))
        .map_or(members[0].0, |(_, &i)| i);
    let mut more: Vec<String> = Vec::new();
    for &i in &workload {
        let c = cluster(i);
        if c != cluster(dest) && !c.is_empty() && !more.iter().any(|m| m == c) {
            more.push(c.to_string());
        }
    }
    (dest, more)
}

/// The destination cluster as the Application writes it: its server URL, else its name.
fn written(app: &Summary) -> String {
    if app.dest_server.is_empty() { app.dest_name.clone() } else { app.dest_server.clone() }
}

/// What the destination's tooltip says: the cluster as the Application writes it when Argo
/// CD's name differs from it, and the context that reaches it, or that none does.
pub fn destination_tip(env: &Env) -> String {
    let mut lines = Vec::new();
    if !env.dest_written.is_empty() && env.dest_written != env.cluster {
        lines.push(env.dest_written.clone());
    }
    if !env.more_clusters.is_empty() {
        lines.push(format!("Also on {}", env.more_clusters.join(", ")));
    }
    lines.push(match &env.on {
        Some(context) => format!("Context: {context}"),
        None => "No context of your kubeconfig reaches it".to_string(),
    });
    lines.join("\n")
}

/// The line above the list: how many environments (`kept` of them, when filtered) and
/// Applications (`apps`), which servers' first list is still read: never "0
/// environments" while one is (#1076), nor when none could be read (#1124); and which
/// servers the counts leave out, not read.
pub fn summary(envs: usize, kept: Option<usize>, apps: usize, fleet: &argo::Fleet) -> String {
    let apps_text = crate::plural::count(apps, "Application");
    let mut counted = match kept {
        None => format!("{} · {apps_text}", crate::plural::count(envs, "environment")),
        Some(kept) => format!("{kept} of {} · {apps_text}", crate::plural::count(envs, "environment")),
    };
    let none_listed = fleet.read().is_empty() && apps == 0;
    if !fleet.unread.is_empty() {
        let unread = fleet.unread.join(", ");
        if none_listed && fleet.reading.is_empty() {
            return format!("Applications unknown: {unread} could not be read");
        }
        counted.push_str(&format!(" · not counted: {unread}, not read"));
    }
    if fleet.reading.is_empty() {
        return counted;
    }
    let reading = format!("Reading Applications from {}…", fleet.reading.join(", "));
    if apps == 0 { reading } else { format!("{counted} · {reading}") }
}

/// Whether a column says nothing for this list: the same value on (nearly) every row.
pub fn uniform<'a>(values: impl Iterator<Item = &'a str>) -> bool {
    let mut count: HashMap<&str, usize> = HashMap::new();
    let mut n = 0;
    for v in values {
        *count.entry(v).or_default() += 1;
        n += 1;
    }
    count.values().max().is_none_or(|&top| top * 20 >= n * 19)
}

// MARK: Filter

pub use recouvrance_core::argo::{Filter, GroupBy};

/// What the Argo CD list keeps (see [`Filter`]).
pub trait FilterExt {
    fn keeps(&self, env: &Env, kind: &str, favorite: bool, labels: &[&(String, String)], now: jiff::Timestamp) -> bool;
}

impl FilterExt for Filter {
    /// Whether it keeps `env`, of type `kind` (its name), a favorite or not, at `now`; `labels`
    /// are its Applications' (a search word `key=value` is one of them).
    fn keeps(&self, env: &Env, kind: &str, favorite: bool, labels: &[&(String, String)], now: jiff::Timestamp) -> bool {
        let s = env.state;
        let any_state = self.needs_look || self.out_of_sync || self.degraded || self.running;
        let state = !any_state
            || (self.needs_look && s.needs_look(now))
            || (self.out_of_sync && s.out_of_sync)
            || (self.degraded && (s.any_degraded() || s.failed))
            || (self.running && s.running);
        state
            && (favorite || !self.favorites)
            && self.project.as_ref().is_none_or(|p| env.projects.contains(p))
            && self.kind.as_ref().is_none_or(|k| k == kind)
            && (env.on_tag || !self.on_tag)
            && query_keeps(&self.query, &env.search, labels)
    }
}

/// Whether each word of the search (in lowercase) is in the searchable text, a word
/// `key=value` being a label one of its Applications has instead (`key=` any value of it).
pub fn query_keeps(query: &str, search: &str, labels: &[&(String, String)]) -> bool {
    query.split_whitespace().all(|word| match word.split_once('=') {
        Some((key, value)) if !key.is_empty() => {
            labels.iter().any(|(k, v)| k.to_lowercase() == key && (value.is_empty() || v.to_lowercase() == value))
        }
        _ => search.contains(word),
    })
}

// MARK: Lines

/// The headings an environment is under in the Argo CD list (see [`GroupBy`]).
pub trait GroupByExt {
    /// The headings `env` is under, outermost first.
    fn path(self, env: &Env, types: &EnvTypes) -> Vec<String>;
}

impl GroupByExt for GroupBy {
    fn path(self, env: &Env, types: &EnvTypes) -> Vec<String> {
        match self {
            Self::Type => vec![env.project.clone(), types.name(env.kind).to_string()],
            Self::Project => vec![env.project.clone()],
            Self::None => Vec::new(),
        }
    }
}

/// A heading of the list: a project, or a type in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    /// What its fold is remembered by: the headings above and its own title.
    pub key: String,
    pub title: String,
    pub depth: usize,
    /// The environments the filter keeps under it, and how many of those need a look.
    pub envs: usize,
    pub looks: usize,
    pub tone: Tone,
}

/// A line of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// A heading, by index in the headings.
    Heading(usize),
    /// An environment, by index.
    Env(usize),
    /// One of the Applications of the environment (by index), at this position of its members.
    App(usize, usize),
}

/// What a heading's fold is kept under.
pub fn heading_key(path: &[String]) -> String {
    path.join(" / ")
}

/// The lines of the list: the environments `listed` (each with its headings, in the order
/// shown) the filter keeps (`keeps`, by environment), under their headings; nothing under a
/// folded heading (`folded`, by key); an expanded environment's Applications under it
/// (`expanded`, with how many it has: `members`). A heading with nothing kept under it is
/// left out.
pub fn lines(
    listed: &[(Vec<String>, usize)],
    keeps: &[bool],
    folded: &HashSet<String>,
    expanded: impl Fn(usize) -> Option<usize>,
    looks: impl Fn(usize) -> bool,
    tone: impl Fn(usize) -> Tone,
) -> (Vec<Line>, Vec<Heading>) {
    let mut out = Vec::new();
    let mut heads: Vec<Heading> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for (path, e) in listed {
        if !keeps.get(*e).copied().unwrap_or(false) {
            continue;
        }
        let same = open.iter().zip(path).take_while(|(h, title)| heads[**h].title == **title).count();
        open.truncate(same);
        while open.len() < path.len() {
            let depth = open.len();
            let hidden = open.iter().any(|&h| folded.contains(&heads[h].key));
            heads.push(Heading {
                key: heading_key(&path[..=depth]),
                title: path[depth].clone(),
                depth,
                envs: 0,
                looks: 0,
                tone: Tone::Done,
            });
            open.push(heads.len() - 1);
            if !hidden {
                out.push(Line::Heading(heads.len() - 1));
            }
        }
        for &h in &open {
            let head = &mut heads[h];
            head.envs += 1;
            head.looks += usize::from(looks(*e));
            head.tone = if head.envs == 1 { tone(*e) } else { group_tone([head.tone, tone(*e)].into_iter()) };
        }
        if open.iter().any(|&h| folded.contains(&heads[h].key)) {
            continue;
        }
        out.push(Line::Env(*e));
        if let Some(n) = expanded(*e) {
            out.extend((0..n).map(|m| Line::App(*e, m)));
        }
    }
    (out, heads)
}

/// An environment's Applications in the order its dashboard shows them: its workload (`main`)
/// first, the others in tree order, its root (the app of apps, whose cards list its
/// children) last.
pub fn section_order(env: &Env) -> Vec<usize> {
    let root = env.root();
    let mut out = vec![env.main];
    out.extend(env.members.iter().map(|(i, _)| *i).filter(|&i| i != env.main && i != root));
    if root != env.main {
        out.push(root);
    }
    out
}

/// An Application's name under its environment's: what follows `<environment>-`, else its own.
pub fn member_label<'a>(env: &str, app: &'a str) -> &'a str {
    app.strip_prefix(env).and_then(|rest| rest.strip_prefix('-')).filter(|r| !r.is_empty()).unwrap_or(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(repo: &str, tags: &[&str]) -> EnvImage {
        EnvImage {
            repo: repo.into(),
            component: repo.rsplit('/').next().unwrap_or(repo).into(),
            tags: tags.iter().map(ToString::to_string).collect(),
        }
    }

    /// The tooltip names the product's images by component with short tags, no registry or
    /// digest; the third-party ones are counted and named without tags.
    #[test]
    fn the_images_tooltip_is_short() {
        let sha = "eab9300daf858b46f4c0e5a983b5474428e9096c";
        let images = vec![
            (true, img("registry.example.com/shop/api", &[&format!("main-{sha}"), "1.2.0"])),
            (true, img("registry.example.com/shop/web", &["@0a1b2c3d4e5f"])),
            (false, img("docker.io/library/redis", &["7.2"])),
            (false, img("quay.io/acme/proxy", &[&format!("v1@sha256:{sha}")])),
        ];
        let tip = image_tip(&images);
        assert_eq!(tip, "api: main-eab9300, 1.2.0\nweb: by digest\n+2 other images (redis, proxy)");
        assert!(!tip.contains("registry.example.com") && !tip.contains(sha));
        // Nothing known as the product's: the first few, as the product's.
        let theirs: Vec<(bool, EnvImage)> = (0..14).map(|n| (false, img(&format!("r/c{n:02}"), &["1"]))).collect();
        let tip = image_tip(&theirs);
        assert!(tip.starts_with("c00: 1\nc01: 1"));
        assert!(tip.ends_with("+2 other images (c12, c13)"), "{tip}");
        assert_eq!(image_tip(&[]), "");
    }

    fn env(name: &str, project: &str, kind: usize, state: State) -> Env {
        Env {
            members: vec![(0, 0)],
            name: name.into(),
            project: project.into(),
            projects: vec![project.into()],
            kind,
            tone: Tone::Good,
            state,
            on_tag: false,
            images: Vec::new(),
            last_sync: None,
            cluster: String::new(),
            namespace: String::new(),
            more_clusters: Vec::new(),
            dest_written: String::new(),
            on: None,
            main: 0,
            search: name.into(),
        }
    }

    #[test]
    fn state_filters_add_up_and_the_others_narrow() {
        let auto = argo::Look { auto_out_of_sync: true, ..Default::default() };
        let oos = env("shop-prod-a", "shop", 0, State { out_of_sync: true, look: auto, ..Default::default() });
        let by_hand = env("shop-prod-c", "shop", 0, State { out_of_sync: true, ..Default::default() });
        let failed_look = argo::Look { failed: true, ..Default::default() };
        let failed = env("shop-prod-b", "shop", 0, State { failed: true, look: failed_look, ..Default::default() });
        let running = env("data-acc", "data", 3, State { running: true, ..Default::default() });
        let fine = env("data-prod", "data", 0, State::default());
        let now = jiff::Timestamp::UNIX_EPOCH;
        let keeps = |f: &Filter, e: &Env| f.keeps(e, "prod", false, &[], now);
        assert!([&oos, &by_hand, &failed, &running, &fine].iter().all(|e| keeps(&Filter::default(), e)));
        let look = Filter { needs_look: true, ..Default::default() };
        assert!(keeps(&look, &oos) && keeps(&look, &failed) && !keeps(&look, &running) && !keeps(&look, &fine));
        // Out of sync with auto-sync off is how an Application synced by hand waits.
        assert!(!keeps(&look, &by_hand) && keeps(&Filter { out_of_sync: true, ..Default::default() }, &by_hand));
        let either = Filter { degraded: true, running: true, ..Default::default() };
        assert!(keeps(&either, &failed) && keeps(&either, &running) && !keeps(&either, &oos));
        let shop = Filter { project: Some("shop".into()), ..look };
        assert!(keeps(&shop, &oos) && !keeps(&shop, &running));
        assert!(!Filter { kind: Some("staging".into()), ..Default::default() }.keeps(&fine, "prod", false, &[], now));
        assert!(!Filter { on_tag: true, ..Default::default() }.keeps(&fine, "prod", false, &[], now));
        let favorites = Filter { favorites: true, ..Default::default() };
        assert!(favorites.keeps(&fine, "prod", true, &[], now) && !favorites.keeps(&fine, "prod", false, &[], now));
        let search = |q: &str| Filter { query: q.into(), ..Default::default() };
        assert!(keeps(&search("prod a"), &oos) && !keeps(&search("prod c"), &oos));
        let label = ("team".to_string(), "Web".to_string());
        assert!(search("team=web").keeps(&fine, "prod", false, &[&label], now));
        assert!(search("team=").keeps(&fine, "prod", false, &[&label], now));
        assert!(!search("team=api").keeps(&fine, "prod", false, &[&label], now));
    }

    #[test]
    fn environments_sit_under_their_project_and_type() {
        let p = |a: &str, b: &str| vec![a.to_string(), b.to_string()];
        let listed =
            vec![(p("data", "prod"), 0), (p("shop", "prod"), 1), (p("shop", "prod"), 2), (p("shop", "acc"), 3)];
        let all = [true; 4];
        let none = HashSet::new();
        let (l, h) = lines(&listed, &all, &none, |e| (e == 2).then_some(2), |e| e == 3, |_| Tone::Good);
        let titles: Vec<&str> = h.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(titles, ["data", "prod", "shop", "prod", "acc"]);
        assert_eq!(
            l,
            [
                Line::Heading(0),
                Line::Heading(1),
                Line::Env(0),
                Line::Heading(2),
                Line::Heading(3),
                Line::Env(1),
                Line::Env(2),
                Line::App(2, 0),
                Line::App(2, 1),
                Line::Heading(4),
                Line::Env(3)
            ]
        );
        assert_eq!((h[2].envs, h[2].looks, h[3].envs), (3, 1, 2));
        // Folded: the heading stays, what is under it goes. Filtered: no heading over nothing.
        let folded: HashSet<String> = [heading_key(&p("shop", "prod")[..1])].into();
        let (l, _) = lines(&listed, &all, &folded, |_| None, |_| false, |_| Tone::Good);
        assert_eq!(l, [Line::Heading(0), Line::Heading(1), Line::Env(0), Line::Heading(2)]);
        let (l, h) = lines(&listed, &[false, false, false, true], &none, |_| None, |_| false, |_| Tone::Good);
        assert_eq!(l, [Line::Heading(0), Line::Heading(1), Line::Env(3)]);
        assert_eq!(h.iter().map(|h| h.title.as_str()).collect::<Vec<_>>(), ["shop", "acc"]);
    }

    #[test]
    fn the_count_never_says_none_while_a_server_is_read() {
        let one = ["argocd.example.com".to_string()];
        let fleet = |listed: bool, reading: &[String]| {
            let mut f = argo::Fleet { reading: reading.to_vec(), ..Default::default() };
            f.servers = reading.to_vec();
            if listed {
                f.servers.push("argocd.example.org".into());
            }
            f
        };
        assert_eq!(summary(0, None, 0, &fleet(false, &one)), "Reading Applications from argocd.example.com…");
        assert_eq!(summary(0, Some(0), 0, &fleet(false, &one)), "Reading Applications from argocd.example.com…");
        assert_eq!(
            summary(1, Some(0), 3, &fleet(true, &one)),
            "0 of 1 environment · 3 Applications · Reading Applications from argocd.example.com…"
        );
        assert_eq!(summary(2, None, 3, &fleet(true, &[])), "2 environments · 3 Applications");
        assert_eq!(summary(2, Some(1), 3, &fleet(true, &[])), "1 of 2 environments · 3 Applications");
    }

    /// A server that could not be read is unknown, not empty: no count when none was read,
    /// and the counts say they leave it out when another was.
    #[test]
    fn the_count_never_says_none_when_no_server_could_be_read() {
        let bad = "argocd.example.com".to_string();
        let mut f = argo::Fleet { servers: vec![bad.clone()], unread: vec![bad], ..Default::default() };
        assert_eq!(summary(0, None, 0, &f), "Applications unknown: argocd.example.com could not be read");
        // Another read, even with no Application: counted, the unread one said left out.
        f.servers.push("argocd.example.org".into());
        assert_eq!(
            summary(0, None, 0, &f),
            "0 environments · 0 Applications · not counted: argocd.example.com, not read"
        );
        // Another still reading its first list: that is said, no count.
        f.servers.pop();
        f.servers.push("argocd.example.org".into());
        f.reading = vec!["argocd.example.org".into()];
        assert_eq!(summary(0, None, 0, &f), "Reading Applications from argocd.example.org…");
    }

    #[test]
    fn the_workload_comes_first_and_the_root_last() {
        let mut e = env("shop-prod-a", "shop", 0, State::default());
        e.members = vec![(4, 0), (5, 1), (6, 1)];
        e.main = 6;
        assert_eq!(section_order(&e), [6, 5, 4]);
        e.main = 4;
        assert_eq!(section_order(&e), [4, 5, 6], "no workload: the root first");
        e.members = vec![(4, 0)];
        assert_eq!(section_order(&e), [4]);
    }

    /// The app of apps deploys to Argo CD's own cluster: the destination is its children's,
    /// with no image to tell them apart too (Argo CD sums none up), and the others counted.
    #[test]
    fn the_destination_is_where_the_workload_runs_not_the_app_of_apps() {
        // 0: root (in-cluster), 1: workload (prod-a), 2: namespace (prod-a), 3: other (prod-b).
        let clusters = ["in-cluster", "prod-a", "prod-a", "prod-b"];
        let parent = |i: usize| (i > 0).then_some(0);
        let members = [(0, 0), (1, 1), (2, 1), (3, 1)];
        let dest = |images: [usize; 4], members: &[(usize, usize)]| {
            workload_destination(members, parent, |i| images[i], |i| clusters[i])
        };
        assert_eq!(dest([0; 4], &members), (1, vec!["prod-b".to_string()]), "most of them on prod-a");
        assert_eq!(dest([0, 0, 0, 2], &members), (3, vec!["prod-a".to_string()]), "the most images");
        assert_eq!(dest([0; 4], &members[..2]), (1, vec![]));
        // An Application on its own, an app of apps with no child yet: itself.
        assert_eq!(dest([0; 4], &members[..1]), (0, vec![]));
        // An app of apps above another: the leaves only.
        let nested = |i: usize| [None, Some(0), Some(1), Some(1)][i];
        let (d, more) = workload_destination(&members, nested, |_| 0, |i| clusters[i]);
        assert_eq!((d, more), (2, vec!["prod-b".to_string()]));
    }

    /// The environments of Applications as Argo CD's API sends them, read as the page reads
    /// them, with the default types.
    fn read(values: Vec<serde_json::Value>) -> (Vec<FleetApp>, Vec<Env>, EnvTypes) {
        use std::sync::Arc;
        let endpoint = Arc::new(argo::api::Endpoint {
            server: argo::server::Server::parse("https://argocd.example.com").unwrap(),
            cli_context: None,
            in_settings: true,
            insecure: false,
            login: Err("none in tests".into()),
            on: true,
            settings_token: false,
            renewable: false,
            cli: None,
            cli_renews: false,
        });
        let mut state = argo::api::FeedState { listed: true, live: true, ..Default::default() };
        for v in values {
            let a = Arc::new(argo::api::ApiApp { summary: Summary::of(&v), value: v });
            state.apps.insert((a.summary.namespace.clone(), a.summary.name.clone()), a);
        }
        let fleet = argo::from_api(vec![argo::ApiRead { endpoint, state }], &[], &[]);
        let apps = fleet.apps;
        let parents: Vec<Option<usize>> = apps.iter().map(|a| a.parent).collect();
        let order = super::super::tree_order(&parents, |a, b| apps[a].app.name.cmp(&apps[b].app.name));
        let types = EnvTypes::default();
        let envs = environments(&apps, &parents, &order, &types);
        (apps, envs, types)
    }

    fn app(name: &str, project: &str, parent: Option<&str>, images: &[&str]) -> serde_json::Value {
        let mut v = serde_json::json!({
            "metadata": {"name": name, "namespace": "argocd"},
            "spec": {"project": project, "destination": {"name": "prod-eu", "namespace": name}},
            "status": {"sync": {"status": "Synced"}, "health": {"status": "Healthy"}, "summary": {"images": images}},
        });
        if let Some(p) = parent {
            let id = format!("{p}:argoproj.io/Application:argocd/{name}");
            v["metadata"]["annotations"][argo::TRACKING_ID] = serde_json::json!(id);
        }
        v
    }

    /// The root sits in a project of its own (`shop-platform`), its workload in `shop`: the
    /// environment is `shop`'s, and the project filter keeps it for either.
    #[test]
    fn an_environment_s_project_is_its_workload_s() {
        let (_, envs, types) = read(vec![
            app("shop-prod-acme", "shop-platform", None, &[]),
            app("shop-prod-acme-workload", "shop", Some("shop-prod-acme"), &["registry.example.com/shop/api:1.2.0"]),
        ]);
        assert_eq!(envs.len(), 1);
        let e = &envs[0];
        assert_eq!(e.project, "shop");
        assert_eq!(e.projects, ["shop", "shop-platform"]);
        let now = jiff::Timestamp::UNIX_EPOCH;
        let keeps =
            |p: &str| Filter { project: Some(p.into()), ..Default::default() }.keeps(e, "prod", false, &[], now);
        assert!(keeps("shop") && keeps("shop-platform") && !keeps("billing"));
        assert_eq!(types.name(e.kind), "prod");
        assert!(e.search.contains("shop-platform"), "the search keeps the root's project");
    }

    /// No naming is assumed: flat Applications with no app of apps are each an environment,
    /// and those an `ApplicationSet` makes, `<app>-<cluster>`, are typed by their names alone.
    #[test]
    fn any_layout_gives_environments() {
        let (apps, envs, types) = read(vec![
            app("web-prod", "web", None, &["registry.example.com/web/web:2.0.0"]),
            app("web-staging", "web", None, &["registry.example.com/web/web:main-77b324b"]),
            app("api-prod-eu", "api", None, &["registry.example.com/api/api:1.0.0", "docker.io/library/redis:7"]),
            app("api-prod-us", "api", None, &["registry.example.com/api/api:1.1.0", "docker.io/library/redis:7"]),
            app("api-review-cart", "api", None, &["registry.example.com/api/api:cart-1"]),
        ]);
        assert_eq!(envs.len(), 5, "each its own environment");
        let by_name = |n: &str| envs.iter().find(|e| e.name == n).unwrap();
        for (name, project, kind) in [
            ("web-prod", "web", "prod"),
            ("web-staging", "web", "staging"),
            ("api-prod-eu", "api", "prod"),
            ("api-prod-us", "api", "prod"),
            ("api-review-cart", "api", "review"),
        ] {
            let e = by_name(name);
            assert_eq!((e.project.as_str(), types.name(e.kind)), (project, kind), "{name}");
            assert_eq!(apps[e.main].app.name, name, "its workload is itself");
            assert_eq!(e.cluster, "prod-eu");
        }
        // The product's images first: those named after the project, and those whose tags
        // differ between its environments; redis runs the same everywhere.
        let eu = by_name("api-prod-eu");
        assert_eq!(
            eu.images.iter().filter(|(own, _)| *own).map(|(_, i)| i.component.as_str()).collect::<Vec<_>>(),
            ["api"]
        );
        assert!(by_name("web-prod").on_tag && !by_name("web-staging").on_tag);
    }

    #[test]
    fn a_member_is_named_after_its_environment() {
        assert_eq!(member_label("shop-prod-a", "shop-prod-a-workload"), "workload");
        assert_eq!(member_label("shop-prod-a", "shop-prod-a"), "shop-prod-a");
        assert_eq!(member_label("shop-prod-a", "shop-prod-ab"), "shop-prod-ab");
        assert_eq!(member_label("shop-prod-a", "other"), "other");
    }

    #[test]
    fn a_column_the_same_on_nearly_every_row_says_nothing() {
        assert!(uniform(std::iter::repeat_n("gra", 40).chain(["sbg"])));
        assert!(!uniform(std::iter::repeat_n("gra", 20).chain(std::iter::repeat_n("sbg", 5))));
        assert!(!uniform(["gra", "gra", "sbg"].into_iter()));
        assert!(uniform(std::iter::empty()));
    }

    #[test]
    fn a_group_is_as_red_as_its_worst() {
        assert_eq!(group_tone([Tone::Good, Tone::Bad, Tone::Busy].into_iter()), Tone::Bad);
        assert_eq!(group_tone([Tone::Good, Tone::Busy].into_iter()), Tone::Busy);
        assert_eq!(group_tone([Tone::Good, Tone::Good].into_iter()), Tone::Good);
        assert_eq!(group_tone([Tone::Good, Tone::Done].into_iter()), Tone::Done);
    }

    /// #1072: the destination's tooltip gives the URL the Application writes and the context
    /// that reaches it.
    #[test]
    fn the_destination_tip_gives_the_url_and_the_context() {
        let mut e = env("web", "shop", 0, State::default());
        e.cluster = "prod".into();
        e.dest_written = "https://apiserver-prod.example".into();
        e.on = Some("prod-admin".into());
        assert_eq!(destination_tip(&e), "https://apiserver-prod.example\nContext: prod-admin");
        e.dest_written = "prod".into();
        e.on = None;
        assert_eq!(destination_tip(&e), "No context of your kubeconfig reaches it");
    }
}

/// Rules that hold for any list.
#[cfg(test)]
mod properties {
    use super::{Line, Tone, heading_key, lines};
    use proptest::prelude::*;
    use std::collections::HashSet;

    proptest! {
        /// With nothing folded, every environment kept is shown once and none other; each
        /// heading shown has something under it, and its count is what is under it.
        #[test]
        fn every_kept_environment_is_shown_once(
            paths in proptest::collection::vec((0u8..3, 0u8..3), 0..20),
            keeps in proptest::collection::vec(any::<bool>(), 20),
            fold in proptest::option::of((0u8..3, proptest::option::of(0u8..3))),
        ) {
            let mut listed: Vec<(Vec<String>, usize)> =
                paths.iter().enumerate().map(|(e, (p, t))| (vec![format!("p{p}"), format!("t{t}")], e)).collect();
            listed.sort();
            let keeps = &keeps[..listed.len()];
            let (l, h) = lines(&listed, keeps, &HashSet::new(), |_| None, |_| false, |_| Tone::Good);
            let mut shown: Vec<usize> = l.iter().filter_map(|l| if let Line::Env(e) = l { Some(*e) } else { None }).collect();
            shown.sort_unstable();
            let want: Vec<usize> = (0..listed.len()).filter(|&e| keeps[e]).collect();
            prop_assert_eq!(&shown, &want);
            prop_assert_eq!(h.iter().filter(|h| h.depth == 0).map(|h| h.envs).sum::<usize>(), want.len());
            // Folded: nothing under the heading, everything else as before.
            if let Some((p, t)) = fold {
                let mut path = vec![format!("p{p}")];
                path.extend(t.map(|t| format!("t{t}")));
                let folded: HashSet<String> = [heading_key(&path)].into();
                let (lf, _) = lines(&listed, keeps, &folded, |_| None, |_| false, |_| Tone::Good);
                let under = |e: usize| listed.iter().find(|(_, x)| *x == e).is_some_and(|(full, _)| full.starts_with(&path));
                let shown: Vec<usize> = lf.iter().filter_map(|l| if let Line::Env(e) = l { Some(*e) } else { None }).collect();
                prop_assert!(shown.iter().all(|&e| !under(e)));
                prop_assert_eq!(shown.len(), want.iter().filter(|&&e| !under(e)).count());
            }
        }
    }
}
