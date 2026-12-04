//! What the current user may do (`SelfSubject` reviews) and RBAC listings.

use anyhow::Result;
use kube::Client;
use kube::api::Api;

use super::{Kind, ar_of, list_values, lists, run};

/// Whether the current user may do `verb` on this kind (and object), per the API server
/// (SelfSubjectAccessReview, like `kubectl auth can-i`). Errors count as allowed:
/// the server still decides when the action runs.
pub async fn can_i(
    client: Client,
    kind: Kind,
    verb: &str,
    ns: Option<String>,
    name: Option<String>,
    subresource: Option<&str>,
) -> bool {
    can_i_checked(client, kind, verb, ns, name, subresource).await.map_or(true, |(allowed, _)| allowed)
}

/// [`can_i`], with the review's error kept: whether allowed, and the server's reason.
pub async fn can_i_checked(
    client: Client,
    kind: Kind,
    verb: &str,
    ns: Option<String>,
    name: Option<String>,
    subresource: Option<&str>,
) -> Result<(bool, Option<String>)> {
    use k8s_openapi::api::authorization::v1::SelfSubjectAccessReview;
    let review = access_review(&kind, verb, ns, name, subresource);
    run(async move {
        let api: Api<SelfSubjectAccessReview> = Api::all(client);
        let r = api.create(&Default::default(), &review).await?;
        Ok(access_answer(r.status))
    })
    .await
}

