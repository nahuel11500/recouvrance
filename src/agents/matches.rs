//! What a rule's Namespaces and Resources match, for the rule editor: the namespaces and kinds
//! the app already has (accessible namespaces from Settings, the connected contexts' namespace
//! watches and discovery, the agents' discovery), and those of other contexts read here once,
//! when asked. Worked out again only when a rule or what it is matched against changes.

use std::collections::HashMap;
use std::sync::Arc;

use futures::stream::FuturesUnordered;
use gpui_kit::*;
use recouvrance_rules::preview::{self, KindName};

use super::AgentsView;
use crate::k8s::{self, Kind};
use crate::latest::Latest;
use crate::mcp::{Hub, Mode, Rule};

/// What one read of a context found: its namespaces (unless Settings sets them) and kinds.
#[derive(Clone, Debug)]
pub(super) struct Read {
    namespaces: Option<Result<Vec<String>, String>>,
    kinds: Result<Vec<KindName>, String>,
}

/// What the previews match against, besides the kubeconfig's contexts.
#[derive(Default)]
pub(super) struct Lookups {
    /// The connected contexts' kinds, as this window discovered them.
    cluster_kinds: HashMap<String, Vec<KindName>>,
    /// Contexts read here (None while the read runs).
    read: HashMap<String, Option<Read>>,
    reads: Latest,
    /// Counts changes of what the previews are matched against: a preview worked out before
    /// is worked out again.
    pub(super) version: u64,
    _follow: Option<Task<()>>,
}

/// What a list of patterns matched.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Found {
    /// Every match, as shown (`namespace`, or `context/namespace` across several contexts).
    pub(super) all: Vec<String>,
    /// The contexts whose list is known.
    pub(super) known: usize,
    /// The contexts they were found on (namespaces).
    pub(super) contexts: usize,
    /// Contexts whose list couldn't be read, with why.
    pub(super) failed: Vec<(String, String)>,
    /// Contexts whose list the app doesn't have and that weren't read.
    pub(super) unread: Vec<String>,
    /// Contexts being read now.
    pub(super) reading: usize,
    /// When nothing matched: patterns are globs.
    pub(super) hint: Option<String>,
}

/// A rule's preview, and what it was worked out from.
#[derive(Clone, Debug, Default)]
pub(super) struct RulePreview {
    key: Option<(Key, u64)>,
    pub(super) namespaces: Found,
    pub(super) kinds: Found,
}

/// The fields of a rule the preview depends on.
type Key = (Mode, bool, Vec<String>, Vec<String>, Vec<String>);

fn key(rule: &Rule) -> Key {
    (rule.effect, rule.approved, rule.contexts.clone(), rule.namespaces.clone(), rule.resources.clone())
}

/// A kind as rules name it, as the agents' requests give it (`access_for`).
fn kind_name(kind: &Kind) -> KindName {
    KindName { resource: kind.kubectl_name(), aliases: crate::mcp::server::rule_aliases(kind) }
}

impl AgentsView {
    /// The connected contexts' kinds, from this window's discovery.
    pub fn set_cluster_kinds(&mut self, kinds: HashMap<String, Vec<Kind>>, cx: &mut Context<Self>) {
        self.lookups.cluster_kinds =
            kinds.into_iter().map(|(c, kinds)| (c, kinds.iter().map(kind_name).collect())).collect();
        self.lookups.version += 1;
        self.refresh_previews();
        cx.notify();
    }

