//! What a rule's patterns match among the contexts, namespaces and kinds the app knows, for
//! the rule editor's previews ("matches 214 namespaces on 6 contexts"). Matched the way
//! decisions match them (`Rule::covers_*`), so a preview never says a rule covers what the
//! engine would not.

use crate::policy::{Rule, is_protected_selector};

/// A kind as rules name it: its kubectl name (`deployments.apps`) and its aliases (plural,
/// lowercase Kind).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindName {
    pub resource: String,
    pub aliases: Vec<String>,
}

/// The contexts of `contexts` the rule covers: those its patterns name, and the `protected`
/// ones through `@protected` in an Ask or Deny rule.
pub fn contexts<'a>(rule: &Rule, contexts: &'a [String], protected: &[String]) -> Vec<&'a String> {
    let through_protected = rule.covers_protected();
    contexts.iter().filter(|c| rule.covers_context(c) || (through_protected && protected.contains(c))).collect()
}

/// The namespaces of `known` (each context's namespaces) the rule's Namespaces cover, as
/// `(context, namespace)`, in the order given.
pub fn namespaces<'a>(
    rule: &Rule,
    known: impl IntoIterator<Item = (&'a String, &'a [String])>,
) -> Vec<(String, String)> {
    known
        .into_iter()
        .flat_map(|(context, names)| {
            names.iter().filter(|ns| rule.covers_namespace(ns)).map(move |ns| (context.clone(), ns.clone()))
        })
        .collect()
}

/// The kinds of `kinds` the rule's Resources cover, by kubectl name, each once, in the order
/// given.
pub fn kinds<'a>(rule: &Rule, kinds: impl IntoIterator<Item = &'a KindName>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    kinds
        .into_iter()
        .filter(|k| rule.covers_resource(&k.resource, &k.aliases))
        .filter(|k| seen.insert(k.resource.clone()))
        .map(|k| k.resource.clone())
        .collect()
}

