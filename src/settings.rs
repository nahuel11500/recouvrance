//! The app's settings, kept in settings.json: loaded once, changed and saved from here. What
//! the file holds and how it reads is `recouvrance_core::settings`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, RwLock};

pub use recouvrance_core::settings::*;

/// Remember a filter at the top of the history (deduplicated, 20 kept).
pub fn remember_filter(text: &str) {
    let t = text.trim();
    if t.is_empty() {
        return;
    }
    update(|s| {
        s.filter_history.retain(|f| f != t);
        s.filter_history.insert(0, t.to_string());
        s.filter_history.truncate(20);
    });
}

/// Metrics on globally and not turned off for this cluster.
pub fn metrics_on(context: &str) -> bool {
    with(|s| s.metrics_enabled && !s.clusters.get(context).is_some_and(|c| c.metrics_disabled))
}

pub fn cluster(context: &str) -> ClusterSettings {
    with(|s| s.clusters.get(context).cloned().unwrap_or_default())
}

/// The identity writes on this context may run as, when one is set and reads. None when the
/// settings file could not be read: no elevation is offered then.
pub fn run_as(context: &str) -> Option<crate::k8s::Identity> {
    if load_error().is_some() {
        return None;
    }
    with(|s| s.clusters.get(context)?.run_as.clone()).and_then(crate::k8s::Identity::usable)
}

/// Set (or clear, with no user) the identity writes on this context may run as.
pub fn set_run_as(context: &str, identity: Option<crate::k8s::Identity>) {
    let identity = identity.and_then(crate::k8s::Identity::usable);
    update(|s| s.clusters.entry(context.to_string()).or_default().run_as = identity);
}

/// What deleting an object of this kind (`apps`, `Deployment`) asks first.
pub fn delete_confirm(group: &str, kind: &str) -> DeleteConfirm {
    with(|s| delete_confirm_in(s, group, kind))
}

static SETTINGS: LazyLock<RwLock<Settings>> = LazyLock::new(|| RwLock::new(load()));
/// Numbers each change, in the order they were made.
static CHANGES: AtomicU64 = AtomicU64::new(0);
/// The newest change on disk.
static SAVED: Mutex<u64> = Mutex::new(0);
/// Why the settings file, which exists, could not be read: nothing is saved over it.
static LOAD_ERROR: OnceLock<String> = OnceLock::new();

fn path() -> PathBuf {
    crate::paths::config_dir().join("settings.json")
}

/// The settings file. A field that does not read (a hand edit, or a value from a newer
/// version) gets its default and the others, such as `protection`, are kept; the file
/// is kept aside as `load_json` does.
fn load() -> Settings {
    let (settings, error) = load_from(&path(), crate::updates::VERSION);
    if let Some(e) = error {
        eprintln!("{e}; using defaults, every context not set is protected and read-only, and nothing is saved");
        let _ = LOAD_ERROR.set(e);
    }
    settings
}

/// Why the settings file could not be read, if so: then this session saves nothing and
/// every context not set counts as protected.
pub fn load_error() -> Option<&'static str> {
    LOAD_ERROR.get().map(String::as_str)
}

/// A copy of the current settings.
pub fn get() -> Settings {
    SETTINGS.read().unwrap().clone()
}

/// Read settings without copying them (for code that runs on every frame).
pub fn with<T>(f: impl FnOnce(&Settings) -> T) -> T {
    f(&SETTINGS.read().unwrap())
}

/// Change and save settings (only kept for this session when the file could not be read,
/// see `load_error`).
pub fn update(f: impl FnOnce(&mut Settings)) {
    let (change, json) = {
        let mut s = SETTINGS.write().unwrap();
        f(&mut s);
        (CHANGES.fetch_add(1, Ordering::Relaxed) + 1, serde_json::to_vec_pretty(&*s))
    };
    if let Ok(json) = json
        && load_error().is_none()
    {
        save_newest(&SAVED, change, || {
            let p = path();
            crate::private_files::write_atomic(&p, &json).map_err(|e| eprintln!("{}: {e}", p.display())).is_ok()
        });
    }
}

/// How a confirmation that must not be clicked through is made: the names typed, or a wait
/// of this many seconds. Names typed when the settings file could not be read.
pub fn confirm_wait() -> Option<u64> {
    if load_error().is_some() {
        return None;
    }
    with(confirm_wait_in)
}

/// Whether writes on this context need an extra confirmation (a name typed, or a wait). A context never set
/// is guessed from the kubeconfig; one the kubeconfig does not have now (or a kubeconfig
/// that can't be read, say while a tool rewrites it) can't be guessed, so it is protected.
/// So is every context not set when the settings file can't be read.
pub fn is_protected(context: &str) -> bool {
    migrate_protection();
    match with(|s| s.protection.get(context).copied()) {
        Some(chosen) => chosen,
        None if protection_lost() => true,
        None => match crate::k8s::load_contexts() {
            Ok(c) => guess_protected(&c.names, &c.risky, context),
            Err(_) => true,
        },
    }
}

/// Whether the protection choices could not be read: every context not set is protected.
pub fn protection_lost() -> bool {
    load_error().is_some() || with(|s| s.protect_unset)
}