    /// Work the previews out again when a context's namespaces change (no request: the
    /// watches run for the connected contexts anyway).
    pub(super) fn follow_namespace_feeds(&mut self, cx: &mut Context<Self>) {
        let mut changes = k8s::namespace_feed::changes();
        self.lookups._follow = Some(cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                let alive = this.update(cx, |this, cx| {
                    this.lookups.version += 1;
                    this.refresh_previews();
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /// The previews of the rules whose patterns, or what they are matched against, changed.
    pub(super) fn refresh_previews(&mut self) {
        let Some(editor) = &mut self.editor else { return };
        let rules = editor.shown.clone();
        let mut previews = std::mem::take(&mut editor.previews);
        previews.truncate(rules.len());
        for (ix, rule) in rules.iter().enumerate() {
            let fresh = previews.get(ix).is_some_and(|p| p.key.as_ref() == Some(&(key(rule), self.lookups.version)));
            if !fresh {
                let p = self.work_out_preview(rule);
                if ix < previews.len() {
                    previews[ix] = p;
                } else {
                    previews.push(p);
                }
            }
        }
        if let Some(e) = &mut self.editor {
            e.previews = previews;
        }
    }

    /// The rule's preview: the one worked out, unless the rule changed since (an edit made
    /// elsewhere not shown yet), then worked out now.
    pub(super) fn preview(&self, ix: usize, rule: &Rule) -> std::borrow::Cow<'_, RulePreview> {
        let current = (key(rule), self.lookups.version);
        match self.editor.as_ref().and_then(|e| e.previews.get(ix)) {
            Some(p) if p.key.as_ref() == Some(&current) => std::borrow::Cow::Borrowed(p),
            _ => std::borrow::Cow::Owned(self.work_out_preview(rule)),
        }
    }

    fn work_out_preview(&self, rule: &Rule) -> RulePreview {
        let contexts = self.matched_contexts(rule);
        let mut namespaces = Found::default();
        let mut known_ns: Vec<(String, Arc<Vec<String>>)> = Vec::new();
        let mut kinds = Found::default();
        let mut known_kinds: Vec<KindName> = Vec::new();
        for c in &contexts {
            match self.known_namespaces(c) {
                Known::Yes(names) => known_ns.push((c.clone(), names)),
                Known::Failed(e) => namespaces.failed.push((c.clone(), e)),
                Known::Reading => namespaces.reading += 1,
                Known::Unread => namespaces.unread.push(c.clone()),
            }
            match self.known_kinds(c) {
                Known::Yes(k) => known_kinds.extend(k.iter().cloned()),
                Known::Failed(e) => kinds.failed.push((c.clone(), e)),
                Known::Reading => kinds.reading += 1,
                Known::Unread => kinds.unread.push(c.clone()),
            }
        }
        let matched = preview::namespaces(rule, known_ns.iter().map(|(c, n)| (c, n.as_slice())));
        let several = known_ns.len() > 1;
        namespaces.known = known_ns.len();
        namespaces.contexts = {
            let mut on: Vec<&String> = matched.iter().map(|(c, _)| c).collect();
            on.dedup();
            on.len()
        };
        namespaces.all = matched.into_iter().map(|(c, ns)| if several { format!("{c}/{ns}") } else { ns }).collect();
        if namespaces.all.is_empty() && !known_ns.is_empty() {
            namespaces.hint = preview::glob_hint(&rule.namespaces);
        }
        kinds.all = preview::kinds(rule, &known_kinds);
        kinds.known = contexts.len().saturating_sub(kinds.failed.len() + kinds.unread.len() + kinds.reading);
        if kinds.all.is_empty() && !known_kinds.is_empty() {
            kinds.hint = preview::glob_hint(&rule.resources);
        }
        RulePreview { key: Some((key(rule), self.lookups.version)), namespaces, kinds }
    }

    /// A context's namespaces as the app has them: those set accessible in Settings, else its
    /// namespace watch's, else what was read here.
    fn known_namespaces(&self, context: &str) -> Known<Arc<Vec<String>>> {
        let accessible = crate::settings::cluster(context).namespaces;
        if !accessible.is_empty() {
            return Known::Yes(Arc::new(accessible));
        }
        if let Some(names) = k8s::namespace_feed::listed(context) {
            return Known::Yes(names);
        }
        match self.lookups.read.get(context) {
            Some(None) => Known::Reading,
            Some(Some(Read { namespaces: Some(Ok(names)), .. })) => Known::Yes(Arc::new(names.clone())),
            Some(Some(Read { namespaces: Some(Err(e)), .. })) => Known::Failed(e.clone()),
            // Read before Settings set none accessible: read again when asked.
            Some(Some(Read { namespaces: None, .. })) | None => Known::Unread,
        }
    }

    /// A context's kinds as the app has them: this window's discovery, else the agents', else
    /// what was read here.
    fn known_kinds(&self, context: &str) -> Known<Vec<KindName>> {
        if let Some(kinds) = self.lookups.cluster_kinds.get(context).filter(|k| !k.is_empty()) {
            return Known::Yes(kinds.clone());
        }
        if let Some(kinds) = self.hub.cached_kinds(context) {
            return Known::Yes(kinds.iter().map(kind_name).collect());
        }
        match self.lookups.read.get(context) {
            Some(None) => Known::Reading,
            Some(Some(Read { kinds: Ok(k), .. })) => Known::Yes(k.clone()),
            Some(Some(Read { kinds: Err(e), .. })) => Known::Failed(e.clone()),
            None => Known::Unread,
        }
    }

    /// Read the namespaces and kinds of `contexts`, once each (read-only: discovery through
    /// the agents' connection, whose kinds the agents reuse, and one namespace list).
    pub(super) fn read_contexts(&mut self, contexts: Vec<String>, cx: &mut Context<Self>) {
        let contexts: Vec<String> =
            contexts.into_iter().filter(|c| !matches!(self.lookups.read.get(c), Some(None))).collect();
        if contexts.is_empty() {
            return;
        }
        // Reads still running go on with these.
        let running: Vec<String> =
            self.lookups.read.iter().filter(|(_, r)| r.is_none()).map(|(c, _)| c.clone()).collect();
        let all: Vec<String> = running.into_iter().chain(contexts).collect();
        for c in &all {
            self.lookups.read.insert(c.clone(), None);
        }
        let reads: FuturesUnordered<_> = all.into_iter().map(|c| read_context(self.hub.clone(), c)).collect();
        self.lookups.reads.spawn_each(cx, reads, |this, (context, read), cx| {
            this.lookups.read.insert(context, Some(read));
            this.lookups.version += 1;
            this.refresh_previews();
            cx.notify();
        });
        self.lookups.version += 1;
        self.refresh_previews();
        cx.notify();
    }
}

enum Known<T> {
    Yes(T),
    Failed(String),
    Reading,
    Unread,
}

/// One context's kinds and namespaces (unless Settings sets them accessible), read once.
async fn read_context(hub: Arc<Hub>, context: String) -> (String, Read) {
    let listed = crate::settings::cluster(&context).namespaces.is_empty();
    let name = context.clone();
    let read = k8s::run(async move {
        let (client, kinds) = match hub.client(&name).await {
            Ok(found) => found,
            Err(e) => {
                let e = k8s::short_error(&e);
                return Ok(Read { namespaces: listed.then(|| Err(e.clone())), kinds: Err(e) });
            }
        };
        let namespaces = match listed {
            true => Some(match k8s::namespace_feed::listed(&name) {
                Some(names) => Ok(names.to_vec()),
                None => k8s::namespaces(client).await.map_err(|e| k8s::lists::load_error(&e)),
            }),
            false => None,
        };
        Ok(Read { namespaces, kinds: Ok(kinds.iter().map(kind_name).collect()) })
    })
    .await;
    let read = read.unwrap_or_else(|e| {
        let e = k8s::short_error(&e);
        Read { namespaces: Some(Err(e.clone())), kinds: Err(e) }
    });
    (context, read)
}
