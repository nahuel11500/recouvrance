//! RBAC reading: which rules a role grants, which subjects a binding names, who can
//! do something ("who can"), and what a ServiceAccount may do through its bindings.

use serde_json::Value;

/// Roles, ClusterRoles, RoleBindings and ClusterRoleBindings, as listed.
#[derive(Default, Clone)]
pub struct Snapshot {
    pub roles: Vec<Value>,
    pub cluster_roles: Vec<Value>,
    pub role_bindings: Vec<Value>,
    pub cluster_role_bindings: Vec<Value>,
    /// Lists that could not be loaded: ("ClusterRoleBindings", "forbidden"), so a missing
    /// list does not read as "nobody".
    pub errors: Vec<(&'static str, String)>,
}

impl Snapshot {
    /// "Could not list ClusterRoleBindings (forbidden), …", or None when every list loaded.
    pub fn load_note(&self) -> Option<String> {
        let failed: Vec<String> = self.errors.iter().map(|(list, e)| format!("{list} ({e})")).collect();
        (!failed.is_empty()).then(|| format!("Could not list {}: this may be incomplete.", failed.join(", ")))
    }

    /// Whether neither RoleBindings nor ClusterRoleBindings could be listed.
    pub fn no_bindings(&self) -> bool {
        ["RoleBindings", "ClusterRoleBindings"].iter().all(|l| self.errors.iter().any(|(list, _)| list == l))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub subject_kind: String,
    pub subject: String,
    pub subject_ns: Option<String>,
    /// "RoleBinding ns/name" or "ClusterRoleBinding name".
    pub binding: String,
    pub role: String,
    /// Namespace the grant applies in; None = every namespace.
    pub scope: Option<String>,
    /// Only for these object names.
    pub names: Vec<String>,
}

fn strs(v: &Value, key: &str) -> Vec<String> {
    v[key].as_array().map_or_default(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
}

/// Whether one PolicyRule allows `verb` on `group`/`resource` (resource may be `pods/log`).
pub fn rule_allows(rule: &Value, verb: &str, group: &str, resource: &str) -> bool {
    let verbs = strs(rule, "verbs");
    let groups = strs(rule, "apiGroups");
    let resources = strs(rule, "resources");
    let sub = resource.split_once('/').map(|(_, s)| s);
    // Like the API server: "*", the exact resource, or "*/sub"; "pods/*" matches nothing.
    verbs.iter().any(|v| v == "*" || v == verb)
        && groups.iter().any(|g| g == "*" || g == group)
        && resources.iter().any(|r| r == "*" || r == resource || sub.is_some_and(|s| *r == format!("*/{s}")))
}

fn role_rules<'a>(snap: &'a Snapshot, binding: &Value) -> Option<(&'a Value, String)> {
    let kind = binding.pointer("/roleRef/kind").and_then(Value::as_str)?;
    let name = binding.pointer("/roleRef/name").and_then(Value::as_str)?;
    let ns = binding.pointer("/metadata/namespace").and_then(Value::as_str);
    let found = if kind == "ClusterRole" {
        snap.cluster_roles.iter().find(|r| r.pointer("/metadata/name").and_then(Value::as_str) == Some(name))
    } else {
        snap.roles.iter().find(|r| {
            r.pointer("/metadata/name").and_then(Value::as_str) == Some(name)
                && r.pointer("/metadata/namespace").and_then(Value::as_str) == ns
        })
    }?;
    Some((found, format!("{kind} {name}")))
}

fn binding_label(b: &Value) -> String {
    let name = b.pointer("/metadata/name").and_then(Value::as_str).unwrap_or("?");
    match b.pointer("/metadata/namespace").and_then(Value::as_str) {
        Some(ns) => format!("RoleBinding {ns}/{name}"),
        None => format!("ClusterRoleBinding {name}"),
    }
}

/// Every subject allowed `verb` on `group`/`resource` in `namespace` (None: cluster-wide only).
pub fn who_can(snap: &Snapshot, verb: &str, group: &str, resource: &str, namespace: Option<&str>) -> Vec<Grant> {
    let mut out = Vec::new();
    let bindings = snap.cluster_role_bindings.iter().chain(
        snap.role_bindings
            .iter()
            .filter(|b| namespace.is_some() && b.pointer("/metadata/namespace").and_then(Value::as_str) == namespace),
    );
    // A create (of an object, not a subresource such as `pods/exec`) or a deletecollection
    // names no object, and the API server never matches a rule with resourceNames to it.
    let unnamed = verb == "deletecollection" || (verb == "create" && !resource.contains('/'));
    for b in bindings {
        let Some((role, role_label)) = role_rules(snap, b) else { continue };
        let matching: Vec<&Value> = role["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| rule_allows(r, verb, group, resource) && (!unnamed || strs(r, "resourceNames").is_empty()))
            .collect();
        if matching.is_empty() {
            continue;
        }
        let names: Vec<String> = if matching.iter().any(|r| strs(r, "resourceNames").is_empty()) {
            Vec::new()
        } else {
            matching.iter().flat_map(|r| strs(r, "resourceNames")).collect()
        };
        for s in b["subjects"].as_array().into_iter().flatten() {
            out.push(Grant {
                subject_kind: s["kind"].as_str().unwrap_or("?").to_string(),
                subject: s["name"].as_str().unwrap_or("?").to_string(),
                subject_ns: s["namespace"].as_str().map(String::from),
                binding: binding_label(b),
                role: role_label.clone(),
                scope: b.pointer("/metadata/namespace").and_then(Value::as_str).map(String::from),
                names: names.clone(),
            });
        }
    }
    out.sort_by(|a, b| {
        (a.subject_kind.as_str(), a.subject.as_str()).cmp(&(b.subject_kind.as_str(), b.subject.as_str()))
    });
    out
}

/// Whether a binding subject covers a ServiceAccount (directly or by its groups).
pub fn names_service_account(subject: &Value, ns: &str, name: &str) -> bool {
    match subject["kind"].as_str() {
        Some("ServiceAccount") => subject["name"] == name && subject["namespace"].as_str() == Some(ns),
        Some("Group") => {
            matches!(subject["name"].as_str(), Some(g) if g == "system:serviceaccounts" || g == format!("system:serviceaccounts:{ns}") || g == "system:authenticated")
        }
        Some("User") => subject["name"].as_str() == Some(&format!("system:serviceaccount:{ns}:{name}")),
        _ => false,
    }
}

/// The bindings that apply to a ServiceAccount, with their role and its rules.
pub fn service_account_grants(
    snap: &Snapshot,
    ns: &str,
    name: &str,
) -> Vec<(String, String, Option<String>, Vec<Value>)> {
    let mut out = Vec::new();
    for b in snap.cluster_role_bindings.iter().chain(snap.role_bindings.iter()) {
        let applies = b["subjects"].as_array().into_iter().flatten().any(|s| names_service_account(s, ns, name));
        if !applies {
            continue;
        }
        let rules = role_rules(snap, b).map_or_default(|(r, _)| r["rules"].as_array().cloned().unwrap_or_default());
        let role = format!(
            "{} {}",
            b.pointer("/roleRef/kind").and_then(Value::as_str).unwrap_or("?"),
            b.pointer("/roleRef/name").and_then(Value::as_str).unwrap_or("?")
        );
        out.push((
            binding_label(b),
            role,
            b.pointer("/metadata/namespace").and_then(Value::as_str).map(String::from),
            rules,
        ));
    }
    out
}

/// Bindings that point at a role.
pub fn bindings_of(snap: &Snapshot, kind: &str, name: &str, ns: Option<&str>) -> Vec<Value> {
    snap.cluster_role_bindings
        .iter()
        .chain(snap.role_bindings.iter())
        .filter(|b| {
            b.pointer("/roleRef/kind").and_then(Value::as_str) == Some(kind)
                && b.pointer("/roleRef/name").and_then(Value::as_str) == Some(name)
                && (kind == "ClusterRole" || b.pointer("/metadata/namespace").and_then(Value::as_str) == ns)
        })
        .cloned()
        .collect()
}

/// Subresources: what can follow `resource.group/` (as opposed to `group/resource`).
const SUBRESOURCES: [&str; 14] = [
    "status",
    "scale",
    "log",
    "exec",
    "attach",
    "portforward",
    "proxy",
    "eviction",
    "binding",
    "ephemeralcontainers",
    "resize",
    "token",
    "approval",
    "finalize",
];

/// "deployments.apps" / "pods/log" / "deployments.apps/scale" / "apps/deployments" →
/// (group, resource).
pub fn split_resource(text: &str) -> (String, String) {
    let t = text.trim();
    // "apps/deployments", "cert-manager.io/certificates": group first. A subresource
    // after the slash means `resource.group/sub` ("deployments.apps/scale").
    if let Some((g, r)) = t.split_once('/')
        && !SUBRESOURCES.contains(&r)
        && (g.contains('.') || matches!(g, "apps" | "batch" | "policy" | "autoscaling"))
    {
        return (g.to_string(), r.to_string());
    }
    let (res, sub) = match t.split_once('/') {
        Some((r, s)) => (r, Some(s)),
        None => (t, None),
    };
    let (base, group) = res.split_once('.').unwrap_or((res, ""));
    (group.to_string(), sub.map_or_else(|| base.to_string(), |s| format!("{base}/{s}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snap() -> Snapshot {
        Snapshot {
            roles: vec![
                json!({"metadata": {"name": "pod-reader", "namespace": "demo"}, "rules": [{"apiGroups": [""], "resources": ["pods", "pods/log"], "verbs": ["get", "list"]}]}),
            ],
            cluster_roles: vec![
                json!({"metadata": {"name": "admin-ish"}, "rules": [{"apiGroups": ["*"], "resources": ["*"], "verbs": ["*"]}]}),
            ],
            role_bindings: vec![
                json!({"metadata": {"name": "rb", "namespace": "demo"}, "roleRef": {"kind": "Role", "name": "pod-reader"}, "subjects": [{"kind": "ServiceAccount", "name": "deployer", "namespace": "demo"}]}),
            ],
            cluster_role_bindings: vec![
                json!({"metadata": {"name": "ops"}, "roleRef": {"kind": "ClusterRole", "name": "admin-ish"}, "subjects": [{"kind": "Group", "name": "ops"}]}),
            ],
            errors: Vec::new(),
        }
    }

    #[test]
    fn failed_lists_are_said() {
        let mut s = snap();
        assert_eq!(s.load_note(), None);
        assert!(!s.no_bindings());
        // A namespace admin: cluster-wide lists are forbidden, the namespace's still answer.
        s.errors = vec![("ClusterRoles", "forbidden".into()), ("ClusterRoleBindings", "forbidden".into())];
        assert!(!s.no_bindings());
        assert_eq!(
            s.load_note().as_deref(),
            Some("Could not list ClusterRoles (forbidden), ClusterRoleBindings (forbidden): this may be incomplete.")
        );
        s.errors.push(("RoleBindings", "forbidden".into()));
        assert!(s.no_bindings());
    }

    #[test]
    fn who() {
        let s = snap();
        let g = who_can(&s, "get", "", "pods/log", Some("demo"));
        assert_eq!(g.len(), 2);
        assert!(g.iter().any(|x| x.subject == "deployer" && x.scope.as_deref() == Some("demo")));
        let g = who_can(&s, "delete", "", "pods", Some("demo"));
        assert_eq!(g.iter().map(|x| x.subject.as_str()).collect::<Vec<_>>(), ["ops"]);
        assert_eq!(service_account_grants(&s, "demo", "deployer").len(), 1);
        assert_eq!(bindings_of(&s, "Role", "pod-reader", Some("demo")).len(), 1);
        assert_eq!(split_resource("deployments.apps"), ("apps".into(), "deployments".into()));
        assert_eq!(split_resource("pods/log"), (String::new(), "pods/log".into()));
    }

    /// A RoleBinding grants only in its own namespace: not in another one, and not in a
    /// cluster-wide question. Each grant names its binding and role.
    #[test]
    fn role_bindings_grant_in_their_namespace_only() {
        let s = snap();
        let grants = |ns: Option<&str>| {
            who_can(&s, "get", "", "pods", ns).into_iter().map(|g| (g.subject, g.binding, g.role)).collect::<Vec<_>>()
        };
        let ops = ("ops".to_string(), "ClusterRoleBinding ops".to_string(), "ClusterRole admin-ish".to_string());
        assert_eq!(grants(None), std::slice::from_ref(&ops));
        assert_eq!(grants(Some("other")), std::slice::from_ref(&ops));
        assert_eq!(
            grants(Some("demo")),
            [ops, ("deployer".into(), "RoleBinding demo/rb".into(), "Role pod-reader".into())]
        );
    }

    /// A ServiceAccount is named by itself, by its username, and by the groups every
    /// ServiceAccount (of its namespace) is in; never by another's.
    #[test]
    fn subjects_that_name_a_service_account() {
        let names = |kind: &str, name: &str, ns: Option<&str>| {
            let subject = json!({"kind": kind, "name": name, "namespace": ns});
            names_service_account(&subject, "demo", "deployer")
        };
        assert!(names("ServiceAccount", "deployer", Some("demo")));
        assert!(!names("ServiceAccount", "deployer", Some("other")));
        assert!(!names("ServiceAccount", "other", Some("demo")));
        assert!(names("User", "system:serviceaccount:demo:deployer", None));
        assert!(!names("User", "system:serviceaccount:other:deployer", None));
        assert!(!names("User", "deployer", None));
        for group in ["system:serviceaccounts", "system:serviceaccounts:demo", "system:authenticated"] {
            assert!(names("Group", group, None), "{group}");
        }
        assert!(!names("Group", "system:serviceaccounts:other", None));
        assert!(!names("Group", "deployer", None));
        assert!(!names("Robot", "deployer", Some("demo")));
    }

    /// The bindings that apply to a ServiceAccount, with their label, role, namespace and
    /// rules; none for a ServiceAccount nothing names.
    #[test]
    fn service_account_grants_list_what_applies() {
        let mut s = snap();
        assert!(service_account_grants(&s, "demo", "nobody").is_empty());
        assert!(service_account_grants(&s, "other", "deployer").is_empty());
        let grant = |binding: &str, role: &str, ns: Option<&str>, rules: &Value| {
            (binding.to_string(), role.to_string(), ns.map(String::from), rules.as_array().unwrap().clone())
        };
        let rules = &s.roles[0]["rules"].clone();
        assert_eq!(
            service_account_grants(&s, "demo", "deployer"),
            [grant("RoleBinding demo/rb", "Role pod-reader", Some("demo"), rules)]
        );
        // Through the group of every ServiceAccount, cluster-wide.
        s.cluster_role_bindings.push(json!({"metadata": {"name": "all-sa"}, "roleRef": {"kind": "ClusterRole", "name": "admin-ish"}, "subjects": [{"kind": "Group", "name": "system:serviceaccounts"}]}));
        let all = &s.cluster_roles[0]["rules"].clone();
        assert_eq!(
            service_account_grants(&s, "demo", "deployer"),
            [
                grant("ClusterRoleBinding all-sa", "ClusterRole admin-ish", None, all),
                grant("RoleBinding demo/rb", "Role pod-reader", Some("demo"), rules),
            ]
        );
    }

    /// The bindings of a role: same kind and name, and for a Role, the same namespace.
    #[test]
    fn bindings_of_a_role() {
        let s = snap();
        assert_eq!(bindings_of(&s, "Role", "pod-reader", Some("demo")), [s.role_bindings[0].clone()]);
        assert!(bindings_of(&s, "Role", "pod-reader", Some("other")).is_empty());
        assert!(bindings_of(&s, "Role", "admin-ish", Some("demo")).is_empty());
        assert_eq!(bindings_of(&s, "ClusterRole", "admin-ish", None), [s.cluster_role_bindings[0].clone()]);
        assert!(bindings_of(&s, "ClusterRole", "pod-reader", None).is_empty());
        assert!(bindings_of(&s, "ClusterRole", "nope", Some("demo")).is_empty());
    }

    /// A rule with resourceNames never matches a create or a deletecollection, which name
    /// no object; it does match a create on a subresource (`pods/exec` of one pod).
    #[test]
    fn resource_names_need_a_named_request() {
        let mut s = snap();
        s.roles.push(json!({"metadata": {"name": "one", "namespace": "demo"}, "rules": [
            {"apiGroups": [""], "resources": ["secrets", "pods/exec"], "verbs": ["create", "deletecollection", "get"], "resourceNames": ["x"]},
        ]}));
        s.role_bindings.push(json!({"metadata": {"name": "one", "namespace": "demo"}, "roleRef": {"kind": "Role", "name": "one"}, "subjects": [{"kind": "User", "name": "ann"}]}));
        let subjects = |verb: &str, resource: &str| {
            who_can(&s, verb, "", resource, Some("demo")).into_iter().map(|g| (g.subject, g.names)).collect::<Vec<_>>()
        };
        // Sorted by subject kind: the Group ops, then the User ann.
        assert_eq!(subjects("create", "secrets"), [("ops".to_string(), vec![])]);
        assert_eq!(subjects("deletecollection", "secrets"), [("ops".to_string(), vec![])]);
        assert_eq!(
            subjects("get", "secrets"),
            [("ops".to_string(), vec![]), ("ann".to_string(), vec!["x".to_string()])]
        );
        assert_eq!(
            subjects("create", "pods/exec"),
            [("ops".to_string(), vec![]), ("ann".to_string(), vec!["x".to_string()])]
        );
    }

    #[test]
    fn subresource_wildcards() {
        let rule = |r: &str| json!({"apiGroups": [""], "resources": [r], "verbs": ["create"]});
        assert!(rule_allows(&rule("*/exec"), "create", "", "pods/exec"));
        assert!(rule_allows(&rule("*"), "create", "", "pods/exec"));
        assert!(!rule_allows(&rule("pods/*"), "create", "", "pods/exec"));
        assert!(!rule_allows(&rule("pods"), "create", "", "pods/exec"));
        assert!(!rule_allows(&rule("*/exec"), "create", "", "pods"));
    }

    #[test]
    fn resources_with_groups_and_subresources() {
        assert_eq!(split_resource("deployments.apps/scale"), ("apps".into(), "deployments/scale".into()));
        assert_eq!(
            split_resource("certificates.cert-manager.io/status"),
            ("cert-manager.io".into(), "certificates/status".into())
        );
        assert_eq!(split_resource("apps/deployments"), ("apps".into(), "deployments".into()));
        assert_eq!(split_resource("cert-manager.io/certificates"), ("cert-manager.io".into(), "certificates".into()));
        assert_eq!(split_resource("networking.k8s.io/ingresses"), ("networking.k8s.io".into(), "ingresses".into()));
        assert_eq!(split_resource(" pods/exec "), (String::new(), "pods/exec".into()));
    }
}
