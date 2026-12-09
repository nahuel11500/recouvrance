//! Whether a node satisfies a node selector the way the scheduler reads it (a
//! PersistentVolume's `spec.nodeAffinity.required`), and whether a volume is pinned to one node:
//! local volumes, TopoLVM, or any CSI driver's topology key.

use serde_json::{Map, Value};

/// A node, as a node selector sees it: its name (for `matchFields`) and its labels.
#[derive(Clone, Copy, Debug)]
pub struct Node<'a> {
    pub name: &'a str,
    pub labels: &'a Map<String, Value>,
}

impl<'a> Node<'a> {
    /// A node object's name and labels (none when it has none).
    pub fn of(node: &'a Value) -> Self {
        static NO_LABELS: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
        Self {
            name: node.pointer("/metadata/name").and_then(Value::as_str).unwrap_or_default(),
            labels: node.pointer("/metadata/labels").and_then(Value::as_object).unwrap_or(&NO_LABELS),
        }
    }

    fn label(&self, key: &str) -> Option<&'a str> {
        self.labels.get(key).and_then(Value::as_str)
    }
}

fn values(req: &Value) -> Vec<&str> {
    req.get("values")
        .and_then(Value::as_array)
        .map(|v| v.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Whether one requirement (`key`, `operator`, `values`) holds for a node's `value` of its key
/// (None: the node hasn't the key). `NotIn` and `DoesNotExist` hold without the key; `Gt` and
/// `Lt` compare one integer and need the key; an unknown operator never holds.
pub fn requirement_holds(req: &Value, value: Option<&str>) -> bool {
    let values = values(req);
    let number = || -> Option<(i64, i64)> {
        let [bound] = values.as_slice() else { return None };
        Some((value?.parse().ok()?, bound.parse().ok()?))
    };
    match req.get("operator").and_then(Value::as_str).unwrap_or_default() {
        "In" => value.is_some_and(|v| values.contains(&v)),
        "NotIn" => value.is_none_or(|v| !values.contains(&v)),
        "Exists" => value.is_some(),
        "DoesNotExist" => value.is_none(),
        "Gt" => number().is_some_and(|(v, bound)| v > bound),
        "Lt" => number().is_some_and(|(v, bound)| v < bound),
        _ => false,
    }
}

fn requirements<'a>(term: &'a Value, at: &str) -> &'a [Value] {
    term.get(at).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// The value a `matchFields` requirement reads: only `metadata.name` is a field.
fn field<'a>(node: &Node<'a>, key: &str) -> Option<&'a str> {
    (key == "metadata.name").then_some(node.name)
}

/// Whether a node selector term holds for `node`: all its `matchExpressions` (on labels) and
/// `matchFields` (on `metadata.name`). A term with neither selects no node.
pub fn term_holds(term: &Value, node: &Node) -> bool {
    let (exprs, fields) = (requirements(term, "matchExpressions"), requirements(term, "matchFields"));
    if exprs.is_empty() && fields.is_empty() {
        return false;
    }
    let key = |r: &Value| r.get("key").and_then(Value::as_str).unwrap_or_default().to_string();
    exprs.iter().all(|r| requirement_holds(r, node.label(&key(r))))
        && fields.iter().all(|r| requirement_holds(r, field(node, &key(r))))
}

/// Whether a node selector (`nodeSelectorTerms`) selects `node`: any of its terms holds. No
/// term selects no node.
pub fn selector_holds(selector: &Value, node: &Node) -> bool {
    requirements(selector, "nodeSelectorTerms").iter().any(|t| term_holds(t, node))
}

/// The node selector a PersistentVolume must be on (`spec.nodeAffinity.required`); None when it
/// has none: any node reaches it.
pub fn pv_selector(pv: &Value) -> Option<&Value> {
    pv.pointer("/spec/nodeAffinity/required").filter(|r| !r.is_null())
}

/// Whether a term names `node` itself: a requirement `In` its name (a label or `metadata.name`)
/// or its `kubernetes.io/hostname`. What tells a volume on one node from a zonal one when the
/// other nodes aren't known.
fn names_node(term: &Value, node: &Node) -> bool {
    let own = [Some(node.name), node.label("kubernetes.io/hostname")];
    requirements(term, "matchExpressions")
        .iter()
        .chain(requirements(term, "matchFields"))
        .filter(|r| r.get("operator").and_then(Value::as_str) == Some("In"))
        .any(|r| values(r).iter().any(|v| own.contains(&Some(*v))))
}

