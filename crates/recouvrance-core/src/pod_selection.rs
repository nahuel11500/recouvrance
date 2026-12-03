//! Which pods an object selects (a Service, a PDB, a NetworkPolicy, a workload), the way
//! Kubernetes picks them: one place for the pages and the agents' tools.

/// A kind of object, by its API group and kind: what `pod_selection` needs to know of it.
pub trait KindOf {
    /// Whether this is `kind` of `group` (`""` for the core group).
    fn is(&self, group: &str, kind: &str) -> bool;
}

/// Which pods an object selects, as a list request would ask for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// None at all (no selector, an empty Service selector, an operator we can't read).
    Nothing,
    /// Every pod of the namespace.
    Everything,
    /// The pods matching this label selector.
    Labels(String),
}

impl Selection {
    /// The label selector to list with: `Some(None)` lists every pod, `None` lists none.
    pub fn list_selector(&self) -> Option<Option<String>> {
        match self {
            Self::Nothing => None,
            Self::Everything => Some(None),
            Self::Labels(s) => Some(Some(s.clone())),
        }
    }
}

/// A `LabelSelector` (`matchLabels` and `matchExpressions`) in the API server's selector syntax.
/// A missing or null selector selects nothing; an empty one everything when `empty_is_all`.
/// An operator this doesn't know selects nothing, rather than more than it should.
pub fn label_selection(selector: Option<&serde_json::Value>, empty_is_all: bool) -> Selection {
    let Some(selector) = selector.filter(|s| !s.is_null()) else { return Selection::Nothing };
    let mut parts: Vec<String> = selector
        .get("matchLabels")
        .and_then(|l| l.as_object())
        .into_iter()
        .flatten()
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
        .collect();
    for e in selector.get("matchExpressions").and_then(|e| e.as_array()).into_iter().flatten() {
        let key = e["key"].as_str().unwrap_or_default();
        let values: Vec<&str> =
            e["values"].as_array().map_or_default(|v| v.iter().filter_map(|x| x.as_str()).collect());
        parts.push(match e["operator"].as_str().unwrap_or_default() {
            "In" => format!("{key} in ({})", values.join(",")),
            "NotIn" => format!("{key} notin ({})", values.join(",")),
            "Exists" => key.to_string(),
            "DoesNotExist" => format!("!{key}"),
            _ => return Selection::Nothing,
        });
    }
    match parts.is_empty() {
        true if empty_is_all => Selection::Everything,
        true => Selection::Nothing,
        false => Selection::Labels(parts.join(",")),
    }
}

/// The pods an object stands for, the way Kubernetes picks them, in one place for the pages
/// and the agents' tools:
/// - a Service: its `spec.selector` labels; none when empty;
/// - a PodDisruptionBudget: none without a selector, all with `{}` (policy/v1);
/// - a NetworkPolicy: its `podSelector`, `{}` being every pod;
/// - a workload (Deployment, StatefulSet, DaemonSet, ReplicaSet, Job): its `spec.selector`.
pub fn pod_selection(kind: &impl KindOf, obj: &serde_json::Value) -> Selection {
    if kind.is("", "Service") {
        return service_selection(obj.pointer("/spec/selector"));
    }
    if kind.is("policy", "PodDisruptionBudget") {
        return label_selection(obj.pointer("/spec/selector"), true);
    }
    if kind.is("networking.k8s.io", "NetworkPolicy") {
        return label_selection(obj.pointer("/spec/podSelector"), true);
    }
    label_selection(obj.pointer("/spec/selector"), false)
}

/// Whether `obj` (a Service, PDB, NetworkPolicy or workload) selects a pod with these labels,
/// by the same rules as `pod_selection`: for objects listed already, without asking the
/// API server.
pub fn pod_selected(
    kind: &impl KindOf,
    obj: &serde_json::Value,
    labels: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    match pod_selection(kind, obj) {
        Selection::Nothing => false,
        Selection::Everything => true,
        Selection::Labels(_) if kind.is("", "Service") => {
            let selector = serde_json::json!({ "matchLabels": obj.pointer("/spec/selector") });
            selector_matches(&selector, labels)
        }
        Selection::Labels(_) => {
            let path =
                if kind.is("networking.k8s.io", "NetworkPolicy") { "/spec/podSelector" } else { "/spec/selector" };
            obj.pointer(path).is_some_and(|s| selector_matches(s, labels))
        }
    }
}

/// The pods a Service's `spec.selector` picks (`pod_selection`), from the selector alone: for
/// a Service read without the rest of its object.
pub fn service_selection(selector: Option<&serde_json::Value>) -> Selection {
    let labels = selector.cloned().map(|m| serde_json::json!({ "matchLabels": m }));
    label_selection(labels.as_ref(), false)
}

/// Whether a label selector (matchLabels + matchExpressions) selects these labels.
/// An empty selector selects everything.
pub fn selector_matches(selector: &serde_json::Value, labels: &serde_json::Map<String, serde_json::Value>) -> bool {
    let get = |k: &str| labels.get(k).and_then(|v| v.as_str());
    let ml = selector
        .get("matchLabels")
        .and_then(|l| l.as_object())
        .into_iter()
        .flatten()
        .all(|(k, v)| get(k) == v.as_str());
    let me = selector.get("matchExpressions").and_then(|e| e.as_array()).into_iter().flatten().all(|e| {
        let key = e["key"].as_str().unwrap_or_default();
        let values: Vec<&str> =
            e["values"].as_array().map_or_default(|v| v.iter().filter_map(|x| x.as_str()).collect());
        match e["operator"].as_str().unwrap_or_default() {
            "In" => get(key).is_some_and(|v| values.contains(&v)),
            "NotIn" => get(key).is_none_or(|v| !values.contains(&v)),
            "Exists" => get(key).is_some(),
            "DoesNotExist" => get(key).is_none(),
            _ => false,
        }
    });
    ml && me
}