/// The SelfSubjectAccessReview `can_i` sends: `verb` on this kind (and object), in `ns`
/// only for a namespaced kind.
fn access_review(
    kind: &Kind,
    verb: &str,
    ns: Option<String>,
    name: Option<String>,
    subresource: Option<&str>,
) -> k8s_openapi::api::authorization::v1::SelfSubjectAccessReview {
    use k8s_openapi::api::authorization::v1::{
        ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec,
    };
    SelfSubjectAccessReview {
        spec: SelfSubjectAccessReviewSpec {
            resource_attributes: Some(ResourceAttributes {
                group: Some(kind.ar.group.clone()),
                resource: Some(kind.ar.plural.clone()),
                subresource: subresource.map(String::from),
                verb: Some(verb.to_string()),
                namespace: if kind.namespaced { ns } else { None },
                name,
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Whether the review allows it, and the server's reason when it gave one. A review with
/// no status counts as allowed: the server still decides when the action runs.
fn access_answer(
    status: Option<k8s_openapi::api::authorization::v1::SubjectAccessReviewStatus>,
) -> (bool, Option<String>) {
    status.map_or((true, None), |s| (s.allowed, s.reason.filter(|r| !r.is_empty())))
}

/// (verbs, resources, resource names) per rule.
pub type Rules = Vec<(Vec<String>, Vec<String>, Vec<String>)>;

/// What the current user may do in a namespace (`kubectl auth can-i --list`): its rules,
/// and a note when the server says the list may be incomplete.
pub async fn my_rules(client: Client, ns: String) -> Result<(Rules, Option<String>)> {
    use k8s_openapi::api::authorization::v1::SelfSubjectRulesReview;
    run(async move {
        let review = rules_review(ns);
        let api: Api<SelfSubjectRulesReview> = Api::all(client);
        let r = api.create(&Default::default(), &review).await?;
        let status = r.status.unwrap_or_default();
        let note = incomplete_note(status.incomplete, status.evaluation_error.as_deref());
        let rules = status
            .resource_rules
            .into_iter()
            .map(|rule| {
                let groups = rule.api_groups.unwrap_or_default();
                let resources = rule_resources(&groups, rule.resources.unwrap_or_default());
                (rule.verbs, resources, rule.resource_names.unwrap_or_default())
            })
            .collect();
        Ok((rules, note))
    })
    .await
}

/// The SelfSubjectRulesReview `my_rules` sends, for `ns`.
fn rules_review(ns: String) -> k8s_openapi::api::authorization::v1::SelfSubjectRulesReview {
    use k8s_openapi::api::authorization::v1::{SelfSubjectRulesReview, SelfSubjectRulesReviewSpec};
    SelfSubjectRulesReview { spec: SelfSubjectRulesReviewSpec { namespace: Some(ns) }, ..Default::default() }
}

/// What to say when the rules review is not the whole answer: with a webhook or cloud IAM
/// authorizer (EKS access entries, GKE IAM), the server can only list what RBAC grants.
fn incomplete_note(incomplete: bool, evaluation_error: Option<&str>) -> Option<String> {
    let error = evaluation_error.filter(|e| !e.trim().is_empty());
    if !incomplete && error.is_none() {
        return None;
    }
    let note = "This list may be incomplete: the cluster may allow more than RBAC shows here.";
    Some(match error {
        Some(e) => format!("{note} ({})", e.trim()),
        None => note.to_string(),
    })
}

/// A rule's resources as `resource[.group]`: `pods` (core), `deployments.apps`,
/// `*` (every core resource), `*.*` (every resource in every group).
fn rule_resources(groups: &[String], resources: Vec<String>) -> Vec<String> {
    resources
        .into_iter()
        .flat_map(|res| {
            if groups.is_empty() {
                return vec![res];
            }
            groups.iter().map(|g| if g.is_empty() { res.clone() } else { format!("{res}.{g}") }).collect()
        })
        .collect()
}

/// Roles and bindings: those of `ns` (all namespaces when None) plus cluster-wide ones.
pub async fn rbac_snapshot(client: Client, ns: Option<String>) -> crate::rbac::Snapshot {
    use k8s_openapi::api::rbac::v1 as rbac;
    let (roles, cluster_roles, role_bindings, cluster_role_bindings) = futures::join!(
        list_values(client.clone(), ar_of::<rbac::Role>(), ns.clone(), None),
        list_values(client.clone(), ar_of::<rbac::ClusterRole>(), None, None),
        list_values(client.clone(), ar_of::<rbac::RoleBinding>(), ns, None),
        list_values(client, ar_of::<rbac::ClusterRoleBinding>(), None, None),
    );
    let mut errors = Vec::new();
    let mut keep = |list: &'static str, result: Result<Vec<serde_json::Value>>| {
        result.unwrap_or_else(|e| {
            errors.push((list, lists::load_error(&e)));
            Vec::new()
        })
    };
    let roles = keep("Roles", roles);
    let cluster_roles = keep("ClusterRoles", cluster_roles);
    let role_bindings = keep("RoleBindings", role_bindings);
    let cluster_role_bindings = keep("ClusterRoleBindings", cluster_role_bindings);
    crate::rbac::Snapshot { roles, cluster_roles, role_bindings, cluster_role_bindings, errors }
}

#[cfg(test)]
mod tests {
    use super::{access_answer, access_review, incomplete_note, rule_resources, rules_review};
    use crate::k8s::Kind;
    use k8s_openapi::api::authorization::v1::SubjectAccessReviewStatus;

    /// The review asks about the kind, verb, object and subresource asked, in the namespace
    /// asked only for a namespaced kind.
    #[test]
    fn access_review_asks_what_was_asked() {
        let deployments = Kind::fake("apps", "Deployment");
        let review = access_review(&deployments, "patch", Some("demo".into()), Some("web".into()), Some("scale"));
        let a = review.spec.resource_attributes.expect("resource attributes");
        assert_eq!(a.group.as_deref(), Some("apps"));
        assert_eq!(a.resource.as_deref(), Some("deployments"));
        assert_eq!(a.subresource.as_deref(), Some("scale"));
        assert_eq!(a.verb.as_deref(), Some("patch"));
        assert_eq!(a.namespace.as_deref(), Some("demo"));
        assert_eq!(a.name.as_deref(), Some("web"));

        let mut nodes = Kind::fake("", "Node");
        nodes.namespaced = false;
        let a = access_review(&nodes, "delete", Some("demo".into()), None, None).spec.resource_attributes.unwrap();
        assert_eq!((a.group.as_deref(), a.resource.as_deref()), (Some(""), Some("nodes")));
        assert_eq!((a.namespace, a.name, a.subresource), (None, None, None));
        assert_eq!(a.verb.as_deref(), Some("delete"));
    }

    /// A review without a status is allowed (the server still decides); an empty reason is none.
    #[test]
    fn access_answer_keeps_the_verdict_and_a_reason() {
        let status = |allowed: bool, reason: &str| {
            Some(SubjectAccessReviewStatus { allowed, reason: Some(reason.into()), ..Default::default() })
        };
        assert_eq!(access_answer(None), (true, None));
        assert_eq!(access_answer(status(false, "")), (false, None));
        assert_eq!(access_answer(status(true, "")), (true, None));
        assert_eq!(access_answer(status(false, "no rule")), (false, Some("no rule".into())));
        assert_eq!(access_answer(status(true, "bound to admin")), (true, Some("bound to admin".into())));
    }

    #[test]
    fn rules_review_asks_for_the_namespace() {
        assert_eq!(rules_review("demo".into()).spec.namespace.as_deref(), Some("demo"));
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn core_and_all_groups_stay_apart() {
        assert_eq!(rule_resources(&strings(&[""]), strings(&["*"])), ["*"]);
        assert_eq!(rule_resources(&strings(&["*"]), strings(&["*"])), ["*.*"]);
        assert_eq!(rule_resources(&strings(&["", "apps"]), strings(&["*"])), ["*", "*.apps"]);
        assert_eq!(rule_resources(&strings(&["*"]), strings(&["pods", "*/scale"])), ["pods.*", "*/scale.*"]);
    }

    #[test]
    fn incomplete_rules_are_said() {
        assert_eq!(incomplete_note(false, None), None);
        assert_eq!(incomplete_note(false, Some("")), None);
        let note = incomplete_note(true, None).unwrap();
        assert!(note.starts_with("This list may be incomplete"));
        let note = incomplete_note(false, Some("webhook authorizer does not support user rule resolution")).unwrap();
        assert!(note.ends_with("(webhook authorizer does not support user rule resolution)"));
    }
}