/// The contexts of a kubeconfig that are protected (see [`is_protected`]), from one read of it.
pub fn protected_contexts(contexts: &crate::k8s::Contexts) -> Vec<String> {
    migrate_protection();
    if protection_lost() {
        return with(|s| {
            contexts.names.iter().filter(|n| s.protection.get(*n).copied().unwrap_or(true)).cloned().collect()
        });
    }
    with(|s| protected_among(&s.protection, &contexts.names, &contexts.risky))
}

/// The kubeconfig's contexts that are not protected (see [`is_protected`]), for agent rules
/// naming `@protected`. Empty when the kubeconfig can't be read: every context then counts
/// as protected.
pub fn unprotected_contexts() -> Vec<String> {
    let Ok(contexts) = crate::k8s::load_contexts() else { return Vec::new() };
    let protected: std::collections::HashSet<String> = protected_contexts(&contexts).into_iter().collect();
    contexts.names.into_iter().filter(|n| !protected.contains(n)).collect()
}

/// Protect a context or not; contexts never set keep being guessed.
pub fn set_protected(context: &str, on: bool) {
    migrate_protection();
    update(|s| {
        s.protection.insert(context.to_string(), on);
    });
}

/// Whether the window and agents must never write to this context (see
/// `Settings::read_only`). Every context without a choice is read-only when the choices, or
/// the settings file, could not be read.
pub fn is_read_only(context: &str) -> bool {
    with(|s| read_only_in(s, context, load_error().is_some()))
}

/// Make a context read-only or not.
pub fn set_read_only(context: &str, on: bool) {
    update(|s| {
        s.read_only.insert(context.to_string(), on);
    });
}

/// Follow the read-only choices in settings.json, for `recouvrance serve`: it has no window
/// to change them, and the app (or a hand edit) changes the file while it runs. Checked every
/// two seconds, only when the file changed. Nothing is saved.
pub fn watch_read_only() {
    let _ = std::thread::spawn(|| {
        let mut seen = None;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let p = path();
            let modified = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
            if modified.is_none() || modified == seen {
                continue;
            }
            // A file that can't be read now keeps the choices as they are.
            if let Ok(bytes) = std::fs::read(&p) {
                read_only_from(&mut SETTINGS.write().unwrap(), &bytes);
                seen = modified;
            }
        }
    });
}

/// Turn the old fixed list into per-context choices, once.
fn migrate_protection() {
    if with(|s| s.protected_contexts.is_none()) {
        return;
    }
    update(|s| {
        let list = s.protected_contexts.take().unwrap_or_default();
        migrate_list(&mut s.protection, list);
    });
}

pub fn context_color(context: &str) -> Option<u32> {
    with(|s| {
        let hex = s.context_colors.get(context)?.trim_start_matches('#');
        u32::from_str_radix(hex, 16).ok()
    })
}

/// Where this set of contexts was left, if it was.
pub fn session(contexts: &[String]) -> Option<Session> {
    let set = session_set(contexts);
    if set.is_empty() {
        return None;
    }
    with(|s| s.sessions.iter().find(|x| x.contexts == set).cloned())
}

/// Remember where a set of contexts was left. Nothing is written when it is already so.
pub fn save_session(mut session: Session) {
    session.contexts = session_set(&session.contexts);
    if session.contexts.is_empty() || with(|s| s.sessions.first() == Some(&session)) {
        return;
    }
    update(|s| keep_session(&mut s.sessions, session));
}

/// The context sets, in the order they were first saved.
pub fn context_sets() -> Vec<ContextSet> {
    with(|s| s.context_sets.clone())
}

/// Save `set`, in place of the set of the same name.
pub fn save_context_set(set: ContextSet) {
    update(|s| put_context_set(&mut s.context_sets, set));
}

/// Forget the set named `name`.
pub fn delete_context_set(name: &str) {
    update(|s| s.context_sets.retain(|x| x.name != name));
}

/// Where the window was left, when that reads (see `WindowPlace::usable`).
pub fn window_place() -> Option<WindowPlace> {
    with(|s| s.window.and_then(WindowPlace::usable))
}

/// Remember where the window is. Nothing is written when it is already there.
pub fn save_window(place: WindowPlace) {
    let Some(place) = place.usable() else { return };
    if with(|s| s.window == Some(place)) {
        return;
    }
    update(|s| s.window = Some(place));
}

/// Namespaces visited on `context`, most frequent first.
pub fn frequent_namespaces(context: &str) -> Vec<String> {
    migrate_recent_namespaces();
    let now = unix_now();
    let mut list = with(|s| s.namespace_visits.get(context).cloned().unwrap_or_default());
    rank(&mut list, now);
    list.into_iter().map(|v| v.name).collect()
}

/// Remember that `names` were chosen on `context`.
pub fn visit_namespaces(context: &str, names: &[String]) {
    if context.is_empty() || names.is_empty() {
        return;
    }
    migrate_recent_namespaces();
    let now = unix_now();
    update(|s| record_visits(s.namespace_visits.entry(context.to_string()).or_default(), names, now));
}

/// Turn the old recent lists into visits, once.
fn migrate_recent_namespaces() {
    if with(|s| s.recent_namespaces.is_empty()) {
        return;
    }
    let now = unix_now();
    update(|s| {
        for (ctx, recent) in std::mem::take(&mut s.recent_namespaces) {
            let visits = s.namespace_visits.entry(ctx).or_default();
            if visits.is_empty() {
                *visits = recent_as_visits(&recent, now);
            }
        }
    });
}