/// For patterns that match nothing: patterns are globs, so a plain word matches only that
/// exact name. The hint names the first pattern without a `*`, if one has none.
pub fn glob_hint(patterns: &[String]) -> Option<String> {
    let word =
        patterns.iter().map(|p| p.trim()).find(|p| !p.is_empty() && !p.contains('*') && !is_protected_selector(p))?;
    Some(format!("patterns are globs: `*{word}*` matches names containing {word}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{Mode, PROTECTED};

    fn rule(namespaces: &[&str], resources: &[&str]) -> Rule {
        Rule {
            namespaces: namespaces.iter().map(ToString::to_string).collect(),
            resources: resources.iter().map(ToString::to_string).collect(),
            ..Rule::default()
        }
    }

    fn kind(resource: &str, aliases: &[&str]) -> KindName {
        KindName { resource: resource.into(), aliases: aliases.iter().map(ToString::to_string).collect() }
    }

    #[test]
    fn a_plain_word_matches_only_that_name() {
        let known = vec![("c".to_string(), vec!["staging".to_string(), "app-staging".to_string(), "prod".into()])];
        let r = rule(&["staging"], &[]);
        let found = namespaces(&r, known.iter().map(|(c, n)| (c, n.as_slice())));
        assert_eq!(found, [("c".to_string(), "staging".to_string())]);
        let r = rule(&[" *Staging* "], &[]);
        assert_eq!(namespaces(&r, known.iter().map(|(c, n)| (c, n.as_slice()))).len(), 2);
        let r = rule(&["stagin"], &[]);
        assert!(namespaces(&r, known.iter().map(|(c, n)| (c, n.as_slice()))).is_empty());
        assert_eq!(
            glob_hint(&r.namespaces).as_deref(),
            Some("patterns are globs: `*stagin*` matches names containing stagin")
        );
        assert_eq!(glob_hint(&["team-*".into(), PROTECTED.into()]), None);
    }

    #[test]
    fn kinds_match_by_plural_kind_and_group() {
        let all = [
            kind("deployments.apps", &["deployments", "deployment"]),
            kind("pods", &["pods", "pod"]),
            kind("pods.metrics.k8s.io", &["pods", "podmetrics"]),
        ];
        assert_eq!(kinds(&rule(&[], &["Deployment"]), &all), ["deployments.apps"]);
        assert_eq!(kinds(&rule(&[], &["pods"]), &all), ["pods", "pods.metrics.k8s.io"]);
        assert_eq!(kinds(&rule(&[], &["*.k8s.io"]), &all), ["pods.metrics.k8s.io"]);
        // A rule made by approving a request covers the kind as named only.
        let approved = Rule { approved: true, effect: Mode::Allow, ..rule(&[], &["pods"]) };
        assert_eq!(kinds(&approved, &all), ["pods"]);
        // Each once, whichever contexts serve it.
        assert_eq!(kinds(&rule(&[], &["*"]), all.iter().chain(&all)).len(), 3);
    }

    #[test]
    fn protected_contexts_only_through_ask_and_deny() {
        let all = vec!["a".to_string(), "b".to_string()];
        let protected = vec!["b".to_string()];
        let mut r = Rule { contexts: vec![PROTECTED.into()], effect: Mode::Ask, ..Rule::default() };
        assert_eq!(contexts(&r, &all, &protected), [&"b".to_string()]);
        r.effect = Mode::Allow;
        assert!(contexts(&r, &all, &protected).is_empty());
    }
}

/// The previews decide what the engine decides: a context, namespace or kind is in the
/// preview exactly when `Policy::decide` lets the rule decide a request there.
#[cfg(test)]
mod properties {
    use super::*;
    use crate::policy::strategies::{rule, unprotected, value};
    use crate::policy::{Access, Mode, Policy, Verb};
    use proptest::prelude::*;

    /// The rule first, then an Allow of everything (so that an Ask rule covering a context
    /// only through `@protected` decides, as it does next to the rule that opens it). The
    /// rule decides a request exactly when it covers it.
    fn decided_by_rule(rule: &Rule, unprotected: &[String], a: &Access) -> bool {
        let all = vec!["*".to_string()];
        let open = Rule {
            effect: Mode::Allow,
            verbs: all.clone(),
            resources: all.clone(),
            namespaces: all.clone(),
            contexts: all.clone(),
            names: all,
            ..Rule::default()
        };
        let mut policy = Policy { rules: vec![rule.clone(), open], ..Policy::default() };
        policy.set_unprotected(unprotected.iter().cloned());
        policy.decide(a).rule == Some(0)
    }

    fn access(context: &str, resource: &KindName, namespace: &str) -> Access {
        Access {
            context: context.into(),
            verb: Verb::Get,
            resource: resource.resource.clone(),
            resource_aliases: resource.aliases.clone(),
            namespace: Some(namespace.into()),
            name: Some("x".into()),
            cluster_scoped: false,
        }
    }

    fn kind_name() -> impl Strategy<Value = KindName> {
        (value(), prop_oneof![Just(""), Just(".apps"), Just(".other.io")]).prop_map(|(plural, group)| KindName {
            resource: format!("{plural}{group}"),
            aliases: vec![plural.clone(), plural.trim_end_matches('s').to_lowercase()],
        })
    }

    proptest! {
        #[test]
        fn previews_agree_with_decide(
            mut rule in rule(),
            contexts_known in prop::collection::vec(value(), 1..4),
            namespaces_known in prop::collection::vec(value(), 1..4),
            kind in kind_name(),
            unprotected in unprotected(),
        ) {
            // Every verb, and any name: only the contexts, namespaces and resources differ.
            rule.verbs = vec!["*".into()];
            rule.names = vec!["*".into()];
            // Protected as the app reads them for the preview: every known context the
            // decisions don't count as unprotected (all of them when protection is unknown).
            let protected: Vec<String> =
                contexts_known.iter().filter(|c| !unprotected.contains(c)).cloned().collect();
            let matched = contexts(&rule, &contexts_known, &protected);
            let known: Vec<(&String, &[String])> = matched.iter().map(|c| (*c, namespaces_known.as_slice())).collect();
            let previewed = namespaces(&rule, known);
            let kinds_previewed = kinds(&rule, [&kind]);
            for c in &contexts_known {
                for ns in &namespaces_known {
                    let decided = decided_by_rule(&rule, &unprotected, &access(c, &kind, ns));
                    let shown = previewed.iter().any(|(on, name)| on == c && name == ns) && !kinds_previewed.is_empty();
                    prop_assert_eq!(decided, shown, "context {} namespace {} kind {:?}", c, ns, kind);
                }
            }
        }
    }
}