#[cfg(test)]
mod tests {
    /// A kind by its group and name, for the tests.
    struct Kind(&'static str, &'static str);

    impl super::KindOf for Kind {
        fn is(&self, group: &str, kind: &str) -> bool {
            self.0 == group && self.1 == kind
        }
    }

    #[test]
    fn selectors() {
        let sel = serde_json::json!({"matchLabels": {"app": "web"}, "matchExpressions": [{"key": "tier", "operator": "In", "values": ["a", "b"]}, {"key": "canary", "operator": "DoesNotExist"}]});
        assert_eq!(
            super::label_selection(Some(&sel), false),
            super::Selection::Labels("app=web,tier in (a,b),!canary".into())
        );
        let labels = |v: serde_json::Value| v.as_object().unwrap().clone();
        assert!(super::selector_matches(&sel, &labels(serde_json::json!({"app": "web", "tier": "a"}))));
        assert!(!super::selector_matches(&sel, &labels(serde_json::json!({"app": "web", "tier": "c"}))));
        assert!(!super::selector_matches(&sel, &labels(serde_json::json!({"app": "web", "tier": "a", "canary": "1"}))));
        assert!(super::selector_matches(&serde_json::json!({}), &labels(serde_json::json!({"x": "y"}))));
    }

    /// The pods of each kind, as Kubernetes picks them; an operator we don't know selects
    /// none rather than more.
    #[test]
    fn which_pods_an_object_selects() {
        use super::{Selection, pod_selection};
        use serde_json::json;
        let kind = Kind;
        let pdb = kind("policy", "PodDisruptionBudget");
        assert_eq!(pod_selection(&pdb, &json!({"spec": {"minAvailable": 1}})), Selection::Nothing);
        assert_eq!(pod_selection(&pdb, &json!({"spec": {"selector": null}})), Selection::Nothing);
        assert_eq!(pod_selection(&pdb, &json!({"spec": {"selector": {}}})), Selection::Everything);
        let only_expressions =
            json!({"spec": {"selector": {"matchExpressions": [{"key": "app", "operator": "Exists"}]}}});
        assert_eq!(pod_selection(&pdb, &only_expressions), Selection::Labels("app".into()));
        let svc = kind("", "Service");
        assert_eq!(
            pod_selection(&svc, &json!({"spec": {"selector": {"app": "web"}}})),
            Selection::Labels("app=web".into())
        );
        assert_eq!(pod_selection(&svc, &json!({"spec": {"selector": {}}})), Selection::Nothing);
        assert_eq!(pod_selection(&svc, &json!({"spec": {}})), Selection::Nothing);
        let netpol = kind("networking.k8s.io", "NetworkPolicy");
        assert_eq!(pod_selection(&netpol, &json!({"spec": {"podSelector": {}}})), Selection::Everything);
        let deploy = kind("apps", "Deployment");
        let odd = json!({"spec": {"selector": {"matchLabels": {"app": "web"}, "matchExpressions": [{"key": "x", "operator": "Gt", "values": ["1"]}]}}});
        assert_eq!(pod_selection(&deploy, &odd), Selection::Nothing);
    }

    /// `pod_selected` on a pod's labels agrees with `pod_selection`: an empty Service selector
    /// picks nothing, an empty PDB or NetworkPolicy selector everything, an unknown operator
    /// nothing.
    #[test]
    fn a_listed_object_selects_a_pod_as_the_server_would() {
        use super::pod_selected;
        use serde_json::json;
        let kind = Kind;
        let labels = json!({"app": "web", "tier": "a"});
        let labels = labels.as_object().unwrap();
        let svc = kind("", "Service");
        assert!(pod_selected(&svc, &json!({"spec": {"selector": {"app": "web"}}}), labels));
        assert!(!pod_selected(&svc, &json!({"spec": {"selector": {"app": "db"}}}), labels));
        assert!(!pod_selected(&svc, &json!({"spec": {"selector": {}}}), labels));
        let pdb = kind("policy", "PodDisruptionBudget");
        assert!(pod_selected(&pdb, &json!({"spec": {"selector": {}}}), labels));
        assert!(!pod_selected(&pdb, &json!({"spec": {}}), labels));
        let netpol = kind("networking.k8s.io", "NetworkPolicy");
        let tier = json!({"spec": {"podSelector": {"matchExpressions": [{"key": "tier", "operator": "In", "values": ["a"]}]}}});
        assert!(pod_selected(&netpol, &tier, labels));
        let deploy = kind("apps", "Deployment");
        let odd = json!({"spec": {"selector": {"matchLabels": {"app": "web"}, "matchExpressions": [{"key": "x", "operator": "Gt", "values": ["1"]}]}}});
        assert!(!pod_selected(&deploy, &odd, labels));
    }
}