/// Whether a PersistentVolume is pinned to `node`: its node affinity selects that node and no
/// other of `others` (the cluster's other nodes). A volume of a zone or a region, which several
/// nodes reach, isn't; one with no affinity isn't either. When the other nodes aren't known
/// (None), the term that selects `node` must name it (`names_node`).
pub fn pinned(pv: &Value, node: &Node, others: Option<&[Node]>) -> bool {
    let Some(selector) = pv_selector(pv) else { return false };
    match others {
        Some(others) => {
            selector_holds(selector, node) && !others.iter().any(|o| o.name != node.name && selector_holds(selector, o))
        }
        None => requirements(selector, "nodeSelectorTerms").iter().any(|t| term_holds(t, node) && names_node(t, node)),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::{Map, Value, json};

    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), json!(v))).collect()
    }

    fn pv(terms: Value) -> Value {
        json!({ "spec": { "nodeAffinity": { "required": { "nodeSelectorTerms": terms } } } })
    }

    fn on(key: &str, value: &str) -> Value {
        pv(json!([{ "matchExpressions": [{ "key": key, "operator": "In", "values": [value] }] }]))
    }

    /// TopoLVM's and local volumes' keys name the node: pinned to it, not to its neighbour.
    #[test]
    fn a_local_volume_is_pinned_to_its_node() {
        let (l1, l2) = (
            labels(&[("kubernetes.io/hostname", "h1"), ("topology.topolvm.io/node", "n1"), ("zone", "a")]),
            labels(&[("kubernetes.io/hostname", "h2"), ("topology.topolvm.io/node", "n2"), ("zone", "a")]),
        );
        let (n1, n2) = (Node { name: "n1", labels: &l1 }, Node { name: "n2", labels: &l2 });
        for vol in [on("topology.topolvm.io/node", "n1"), on("kubernetes.io/hostname", "h1")] {
            assert!(pinned(&vol, &n1, Some(&[n2])), "{vol}");
            assert!(pinned(&vol, &n1, None), "{vol}");
            assert!(!pinned(&vol, &n2, Some(&[n1])), "{vol}");
            assert!(!pinned(&vol, &n2, None), "{vol}");
        }
        // By its name, as a field.
        let by_field = pv(json!([{ "matchFields": [{ "key": "metadata.name", "operator": "In", "values": ["n1"] }] }]));
        assert!(pinned(&by_field, &n1, Some(&[n2])) && pinned(&by_field, &n1, None));
        // A zone's volume is on every node of the zone: pinned to none, unless it's the only one.
        let zonal = on("zone", "a");
        assert!(!pinned(&zonal, &n1, Some(&[n2])) && !pinned(&zonal, &n1, None));
        assert!(pinned(&zonal, &n1, Some(&[])));
        // No affinity: any node reaches it.
        assert!(!pinned(&json!({ "spec": {} }), &n1, Some(&[])));
        assert!(!pinned(&json!({ "spec": { "nodeAffinity": { "required": null } } }), &n1, Some(&[])));
    }

    #[test]
    fn operators_read_as_the_scheduler_does() {
        let l = labels(&[("disk", "ssd"), ("gen", "10")]);
        let n = Node { name: "n1", labels: &l };
        let holds = |op: &str, key: &str, values: Value| {
            term_holds(&json!({ "matchExpressions": [{ "key": key, "operator": op, "values": values }] }), &n)
        };
        assert!(holds("In", "disk", json!(["ssd", "hdd"])));
        assert!(!holds("In", "nope", json!(["ssd"])));
        assert!(holds("NotIn", "disk", json!(["hdd"])) && holds("NotIn", "nope", json!(["hdd"])));
        assert!(holds("Exists", "disk", json!(null)) && !holds("Exists", "nope", json!(null)));
        assert!(holds("DoesNotExist", "nope", json!(null)) && !holds("DoesNotExist", "disk", json!(null)));
        assert!(holds("Gt", "gen", json!(["9"])) && !holds("Gt", "gen", json!(["10"])));
        assert!(holds("Lt", "gen", json!(["11"])) && !holds("Lt", "nope", json!(["11"])));
        assert!(!holds("Gt", "gen", json!(["1", "2"])) && !holds("Gt", "disk", json!(["1"])));
        assert!(!holds("Near", "disk", json!(["ssd"])));
        // An empty term, or no term, selects nothing.
        assert!(!term_holds(&json!({}), &n));
        assert!(!selector_holds(&json!({ "nodeSelectorTerms": [] }), &n));
        assert!(!selector_holds(&json!({ "nodeSelectorTerms": [{}] }), &n));
    }

    const KEYS: [&str; 4] = ["zone", "host", "disk", "gen"];
    const VALUES: [&str; 4] = ["a", "b", "1", "10"];

    fn node_labels() -> impl Strategy<Value = Map<String, Value>> {
        prop::collection::btree_map(prop::sample::select(KEYS.to_vec()), prop::sample::select(VALUES.to_vec()), 0..4)
            .prop_map(|m| m.into_iter().map(|(k, v)| (k.to_string(), json!(v))).collect())
    }

    fn requirement() -> impl Strategy<Value = Value> {
        (
            prop::sample::select(vec!["zone", "host", "disk", "gen", "missing"]),
            prop::sample::select(vec!["In", "NotIn", "Exists", "DoesNotExist", "Gt", "Lt", "Near"]),
            prop::sample::subsequence(VALUES.to_vec(), 0..=2),
        )
            .prop_map(|(key, op, values)| json!({ "key": key, "operator": op, "values": values }))
    }

    fn term() -> impl Strategy<Value = Value> {
        (prop::collection::vec(requirement(), 0..3), prop::option::of(prop::sample::select(vec!["n0", "n1"]))).prop_map(
            |(exprs, field)| {
                let fields: Vec<Value> = field
                    .into_iter()
                    .map(|n| json!({ "key": "metadata.name", "operator": "In", "values": [n] }))
                    .collect();
                json!({ "matchExpressions": exprs, "matchFields": fields })
            },
        )
    }

    proptest! {
        /// Each operator against hand-built nodes: `In` and `NotIn` are opposites, so are
        /// `Exists` and `DoesNotExist`; `In` needs the key, `Gt` and `Lt` too and never both
        /// hold.
        #[test]
        fn a_requirement_s_verdict(l in node_labels(), key in prop::sample::select(vec!["zone", "gen", "missing"]),
            values in prop::sample::subsequence(VALUES.to_vec(), 0..=2)) {
            let value = l.get(key).and_then(Value::as_str);
            let with = |op: &str| requirement_holds(&json!({ "key": key, "operator": op, "values": values }), value);
            prop_assert_eq!(with("In"), value.is_some_and(|v| values.contains(&v)));
            prop_assert_eq!(with("NotIn"), !with("In"));
            prop_assert_eq!(with("Exists"), value.is_some());
            prop_assert_eq!(with("DoesNotExist"), value.is_none());
            prop_assert!(!(with("Gt") && with("Lt")));
            if value.is_none() {
                prop_assert!(!with("Gt") && !with("Lt"));
            }
        }

        /// A term holds when each of its requirements holds alone, and has at least one; a
        /// selector when any of its terms holds.
        #[test]
        fn terms_and_their_requirements_and_selectors_or_their_terms(
            l in node_labels(), name in prop::sample::select(vec!["n0", "n1"]),
            terms in prop::collection::vec(term(), 0..3),
        ) {
            let node = Node { name, labels: &l };
            for t in &terms {
                let alone: Vec<bool> = ["matchExpressions", "matchFields"]
                    .iter()
                    .flat_map(|at| requirements(t, at).iter().map(move |r| json!({ (*at): [r] })))
                    .map(|single| term_holds(&single, &node))
                    .collect();
                prop_assert_eq!(term_holds(t, &node), !alone.is_empty() && alone.iter().all(|b| *b));
            }
            let selector = json!({ "nodeSelectorTerms": terms });
            prop_assert_eq!(selector_holds(&selector, &node), terms.iter().any(|t| term_holds(t, &node)));
        }

        /// Pinned is selected by this node and by no other one: a twin of the node (same labels,
        /// another name) unpins a volume chosen by labels alone.
        #[test]
        fn pinned_is_this_node_alone(
            l in node_labels(), others in prop::collection::vec(node_labels(), 0..3),
            terms in prop::collection::vec(term(), 1..3),
        ) {
            let vol = pv(json!(terms));
            let node = Node { name: "n1", labels: &l };
            let names: Vec<String> = (0..others.len()).map(|i| format!("o{i}")).collect();
            let others: Vec<Node> = others.iter().zip(&names).map(|(l, n)| Node { name: n, labels: l }).collect();
            let selector = pv_selector(&vol).unwrap();
            prop_assert_eq!(
                pinned(&vol, &node, Some(&others)),
                selector_holds(selector, &node) && !others.iter().any(|o| selector_holds(selector, o))
            );
            let by_labels = terms.iter().all(|t| requirements(t, "matchFields").is_empty());
            let mut with_twin = others.clone();
            with_twin.push(Node { name: "twin", labels: &l });
            if by_labels {
                prop_assert!(!pinned(&vol, &node, Some(&with_twin)));
            }
            // Without the other nodes, pinned only by a term that names the node.
            if pinned(&vol, &node, None) {
                prop_assert!(selector_holds(selector, &node));
            }
        }
    }
}
