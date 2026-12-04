//! MCP tools that read: contexts, types, resources, events, describe, top, search, logs, certificates, reachability, problems, usage history.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use http::request::Parts;
use rmcp::handler::server::tool::Extension;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use serde_json::json;

use super::logs_tools::{containers_note, log_containers};
use super::{
    CertParams, CheckAccessParams, ContextParam, EventsParams, HistoryParams, KubeMcp, ListParams, LogsParams,
    MAX_LOG_BYTES, ObjectParams, PlannedRequest, ProblemsParams, ReachParams, SearchParams, TopParams, access_for,
    access_verdict, context_refusal, describe, dry_run_tools, format_table, get_named, is_secret_object, list_verdict,
    problem_visible, require_ns, visible,
};
use crate::k8s;
use crate::k8s::lane::Lane;
use crate::k8s::{Kind, ObjectRef};
use crate::mcp::{Mode, PROTECTED, Policy, Verb};
use crate::problems::argo_apps;
use crate::problems::shared::{self, Fresh};
use crate::reachability;

#[tool_router(router = read_tools, vis = "pub(super)")]
impl KubeMcp {
    #[tool(
        description = "Explain what you are allowed to do: your access rules (effect, verbs, resources, namespaces, contexts, names) and limits. Read this first to avoid denied calls.",
        annotations(read_only_hint = true)
    )]
    async fn my_permissions(&self, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let call = self.begin(&parts, "my_permissions", json!({}))?;
        let out = permissions(call.policy(), dry_run_tools());
        call.finish(Ok(out))
    }

    #[tool(
        description = "Check calls you plan against your rules without making them: for each request (context, verb, kind, namespace, name), whether it is allowed, needs the user's approval or is denied, the rule that decides, and for a denial whether it is final (a Deny rule) or the rule the user could add. Use it before a task that needs several calls, to tell the user up front what to approve or grant. The verb is the rules' verb, not the tool: set_image, rollout_undo, rollout_pause, rollout_resume and patch_resource need patch; rollout_restart restart; apply_manifest apply on each object; trigger_cronjob get on the CronJob and apply on its Job; cordon_node, uncordon_node and drain_node drain on the node; evict_pod delete on the pod; refresh_external_secret refresh on the ExternalSecret; exec_command, debug_pod and browse_files exec on the pod; port_forward forward; get_logs logs; gitops refresh (refresh, hard_refresh), sync (sync, reconcile, terminate, rollback) or suspend (suspend, resume) on the object, and get for diagnose; gitops, wait_for, argocd_apps and argocd_diff on an Argo CD Application: its verb on applications.argoproj.io where it deploys (each context reaching its destination, its destination namespace), never the Argo CD server.",
        annotations(read_only_hint = true)
    )]
    async fn check_access(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<CheckAccessParams>,
    ) -> Result<String, String> {
        let call = self.begin(&parts, "check_access", json!({"requests": &p.requests}))?;
        if p.requests.is_empty() || p.requests.len() > MAX_CHECKS {
            return Err(call.fail(format!("pass 1 to {MAX_CHECKS} requests")));
        }
        let headless = self.hub.headless();
        // A context that doesn't answer is tried once per call, and fails only its own requests.
        let mut unreachable: HashMap<String, String> = HashMap::new();
        let (mut allowed, mut ask, mut denied) = (0, 0, 0);
        let mut lines = Vec::new();
        for (i, r) in p.requests.iter().enumerate() {
            let line = match self.check_one(call.policy(), r, headless, &mut unreachable).await {
                Ok((mode, line)) => {
                    match mode {
                        Mode::Allow => allowed += 1,
                        Mode::Ask => ask += 1,
                        Mode::Deny => denied += 1,
                    }
                    line
                }
                Err(e) => format!("{}: could not check: {e}", planned(r)),
            };
            lines.push(format!("{}. {line}", i + 1));
        }
        lines.push(format!("\n{allowed} allowed, {ask} needing approval, {denied} denied."));
        call.finish(Ok(lines.join("\n")))
    }

    #[tool(description = "List the Kubernetes contexts (clusters) you may access.", annotations(read_only_hint = true))]
    pub(super) async fn list_contexts(&self, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let call = self.begin(&parts, "list_contexts", json!({}))?;
        // A kubeconfig that can't be read is not "no rules": say what failed.
        let contexts = match k8s::load_contexts() {
            Ok(c) => c.names,
            Err(e) => return call.finish(Err(e.context("reading the kubeconfig"))),
        };
        // The contexts a call may use: the same check as when one connects.
        let names: Vec<String> = contexts.into_iter().filter(|c| call.policy().context_allowed(c)).collect();
        call.finish(Ok(if names.is_empty() {
            "No contexts are allowed for this agent. Ask the user to add rules in Recouvrance.".into()
        } else {
            names.join("\n")
        }))
    }

    #[tool(
        description = "List the resource types available in a context that you may read, with their names for the `kind` parameter.",
        annotations(read_only_hint = true)
    )]
    async fn list_resource_types(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<ContextParam>,
    ) -> Result<String, String> {
        let call = self.begin(&parts, "list_resource_types", json!({"context": p.context}))?;
        let kinds = match self.hub.client(&p.context).await {
            Ok((_, kinds)) => kinds,
            Err(e) => return call.finish(Err(e)),
        };
        let rows: Vec<Vec<String>> = kinds
            .iter()
            .filter(|k| list_verdict(call.policy(), k, &p.context) != Mode::Deny)
            .map(|k| vec![k.kubectl_name(), k.ar.kind.clone(), k.ar.api_version.clone(), k.namespaced.to_string()])
            .collect();
        if rows.is_empty() {
            return Err(call.deny(format!("nothing is readable in context {:?}", p.context)));
        }
        call.finish(Ok(format_table(&["NAME", "KIND", "APIVERSION", "NAMESPACED"], &rows)))
    }

    #[tool(
        description = "List resources like `kubectl get`: a table with the same columns kubectl prints.",
        annotations(read_only_hint = true)
    )]
    async fn list_resources(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<ListParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "kind": p.kind, "namespace": p.namespace,
            "label_selector": p.label_selector, "field_selector": p.field_selector});
        let mut call = self.begin(&parts, "list_resources", args)?;
        let (client, kind) = self.kind(&call, &p.context, &p.kind).await?;
        let access = access_for(&kind, &p.context, Verb::List, p.namespace.clone(), None);
        // A cluster-scoped kind is in no namespace, not in all of them.
        self.authorize_list(&mut call, &access, kind.namespaced && p.namespace.is_none()).await?;
        let (defs, rows) = match k8s::list_table(
            client,
            kind.clone(),
            p.namespace.clone(),
            p.label_selector,
            p.field_selector,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return call.finish(Err(e)),
        };
        // Rows are filtered by the same rules, per namespace and name.
        let out = list_output(
            &defs,
            &rows,
            kind.namespaced && p.namespace.is_none(),
            p.wide.unwrap_or(false),
            call.policy().max_rows as usize,
            |r| call.may_see(&access_for(&kind, &p.context, Verb::List, r.namespace.clone(), Some(r.name.clone()))),
        );
        call.finish(Ok(out))
    }

    #[tool(
        description = "Get one resource as YAML, like `kubectl get -o yaml` (managedFields removed; Secret values masked unless you may reveal them).",
        annotations(read_only_hint = true)
    )]
    async fn get_resource(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<ObjectParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "kind": p.kind, "name": p.name, "namespace": p.namespace});
        let mut call = self.begin(&parts, "get_resource", args)?;
        let (client, kind) = self.kind(&call, &p.context, &p.kind).await?;
        require_ns(&call, &kind, p.namespace.as_deref())?;
        let access = access_for(&kind, &p.context, Verb::Get, p.namespace.clone(), Some(p.name.clone()));
        self.authorize(&mut call, &access).await?;
        let reveal = kind.is("", "Secret") && {
            let a = access_for(&kind, &p.context, Verb::Reveal, p.namespace.clone(), Some(p.name.clone()));
            call.policy().decide(&a).mode == Mode::Allow
        };
        let value = match get_named(&client, &kind, p.namespace.as_deref(), &p.name, false).await {
            Ok(v) => v,
            Err(e) => return call.finish(Err(e)),
        };
        // Masking follows what came back, not only what was asked for.
        let secret = kind.is("", "Secret") || is_secret_object(&value);
        if secret && reveal {
            call.revealing(format!("Secret {}/{}", p.namespace.as_deref().unwrap_or_default(), p.name));
        }
        call.finish(k8s::to_yaml(&value, secret, reveal))
    }

    #[tool(
        description = "List Kubernetes events, newest first, optionally about one object.",
        annotations(read_only_hint = true)
    )]
    async fn get_events(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<EventsParams>,
    ) -> Result<String, String> {
        let args =
            json!({"context": p.context, "namespace": p.namespace, "name": p.name, "object_kind": p.object_kind});
        let mut call = self.begin(&parts, "get_events", args)?;
        let (client, kind) = self.kind(&call, &p.context, "events").await?;
        let access = access_for(&kind, &p.context, Verb::List, p.namespace.clone(), None);
        self.authorize_list(&mut call, &access, p.namespace.is_none()).await?;
        let mut fields = Vec::new();
        if let Some(n) = &p.name {
            fields.push(format!("involvedObject.name={n}"));
        }
        if let Some(k) = &p.object_kind {
            fields.push(format!("involvedObject.kind={k}"));
        }
        let selector = (!fields.is_empty()).then(|| fields.join(","));
        let (defs, mut rows) = match k8s::list_table(client, kind.clone(), p.namespace.clone(), None, selector).await {
            Ok(r) => r,
            Err(e) => return call.finish(Err(e)),
        };
        rows.retain(|r| {
            call.may_see(&access_for(&kind, &p.context, Verb::List, r.namespace.clone(), Some(r.name.clone())))
        });
        // Newest first by when they last happened (an event that keeps repeating was created
        // long ago), as the server's Last Seen column says.
        let last_seen = defs.iter().position(|d| d.name == "Last Seen");
        let ago = |r: &k8s::Row| last_seen.and_then(|i| r.cells.get(i)).and_then(|c| k8s::age_seconds(c));
        rows.sort_by_key(|r| (ago(r).unwrap_or(i64::MAX), std::cmp::Reverse(r.created)));
        let max = call.policy().max_rows as usize;
        let cols: Vec<usize> = (0..defs.len()).filter(|&i| defs[i].priority == 0).collect();
        let mut headers = vec!["NAMESPACE".to_string()];
        headers.extend(cols.iter().map(|&i| defs[i].name.to_uppercase()));
        let table_rows: Vec<Vec<String>> = rows
            .iter()
            .take(max)
            .map(|r| {
                let mut row = vec![r.namespace.clone().unwrap_or_default()];
                row.extend(cols.iter().map(|&i| r.cells.get(i).cloned().unwrap_or_default()));
                row
            })
            .collect();
        if table_rows.is_empty() {
            return call.finish(Ok("No events found.".into()));
        }
        let header_refs: Vec<&str> = headers.iter().map(String::as_str).collect();
        call.finish(Ok(format_table(&header_refs, &table_rows)))
    }

    #[tool(
        description = "Describe one object like `kubectl describe`: key fields, conditions, recent events, for workloads/services the pods behind it with their status and restarts, and the Argo CD Application that deployed it (by its tracking id or instance label; its sync and health read through Argo CD's API where your Allow rules let you get or list it where it deploys). Start here when investigating a problem.",
        annotations(read_only_hint = true)
    )]
    async fn describe_resource(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<ObjectParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "kind": p.kind, "name": p.name, "namespace": p.namespace});
        let mut call = self.begin(&parts, "describe_resource", args)?;
        let (client, kind) = self.kind(&call, &p.context, &p.kind).await?;
        require_ns(&call, &kind, p.namespace.as_deref())?;
        let access = access_for(&kind, &p.context, Verb::Get, p.namespace.clone(), Some(p.name.clone()));
        self.authorize(&mut call, &access).await?;
        let ns = if kind.namespaced { p.namespace.clone() } else { None };
        let obj = ObjectRef { kind: kind.clone(), name: p.name.clone(), namespace: ns.clone(), uid: String::new() };
        let value = match get_named(&client, &kind, ns.as_deref(), &p.name, false).await {
            Ok(v) => v,
            Err(e) => return call.finish(Err(e)),
        };
        let mut out =
            format!("{} {}{}\n", kind.ar.kind, p.name, ns.as_ref().map_or_default(|n| format!(" (namespace {n})")));
        let get = |path: &str| {
            value.pointer(path).map(|v| match v.as_str() {
                Some(s) => s.to_string(),
                None => v.to_string(),
            })
        };
        for (label, path) in [
            ("Created", "/metadata/creationTimestamp"),
            ("Phase", "/status/phase"),
            ("Node", "/spec/nodeName"),
            ("Replicas", "/spec/replicas"),
            ("Ready replicas", "/status/readyReplicas"),
            ("Type", "/spec/type"),
            ("Cluster IP", "/spec/clusterIP"),
            ("Schedule", "/spec/schedule"),
        ] {
            if let Some(v) = get(path) {
                out.push_str(&format!("{label}: {v}\n"));
            }
        }
        if let Some(conds) = value.pointer("/status/conditions").and_then(|c| c.as_array()) {
            out.push_str("Conditions:\n");
            for c in conds {
                out.push_str(&format!(
                    "  {} = {}  {} {}\n",
                    c["type"].as_str().unwrap_or("?"),
                    c["status"].as_str().unwrap_or("?"),
                    c["reason"].as_str().unwrap_or(""),
                    c["message"].as_str().unwrap_or("")
                ));
            }
        }
        // The Application that deployed it: what to sync, and where its state is.
        if let Some(managed) = self.managed_by(&call, &p.context, &kind, &value).await {
            out.push_str(&managed.text);
        }
        if kind.is("", "Pod") {
            out.push_str(&container_lines(&value));
        }
        // Pods behind workloads, services and budgets, picked as the app's pages pick them.
        let selects_pods = kind.is("", "Service")
            || kind.is("policy", "PodDisruptionBudget")
            || kind.ar.group == "apps"
            || kind.is("batch", "Job");
        let selector = selects_pods.then(|| k8s::pod_selection(&kind, &value).list_selector()).flatten();
        if let (Some(sel), Some(ns)) = (selector, ns.clone()) {
            let pods_kind = self.kind(&call, &p.context, "pods").await?.1;
            if call.policy().decide(&access_for(&pods_kind, &p.context, Verb::List, Some(ns.clone()), None)).mode
                == Mode::Allow
            {
                // A list that fails is said, so it doesn't read as no pods.
                match k8s::list_table(client.clone(), pods_kind.clone(), Some(ns.clone()), sel, None).await {
                    Ok((defs, mut rows)) => {
                        rows.retain(|r| {
                            let a =
                                access_for(&pods_kind, &p.context, Verb::List, Some(ns.clone()), Some(r.name.clone()));
                            call.policy().decide(&a).mode == Mode::Allow
                        });
                        let cols: Vec<usize> =
                            (0..defs.len()).filter(|&i| defs[i].priority == 0 || defs[i].name == "Node").collect();
                        out.push_str(&format!("Pods ({}):\n", rows.len()));
                        for r in rows.iter().take(30) {
                            let cells: Vec<String> =
                                cols.iter().map(|&i| r.cells.get(i).cloned().unwrap_or_default()).collect();
                            out.push_str(&format!("  {}\n", cells.join("  ")));
                        }
                    }
                    Err(e) => out.push_str(&format!("Pods: could not be listed: {e:#}\n")),
                }
            }
        }
        let obj = ObjectRef {
            uid: value.pointer("/metadata/uid").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
            ..obj
        };
        let events_kind = self.kind(&call, &p.context, "events").await?.1;
        if call.policy().decide(&access_for(&events_kind, &p.context, Verb::List, ns.clone(), None)).mode == Mode::Allow
        {
            match k8s::events_for(client, obj).await {
                Ok(mut events) => {
                    // The check above has no name: an Allow of some event names passes it.
                    events.retain(|e| {
                        let a =
                            access_for(&events_kind, &p.context, Verb::List, e.namespace.clone(), Some(e.name.clone()));
                        call.policy().decide(&a).mode == Mode::Allow
                    });
                    out.push_str(&format!("Events ({}):\n", events.len()));
                    for e in events.iter().take(20) {
                        out.push_str(&format!(
                            "  {} ago  {}  {}  x{}  {}\n",
                            e.age, e.kind, e.reason, e.count, e.message
                        ));
                    }
                }
                Err(e) => out.push_str(&format!("Events: could not be listed: {e:#}\n")),
            }
        }
        call.finish(Ok(out))
    }

    #[tool(
        description = "Pods using the most CPU or memory, like `kubectl top pods --sort-by`.",
        annotations(read_only_hint = true)
    )]
    async fn top_pods(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<TopParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "namespace": p.namespace, "sort_by": p.sort_by});
        let mut call = self.begin(&parts, "top_pods", args)?;
        let (client, kind) = self.kind(&call, &p.context, "pods").await?;
        let access = access_for(&kind, &p.context, Verb::List, p.namespace.clone(), None);
        self.authorize_list(&mut call, &access, p.namespace.is_none()).await?;
        let usage = match k8s::pod_usage(client, p.namespace.clone(), None).await {
            Ok((u, _)) => u,
            Err(e) => return call.finish(Err(k8s::explain_metrics_error(e, "pod metrics"))),
        };
        let mut rows: Vec<(String, String, f64, f64)> = usage
            .into_iter()
            .filter(|((ns, pod), _)| {
                call.may_see(&access_for(&kind, &p.context, Verb::List, Some(ns.clone()), Some(pod.clone())))
            })
            .map(|((ns, pod), c)| (ns, pod, c.values().map(|v| v.0).sum(), c.values().map(|v| v.1).sum()))
            .collect();
        let by_mem = p.sort_by.as_deref() == Some("memory");
        rows.sort_by(|a, b| {
            let (x, y) = if by_mem { (a.3, b.3) } else { (a.2, b.2) };
            y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal)
        });
        let table: Vec<Vec<String>> = rows
            .into_iter()
            .take(p.limit.unwrap_or(20) as usize)
            .map(|(ns, pod, cpu, mem)| vec![ns, pod, k8s::format_cpu(cpu), k8s::format_bytes(mem)])
            .collect();
        call.finish(Ok(format_table(&["NAMESPACE", "POD", "CPU", "MEMORY"], &table)))
    }

    #[tool(
        description = "Find objects by name across common resource types in a context (deployments, statefulsets, services, ingresses, configmaps, pods, …).",
        annotations(read_only_hint = true)
    )]
    async fn search(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<SearchParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "query": p.query});
        let call = self.begin(&parts, "search", args)?;
        let (client, kinds) = match self.hub.client(&p.context).await {
            Ok(c) => c,
            Err(e) => return call.finish(Err(e)),
        };
        let q = p.query.to_lowercase();
        let searched: Vec<Kind> = [
            "deployments",
            "statefulsets",
            "daemonsets",
            "cronjobs",
            "services",
            "ingresses",
            "configmaps",
            "persistentvolumeclaims",
            "pods",
            "namespaces",
            "nodes",
        ]
        .into_iter()
        .filter_map(|name| k8s::find_kind(&kinds, name).cloned())
        .filter(|kind| list_verdict(call.policy(), kind, &p.context) != Mode::Deny)
        .collect();
        // All at once: the search takes about as long as its slowest list, not their sum. The
        // per-namespace requests of big lists share one bounded pool (see `list_light`).
        let lists =
            futures::future::join_all(searched.iter().map(|kind| k8s::search_names(client.clone(), kind.clone())))
                .await;
        let mut rows = Vec::new();
        // The kinds that couldn't be listed, with why: the agent must not read them as empty.
        let mut failed = Vec::new();
        for (kind, names) in searched.iter().zip(lists) {
            let names = match names {
                Ok(names) => names,
                Err(e) => {
                    failed.push(format!("{} ({e:#})", kind.kubectl_name()));
                    continue;
                }
            };
            for (ns, obj) in names {
                if !obj.to_lowercase().contains(&q) {
                    continue;
                }
                // Search asks nobody: only what a rule allows outright.
                if !call.may_see(&access_for(kind, &p.context, Verb::List, ns.clone(), Some(obj.clone()))) {
                    continue;
                }
                rows.push(vec![kind.kubectl_name(), ns.unwrap_or_default(), obj]);
            }
        }
        rows.truncate(call.policy().max_rows as usize);
        if !searched.is_empty() && failed.len() == searched.len() {
            return call.finish(Err(anyhow::anyhow!("couldn't search: {}", failed.join("; "))));
        }
        let mut out = if rows.is_empty() {
            format!("Nothing named like {:?}.", p.query)
        } else {
            format_table(&["KIND", "NAMESPACE", "NAME"], &rows)
        };
        if !failed.is_empty() {
            out.push_str(&format!("\nNot searched, the list failed: {}", failed.join("; ")));
        }
        call.finish(Ok(out))
    }

    #[tool(
        description = "Read a pod's container logs (most recent lines, at most 1 MiB), like `kubectl logs --tail`. With no container named, the pod's default one, as kubectl picks it; the others are named in a note.",
        annotations(read_only_hint = true)
    )]
    async fn get_logs(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<LogsParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "namespace": p.namespace, "pod": p.pod, "container": p.container,
            "tail_lines": p.tail_lines, "since_seconds": p.since_seconds, "previous": p.previous, "grep": p.grep});
        let mut call = self.begin(&parts, "get_logs", args)?;
        let (client, kind) = self.kind(&call, &p.context, "pods").await?;
        let access = access_for(&kind, &p.context, Verb::Logs, Some(p.namespace.clone()), Some(p.pod.clone()));
        self.authorize(&mut call, &access).await?;
        // With no container named, the pod's default one, as kubectl picks it: the API server
        // refuses a pod that has several. When the pod can't be read, none is named and the
        // logs call says why.
        let (container, note) = match p.container {
            Some(c) => (Some(c), None),
            None => match get_named(&client, &kind, Some(&p.namespace), &p.pod, false).await {
                Ok(pod) => {
                    let c = log_containers(&pod);
                    let note = containers_note(c.read.as_slice(), &c.others);
                    (c.read, note)
                }
                Err(_) => (None, None),
            },
        };
        let lp = kube::api::LogParams {
            container,
            tail_lines: Some(i64::from(p.tail_lines.unwrap_or(200).min(call.policy().max_log_lines))),
            since_seconds: p.since_seconds,
            previous: p.previous.unwrap_or(false),
            // A few very long lines must not pull megabytes through the agent.
            limit_bytes: Some(MAX_LOG_BYTES),
            ..Default::default()
        };
        let (ns, pod) = (p.namespace, p.pod);
        let result = k8s::run(async move {
            let api: kube::Api<k8s_openapi::api::core::v1::Pod> = kube::Api::namespaced(client, &ns);
            Ok(api.logs(&pod, &lp).await?)
        })
        .await;
        call.finish(result.map(|text| {
            let text = match &p.grep {
                Some(g) => {
                    let g = g.to_lowercase();
                    text.lines().filter(|l| l.to_lowercase().contains(&g)).collect::<Vec<_>>().join("\n")
                }
                None => text,
            };
            match note {
                Some(note) => format!("[{note}]\n{text}"),
                None => text,
            }
        }))
    }

    #[tool(
        description = "TLS certificates in kubernetes.io/tls Secrets with their names (SANs), issuer and expiry, soonest first (ones not valid yet before all). Needs `get` on secrets; private keys are never returned.",
        annotations(read_only_hint = true)
    )]
    async fn check_certificates(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<CertParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "namespace": p.namespace, "within_days": p.within_days});
        let mut call = self.begin(&parts, "check_certificates", args)?;
        let (client, kind) = self.kind(&call, &p.context, "secrets").await?;
        let access = access_for(&kind, &p.context, Verb::Get, p.namespace.clone(), None);
        self.authorize_list(&mut call, &access, p.namespace.is_none()).await?;
        let secrets = match k8s::list_values_fields(
            client,
            kind.ar.clone(),
            p.namespace.clone(),
            None,
            Some("type=kubernetes.io/tls".into()),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => return call.finish(Err(e)),
        };
        let now = jiff::Timestamp::now();
        let mut rows: Vec<(i64, Vec<String>)> = Vec::new();
        for sec in &secrets {
            let ns = sec.pointer("/metadata/namespace").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let name = sec.pointer("/metadata/name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            if !call.may_see(&access_for(&kind, &p.context, Verb::Get, Some(ns.clone()), Some(name.clone()))) {
                continue;
            }
            let Some(c) = crate::certs::of_tls_secret(sec) else { continue };
            let days = c.not_after.map_or(i64::MAX, |t| crate::certs::days_left(t, now));
            // Not valid yet: clients reject it now, so it is listed first whatever the window.
            let early = c.not_yet_valid(now);
            if !early && p.within_days.is_some_and(|w| days > w) {
                continue;
            }
            let mut names = c.sans.clone();
            if names.len() > 4 {
                let more = names.len() - 4;
                names.truncate(4);
                names.push(format!("+{more}"));
            }
            rows.push((
                if early { i64::MIN } else { days },
                vec![
                    ns,
                    name,
                    names.join(","),
                    c.issuer.clone(),
                    c.not_after.map_or_default(|t| t.strftime("%Y-%m-%d").to_string()),
                    if early {
                        let from = c.not_before.map_or_default(|t| t.strftime("%Y-%m-%d").to_string());
                        format!("NOT VALID UNTIL {from}")
                    } else if days < 0 {
                        // The days that went by: 3 hours ago is "<1", not the -1 days left.
                        let ago = c.not_after.map_or(0, |t| crate::certs::days_ago(t, now));
                        format!("EXPIRED {}d ago", crate::certs::days_short(ago))
                    } else {
                        // Ends within the day: "<1", not 0.
                        crate::certs::days_short(days)
                    },
                ],
            ));
        }
        rows.sort_by_key(|r| r.0);
        let table: Vec<Vec<String>> = rows.into_iter().map(|r| r.1).collect();
        call.finish(Ok(format_table(&["NAMESPACE", "SECRET", "NAMES", "ISSUER", "NOT AFTER", "DAYS LEFT"], &table)))
    }

    #[tool(
        description = "Why a Service, an Ingress or an HTTPRoute doesn't answer: follows the path a request takes and names the first step that breaks, with the kubectl command to see it. Checks the Ingress class and address (or the Gateways and the route's status), that each backend Service exists and has the port, the pods its selector matches, the targetPort on their containers, ready endpoints and why each pod is not ready, and the TLS Secret's certificate (there, valid, covering the hosts). Every object it reads must be allowed by your rules (get or list); a step you may not read is reported as not checked, private keys are never returned, and nothing is sent to the hosts themselves.",
        annotations(read_only_hint = true)
    )]
    async fn check_reachability(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<ReachParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "kind": p.kind, "namespace": p.namespace, "name": p.name});
        let mut call = self.begin(&parts, "check_reachability", args)?;
        let (client, kind) = self.kind(&call, &p.context, &p.kind).await?;
        let Some(target) = reachability::Target::of(&kind) else {
            let what = &kind.ar.kind;
            return Err(
                call.fail(format!("check_reachability takes a Service, an Ingress or an HTTPRoute, not {what}"))
            );
        };
        let access = access_for(&kind, &p.context, Verb::Get, Some(p.namespace.clone()), Some(p.name.clone()));
        self.authorize(&mut call, &access).await?;
        let value = match get_named(&client, &kind, Some(&p.namespace), &p.name, false).await {
            Ok(v) => v,
            Err(e) => return call.finish(Err(e)),
        };
        // Each object the checks read must be one the rules let this agent read (`get` by name,
        // `list` for pods, EndpointSlices and IngressClasses), decided before it is read.
        let (policy, approved, context) = (call.policy().clone(), call.approved_rules().to_vec(), p.context.clone());
        let allowed: reachability::Allowed = std::sync::Arc::new(move |r: &reachability::Read<'_>| {
            let kind = Kind { ar: r.ar.clone(), namespaced: r.namespace.is_some(), section: "", label: String::new() };
            let verb = if r.list { Verb::List } else { Verb::Get };
            let a = access_for(&kind, &context, verb, r.namespace.map(String::from), r.name.map(String::from));
            visible(&policy, &approved, &a)
        });
        let reader = reachability::Reader::new(client, Some(allowed));
        let world = reachability::gather(reader, target, value.clone()).await;
        let steps = reachability::check(&p.context, target, &value, &world, jiff::Timestamp::now());
        call.finish(Ok(reachability::to_text(&steps)))
    }

    #[tool(
        description = "What is broken: crash-looping or pending pods, unavailable Deployments/StatefulSets/DaemonSets, NotReady nodes and nodes a taint keeps pods off because something is wrong (an agent not ready, being removed), failed Jobs, CronJobs that stopped running or whose runs keep failing, pending PVCs, PVCs over 90% of their space or inodes (from the cluster's Prometheus), ExternalSecrets and secret stores that fail to sync, cert-manager Certificates not Ready or not renewed and TLS Secrets whose certificate expired or ends soon, Services that select no pod or no ready one, references to objects that don't exist (a pod's ConfigMaps, Secrets and PVCs, a workload's ServiceAccount, a pending PVC's StorageClass, an Ingress's Services, ports and TLS Secrets, an HTTPRoute's Services), objects stuck deleting (Namespaces, PVs, Argo CD Applications too) with the finalizers holding them, Argo CD Applications deploying to the cluster that need attention (Degraded, a failed sync, an *Error condition, a sync running for more than 10 minutes, Missing with auto-sync on; listed under the namespace they deploy to, the PROBLEM naming the Application's own namespace and Argo CD server to act on it with, and shown when your rules let you list Applications there), and alerts firing in the cluster's Prometheus (not silenced). Worst first. Start here when asked to troubleshoot. Answers from the app's latest scan of the cluster while it is recent, and says how old it is; after a fix, pass max_age_seconds: 0 to check it on a new scan.",
        annotations(read_only_hint = true)
    )]
    async fn find_problems(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<ProblemsParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "namespace": p.namespace, "include_minor": p.include_minor,
            "max_age_seconds": p.max_age_seconds});
        let mut call = self.begin(&parts, "find_problems", args)?;
        let (client, pods) = self.kind(&call, &p.context, "pods").await?;
        let access = access_for(&pods, &p.context, Verb::List, p.namespace.clone(), None);
        self.authorize_list(&mut call, &access, p.namespace.is_none()).await?;
        let kinds = match self.hub.client(&p.context).await {
            Ok((_, kinds)) => kinds,
            Err(e) => return call.finish(Err(e)),
        };
        // The app's latest scan while it is recent enough (the sidebar badge's, the Problems
        // page's, another agent's), else a new one they share. A kind that can't be listed is
        // named, and doesn't hide what the others found. Firing alerts too, like the Problems
        // page; each one shown only if its object is.
        let scope = shared::Scope::new(&p.context, p.namespace.clone());
        let fresh = match p.max_age_seconds {
            Some(secs) => Instant::now().checked_sub(Duration::from_secs(secs)).map_or(Fresh::Paced, Fresh::Since),
            None => Fresh::Paced,
        };
        let ask = || shared::Ask { client: client.clone(), kinds: kinds.to_vec(), record: false };
        let found = shared::fresh(&scope, fresh, Lane::Foreground, ask).await.unwrap_or_default();
        // An Argo CD server not read is named to an agent whose rules may show it Applications
        // deploying here; to no other.
        let argo_open = super::argo_tools::argo_open_on(call.policy(), &p.context);
        let skipped = found
            .skipped_where(|s| argo_apps::skipped_server(s).is_none() || argo_open)
            .map(|s| format!("Not checked, could not read {s}."));
        let scanned = found.done.map(|d| {
            let ago = i64::try_from(d.started.elapsed().as_secs()).unwrap_or(i64::MAX);
            format!("From a scan started {} ago; max_age_seconds: 0 scans again.", k8s::duration_text(ago))
        });
        let minor = p.include_minor.unwrap_or(false);
        let table: Vec<Vec<String>> = found
            .problems(p.namespace.as_slice())
            .into_iter()
            .filter(|x| minor || x.severity != crate::problems::Severity::Info)
            .filter(|x| {
                // Only what this agent may see. An Argo CD Application: the rules for
                // Applications where it deploys (here) decide, in its destination namespace.
                if x.on_argo.is_some() {
                    let a = super::argo_tools::problem_access(&p.context, x.namespace.as_deref(), &x.name);
                    return problem_visible(call.policy(), call.approved_rules(), false, &a);
                }
                k8s::find_kind(&kinds, &x.kind).is_some_and(|k| {
                    let a = access_for(k, &p.context, Verb::List, x.namespace.clone(), Some(x.name.clone()));
                    problem_visible(call.policy(), call.approved_rules(), k.is("", "Pod"), &a)
                })
            })
            .take(200)
            .map(|x| {
                // An Application is listed under where it deploys: say where it lives, to read it.
                let reason = match &x.on_argo {
                    Some(on) => {
                        let reason = x.reason.strip_suffix(&argo_apps::server_note(&on.server)).unwrap_or(&x.reason);
                        format!("{reason} ({})", argo_apps::location(on, &x.name))
                    }
                    None => x.reason,
                };
                vec![
                    format!("{:?}", x.severity).to_uppercase(),
                    x.label,
                    x.namespace.unwrap_or_default(),
                    x.name,
                    reason,
                    x.age.map_or_default(k8s::age),
                ]
            })
            .collect();
        let mut out = if table.is_empty() {
            "No problems found.".to_string()
        } else {
            format_table(&["SEVERITY", "KIND", "NAMESPACE", "NAME", "PROBLEM", "AGE"], &table)
        };
        for note in [skipped, scanned].into_iter().flatten() {
            out = format!("{out}\n{note}");
        }
        call.finish(Ok(out))
    }

    #[tool(
        description = "CPU and memory history from the cluster's Prometheus: min, average, p95, max and last. For a pod or a workload (all its pods summed; also anything that selects pods, like a Service), next to its requests and limits: good for right-sizing. For a node, all the containers on it, next to its allocatable and capacity.",
        annotations(read_only_hint = true)
    )]
    async fn usage_history(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<HistoryParams>,
    ) -> Result<String, String> {
        let args = json!({"context": p.context, "kind": p.kind, "namespace": p.namespace, "name": p.name, "minutes": p.minutes});
        let mut call = self.begin(&parts, "usage_history", args)?;
        let (client, kind) = self.kind(&call, &p.context, &p.kind).await?;
        require_ns(&call, &kind, p.namespace.as_deref())?;
        let access = access_for(&kind, &p.context, Verb::Get, p.namespace.clone(), Some(p.name.clone()));
        self.authorize(&mut call, &access).await?;
        let value = match get_named(&client, &kind, p.namespace.as_deref(), &p.name, false).await {
            Ok(v) => v,
            Err(e) => return call.finish(Err(e)),
        };
        let what = match measured(&kind, &value) {
            Ok(m) => m,
            Err(e) => return call.finish(Err(anyhow::anyhow!(e))),
        };
        let minutes = p.minutes.unwrap_or(60).clamp(5, 10080);
        // `require_ns` made sure a namespaced kind has one; a node has none.
        let ns = p.namespace.clone().unwrap_or_default();
        // The pods to sum: the pod itself, or the pods the object selects that the agent may list.
        let (pods, hidden): (Vec<serde_json::Value>, usize) = match what {
            Measured::Node => {
                // Every container on the node, as on the node page, against what the node offers.
                let target = match prometheus(&p.context, &client).await {
                    Ok(t) => t,
                    Err(e) => return call.finish(Err(e)),
                };
                let (cpu, mem) = match crate::prom::node_usage(client, target, &p.name, minutes).await {
                    Ok(r) => r,
                    Err(e) => return call.finish(Err(e)),
                };
                let status = |field: &str, res: &str, parse: fn(&str) -> f64| {
                    value.pointer(&format!("/status/{field}/{res}")).and_then(|v| v.as_str()).map(parse)
                };
                let cpu_spec =
                    (status("allocatable", "cpu", k8s::parse_cpu), status("capacity", "cpu", k8s::parse_cpu));
                let mem_spec =
                    (status("allocatable", "memory", k8s::parse_bytes), status("capacity", "memory", k8s::parse_bytes));
                let header = format!("node {}, last {minutes} minutes, summed over all its containers\n", p.name);
                let table = usage_table(&cpu, &mem, cpu_spec, mem_spec, ["ALLOCATABLE", "CAPACITY"]);
                return call.finish(Ok(header + &table));
            }
            Measured::Pod => (vec![value.clone()], 0),
            Measured::Selected(selector) => {
                let pods_kind = self.kind(&call, &p.context, "pods").await?.1;
                let pod_ar = k8s::ar_of::<k8s_openapi::api::core::v1::Pod>();
                let mut pods = match k8s::list_values(client.clone(), pod_ar, Some(ns.clone()), selector).await {
                    Ok(v) => v,
                    Err(e) => return call.finish(Err(e)),
                };
                let listed = pods.len();
                pods.retain(|pod| {
                    let name = pod.pointer("/metadata/name").and_then(|v| v.as_str()).unwrap_or_default();
                    let a = access_for(&pods_kind, &p.context, Verb::List, Some(ns.clone()), Some(name.into()));
                    call.policy().decide(&a).mode == Mode::Allow
                });
                if pods.is_empty() && listed > 0 {
                    return Err(call.deny(format!("{} — you may not list its pods", describe(&access))));
                }
                let hidden = listed - pods.len();
                (pods, hidden)
            }
        };
        // Like the charts: pods not finished, at most as many as fit in the query.
        let (pods, total) = crate::prom::chart_pods(&pods);
        // A finished workload's pods may have run one after the other: no sum of requests.
        let sum_specs = pods.len() <= 1 || !pods.iter().all(|p| crate::prom::finished(p));
        let names: Vec<String> = pods
            .iter()
            .filter_map(|p| p.pointer("/metadata/name").and_then(|v| v.as_str()).map(String::from))
            .collect();
        if names.is_empty() {
            return call.finish(Ok("No running pods.".into()));
        }
        let target = match prometheus(&p.context, &client).await {
            Ok(t) => t,
            Err(e) => return call.finish(Err(e)),
        };
        let (cpu, mem) = match crate::prom::pod_usage(client, target, &ns, &names, minutes).await {
            Ok(r) => r,
            Err(e) => return call.finish(Err(e)),
        };
        // Requests and limits as the pods run (sidecars, overhead, pod-level resources).
        let (cpu_spec, mem_spec) = if sum_specs {
            (k8s::podspec::total(pods.iter().copied(), "cpu"), k8s::podspec::total(pods.iter().copied(), "memory"))
        } else {
            ((None, None), (None, None))
        };
        let of = if names.len() < total { format!(" of {total}") } else { String::new() };
        let left_out = if hidden > 0 { " (pods you may not list are left out)" } else { "" };
        let header = format!(
            "{}{of} {}, last {}, summed over pods{left_out}\n",
            names.len(),
            crate::plural::pick(total.max(names.len()), "pod", "pods"),
            crate::plural::count(minutes, "minute")
        );
        call.finish(Ok(header + &usage_table(&cpu, &mem, cpu_spec, mem_spec, ["REQUESTS", "LIMITS"])))
    }
}

/// What `list_resources` returns: the rows `may_see` lets through, `max` of them at most,
/// with the columns kubectl prints (every one with `wide`, an `Age` from the creation time),
/// a NAMESPACE column first with `show_ns`, and how many were cut or hidden.
fn list_output(
    defs: &[k8s::ColumnDef],
    rows: &[std::sync::Arc<k8s::Row>],
    show_ns: bool,
    wide: bool,
    max: usize,
    may_see: impl Fn(&k8s::Row) -> bool,
) -> String {
    let visible: Vec<_> = rows.iter().filter(|r| may_see(r)).collect();
    let hidden = rows.len() - visible.len();
    let cols: Vec<usize> = (0..defs.len()).filter(|&i| wide || defs[i].priority == 0).collect();
    let mut headers: Vec<String> = Vec::new();
    if show_ns {
        headers.push("NAMESPACE".into());
    }
    headers.extend(cols.iter().map(|&i| defs[i].name.to_uppercase()));
    let table_rows: Vec<Vec<String>> = visible
        .iter()
        .take(max)
        .map(|r| {
            let mut row = Vec::new();
            if show_ns {
                row.push(r.namespace.clone().unwrap_or_default());
            }
            row.extend(cols.iter().map(|&i| {
                if defs[i].name == "Age" {
                    r.created.map_or_default(k8s::age)
                } else {
                    r.cells.get(i).cloned().unwrap_or_default()
                }
            }));
            row
        })
        .collect();
    let header_refs: Vec<&str> = headers.iter().map(String::as_str).collect();
    let mut out =
        if table_rows.is_empty() { "No resources found.".to_string() } else { format_table(&header_refs, &table_rows) };
    if visible.len() > max {
        out.push_str(&format!(
            "\n… {} more not shown (limit {max}); narrow with namespace or selectors.",
            visible.len() - max
        ));
    }
    if hidden > 0 {
        out.push_str(&format!(
            "\n({} you may not access {} omitted.)",
            crate::plural::count(hidden, "item"),
            crate::plural::pick(hidden, "was", "were")
        ));
    }
    out
}

/// Most requests one `check_access` call checks.
const MAX_CHECKS: usize = 20;

/// A planned request as the agent wrote it, for a line that could not be checked.
fn planned(r: &PlannedRequest) -> String {
    let mut s = format!("{} {}", r.verb, r.kind);
    if let Some(n) = &r.name {
        s.push_str(&format!(" {n}"));
    }
    if let Some(ns) = &r.namespace {
        s.push_str(&format!(" -n {ns}"));
    }
    s.push_str(&format!(" --context {}", r.context));
    s
}

impl KubeMcp {
    /// One `check_access` request: its verdict and line. Only discovery reaches the cluster,
    /// and only for a context the rules name (others are never contacted).
    async fn check_one(
        &self,
        policy: &Policy,
        r: &PlannedRequest,
        headless: bool,
        unreachable: &mut HashMap<String, String>,
    ) -> Result<(Mode, String), String> {
        let verb: Verb = r.verb.trim().to_lowercase().parse()?;
        if let Some(ns) = &r.namespace {
            k8s::names::validate_namespace(ns)?;
        }
        if let Some(name) = &r.name {
            k8s::names::validate_name(name)?;
        }
        if !policy.context_allowed(&r.context) {
            let (reason, hint) = context_refusal(policy, &r.context);
            return Ok((Mode::Deny, format!("{}: denied, {reason}. {hint}", planned(r))));
        }
        if let Some(e) = unreachable.get(&r.context) {
            return Err(e.clone());
        }
        let kinds = match self.hub.client(&r.context).await {
            Ok((_, kinds)) => kinds,
            Err(e) => {
                let e = k8s::error_chain(&e);
                unreachable.insert(r.context.clone(), e.clone());
                return Err(e);
            }
        };
        let kind = match k8s::find_kind(&kinds, &r.kind) {
            Some(kind) => kind.clone(),
            // Maybe a CRD installed since the context was discovered.
            None => self.find_kind(&r.context, &r.kind).await.map_err(|e| k8s::error_chain(&e))?.1,
        };
        if kind.namespaced && r.name.is_some() && r.namespace.is_none() {
            return Err(format!("{} is namespaced: pass `namespace`", kind.ar.kind));
        }
        let access = access_for(&kind, &r.context, verb, r.namespace.clone(), r.name.clone());
        let any_namespace = kind.namespaced && access.namespace.is_none();
        let (mode, text) = access_verdict(policy, &access, any_namespace, headless);
        Ok((mode, format!("{}: {text}", describe(&access))))
    }
}

/// What `my_permissions` tells an agent: its rules, its limits, and the tools that take
/// `dry_run` (read from their definitions, so a new one is named too).
fn permissions(p: &Policy, dry_run: &[String]) -> String {
    let mut out = String::from(
        "Rules are checked together: Deny wins over Ask (needs the user's approval) over Allow; anything not matched is denied.\n\n",
    );
    for (i, r) in p.rules.iter().enumerate() {
        if r.expired() {
            continue;
        }
        let list = |v: &Vec<String>| if v.is_empty() { "(none)".to_string() } else { v.join(", ") };
        out.push_str(&format!(
            "#{} {:?}: verbs [{}] on resources [{}] in namespaces [{}], contexts [{}], names [{}]{}{}\n",
            i + 1,
            r.effect,
            list(&r.verbs),
            list(&r.resources),
            list(&r.namespaces),
            list(&r.contexts),
            list(&r.names),
            r.expires.map_or_default(|t| format!(", until {t}")),
            if r.note.is_empty() { String::new() } else { format!("  — {}", r.note) },
        ));
    }
    out.push_str(&format!(
        "\nLimits: {} per list, {} per call, exec timeout {}s, {} per minute.",
        crate::plural::count(p.max_rows, "row"),
        crate::plural::count(p.max_log_lines, "log line"),
        p.exec_timeout,
        crate::plural::count(p.max_calls_per_minute, "call")
    ));
    if let [first @ .., last] = dry_run {
        let names = if first.is_empty() { last.clone() } else { format!("{} and {last}", first.join(", ")) };
        let accept = crate::plural::pick(dry_run.len(), "accepts", "accept");
        out.push_str(&format!("\n{names} {accept} dry_run=true: prefer it first."));
    }
    if p.names_protected() {
        out.push_str(&format!(
            "\nThe context {PROTECTED} stands for the contexts the user protects in Recouvrance: on those, such a rule \
             asks or denies; it never allows anything by itself."
        ));
    }
    // An agent waiting for a banner that never comes, or taking a short list for all there is.
    out.push_str(&format!(
        "\n{NEVER_ASKS} never asks for approval: it shows the changes and events your Allow rules let you read \
         (get on each object, list on events) and counts the rest."
    ));
    out.push_str(
        "\ncheck_access tells, for the calls you plan, whether each is allowed, needs approval or is denied, \
         and what the user could grant.",
    );
    out
}

/// The tool that reads across objects without asking: `my_permissions` names it.
const NEVER_ASKS: &str = "recent_changes";

/// The cluster's Prometheus, or an error that says where to set one.
async fn prometheus(context: &str, client: &kube::Client) -> anyhow::Result<String> {
    crate::prom::target(context, client.clone()).await?.ok_or_else(|| {
        anyhow::anyhow!("no Prometheus found in this cluster (set one in Recouvrance Settings → Contexts)")
    })
}

/// What `usage_history` sums for an object.
#[derive(Debug, PartialEq)]
enum Measured {
    /// Every container on the node.
    Node,
    /// The pod itself.
    Pod,
    /// The pods this label selector lists (`None`: every pod in the namespace).
    Selected(Option<String>),
}

/// What `usage_history` measures for `obj`, or why it can't: a node, a pod, or the pods the
/// object selects (`k8s::pod_selection`: workloads, Services, PDBs...).
fn measured(kind: &Kind, obj: &serde_json::Value) -> Result<Measured, String> {
    if kind.is("", "Node") {
        return Ok(Measured::Node);
    }
    if kind.is("", "Pod") {
        return Ok(Measured::Pod);
    }
    k8s::pod_selection(kind, obj).list_selector().map(Measured::Selected).ok_or_else(|| {
        format!(
            "usage_history takes a pod, a workload (or anything that selects pods) or a node; this {} selects no pods",
            kind.ar.kind
        )
    })
}

/// The CPU and memory rows of `usage_history`: min, average, p95, max and last of each series
/// (CPU in cores, memory in bytes), then two figures to set them against, named by `columns`
/// (CPU in millicores).
fn usage_table(
    cpu: &crate::prom::Series,
    mem: &crate::prom::Series,
    cpu_spec: (Option<f64>, Option<f64>),
    mem_spec: (Option<f64>, Option<f64>),
    columns: [&str; 2],
) -> String {
    let stats = |s: &crate::prom::Series, scale: f64, fmt: fn(f64) -> String| -> Vec<String> {
        let mut v: Vec<f64> = s.iter().map(|p| p.1 * scale).collect();
        if v.is_empty() {
            return vec!["-".into(); 5];
        }
        let last = *v.last().unwrap_or(&0.0);
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let avg = v.iter().sum::<f64>() / v.len() as f64;
        let p95 = v[((v.len() as f64 * 0.95) as usize).min(v.len() - 1)];
        [v[0], avg, p95, v[v.len() - 1], last].into_iter().map(fmt).collect()
    };
    let opt = |v: Option<f64>, fmt: fn(f64) -> String| v.map_or_else(|| "-".into(), fmt);
    let mut cpu_row = vec!["cpu".to_string()];
    cpu_row.extend(stats(cpu, 1000.0, k8s::format_cpu));
    cpu_row.push(opt(cpu_spec.0, k8s::format_cpu));
    cpu_row.push(opt(cpu_spec.1, k8s::format_cpu));
    let mut mem_row = vec!["memory".to_string()];
    mem_row.extend(stats(mem, 1.0, k8s::format_bytes));
    mem_row.push(opt(mem_spec.0, k8s::format_bytes));
    mem_row.push(opt(mem_spec.1, k8s::format_bytes));
    format_table(&["", "MIN", "AVG", "P95", "MAX", "LAST", columns[0], columns[1]], &[cpu_row, mem_row])
}

/// One line a container of `pod` (sidecars, init and debug containers too, as the pod page
/// lists them): what it is, its state, whether it is ready and its restarts.
fn container_lines(pod: &serde_json::Value) -> String {
    let mut out = String::new();
    for c in k8s::spec_containers(&pod["spec"]) {
        let what = match c.kind {
            k8s::ContainerKind::Main => "Container",
            k8s::ContainerKind::Sidecar => "Sidecar container",
            k8s::ContainerKind::Init => "Init container",
            k8s::ContainerKind::Ephemeral => "Ephemeral container",
        };
        let Some(st) = c.status(pod) else {
            out.push_str(&format!("{what} {}: no status yet\n", c.name));
            continue;
        };
        let state = st["state"].as_object().and_then(|m| m.keys().next().cloned()).unwrap_or_default();
        let reason = st.pointer(&format!("/state/{state}/reason")).and_then(|v| v.as_str());
        let last = st.pointer("/lastState/terminated").map_or_default(|t| {
            format!(", last terminated: {} (exit {})", t["reason"].as_str().unwrap_or("?"), t["exitCode"])
        });
        out.push_str(&format!(
            "{what} {}: {state}{}, ready={}, restarts={}{last}\n",
            c.name,
            reason.map_or_default(|r| format!(" {r}")),
            st["ready"],
            st["restartCount"]
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::{
        KubeMcp, Measured, NEVER_ASKS, PlannedRequest, Policy, container_lines, dry_run_tools, list_output, measured,
        permissions, planned, usage_table,
    };
    use crate::k8s::{self, Kind};

    /// `my_permissions` names every tool whose input takes `dry_run`, and no other: a list kept
    /// by hand named 5 of 13 (#843).
    #[test]
    fn my_permissions_names_every_tool_that_takes_dry_run() {
        let text = permissions(&Policy::default(), dry_run_tools());
        let end = " accept dry_run=true: prefer it first.";
        let line = text.lines().find(|l| l.ends_with(end)).unwrap_or_else(|| panic!("{text}"));
        let named: BTreeSet<String> = line
            .trim_end_matches(end)
            .split([',', ' '])
            .filter(|w| !w.is_empty() && *w != "and")
            .map(String::from)
            .collect();
        let tools = KubeMcp::tools().list_all();
        let take: BTreeSet<String> = tools
            .iter()
            .filter(|t| t.input_schema.get("properties").and_then(|p| p.get("dry_run")).is_some())
            .map(|t| t.name.to_string())
            .collect();
        assert_eq!(named, take);
        // Every change but exec_command, drain_node and the port-forward tools (docs/agents.md);
        // gitops's is Argo CD's own dry run of a sync or a rollback.
        assert_eq!(take.len(), 16, "{take:?}");
        assert!(take.contains("set_image") && take.contains("cordon_node") && take.contains("debug_pod"), "{take:?}");
        assert!(take.contains("gitops"), "{take:?}");
    }

    /// `my_permissions` says which tool never asks, by the name of a tool that only reads.
    #[test]
    fn my_permissions_names_the_tool_that_never_asks() {
        let text = permissions(&Policy::default(), dry_run_tools());
        assert!(text.contains("\nrecent_changes never asks for approval: it shows"), "{text}");
        let tools = KubeMcp::tools().list_all();
        let tool = tools.iter().find(|t| t.name == NEVER_ASKS).unwrap_or_else(|| panic!("no tool {NEVER_ASKS}"));
        assert_eq!(tool.annotations.as_ref().and_then(|a| a.read_only_hint), Some(true));
    }

    fn kind(group: &str, kind: &str, plural: &str, namespaced: bool) -> Kind {
        let gvk = kube::api::GroupVersionKind::gvk(group, "v1", kind);
        Kind {
            ar: kube::discovery::ApiResource::from_gvk_with_plural(&gvk, plural),
            namespaced,
            section: "",
            label: kind.into(),
        }
    }

    #[test]
    fn a_node_is_measured_as_a_node_not_as_a_workload() {
        let node = json!({"kind": "Node", "metadata": {"name": "n1"}, "status": {"allocatable": {"cpu": "4"}}});
        assert_eq!(measured(&kind("", "Node", "nodes", false), &node), Ok(Measured::Node));
    }

    #[test]
    fn pods_and_what_selects_pods_are_measured() {
        let pod = json!({"metadata": {"name": "p"}});
        assert_eq!(measured(&kind("", "Pod", "pods", true), &pod), Ok(Measured::Pod));
        let deploy = json!({"spec": {"selector": {"matchLabels": {"app": "web"}}}});
        assert_eq!(
            measured(&kind("apps", "Deployment", "deployments", true), &deploy),
            Ok(Measured::Selected(Some("app=web".into())))
        );
        let svc = json!({"spec": {"selector": {"app": "web"}}});
        assert_eq!(
            measured(&kind("", "Service", "services", true), &svc),
            Ok(Measured::Selected(Some("app=web".into())))
        );
        // An empty PDB selector selects every pod of its namespace.
        let pdb = json!({"spec": {"selector": {}}});
        assert_eq!(
            measured(&kind("policy", "PodDisruptionBudget", "poddisruptionbudgets", true), &pdb),
            Ok(Measured::Selected(None))
        );
    }

    #[test]
    fn a_kind_that_selects_no_pods_says_what_the_tool_takes() {
        let err = measured(&kind("", "ConfigMap", "configmaps", true), &json!({"data": {}})).unwrap_err();
        assert!(err.contains("takes a pod, a workload"), "{err}");
        // A Service without a selector (its endpoints set by hand) selects none.
        let err = measured(&kind("", "Service", "services", true), &json!({"spec": {}})).unwrap_err();
        assert!(err.contains("Service selects no pods"), "{err}");
    }

    #[test]
    fn a_pod_s_description_has_every_container() {
        let pod = json!({
            "spec": {
                "containers": [{"name": "app"}, {"name": "helper"}],
                "initContainers": [{"name": "migrate"}, {"name": "proxy-sidecar", "restartPolicy": "Always"}],
                "ephemeralContainers": [{"name": "debugger"}],
            },
            "status": {
                "containerStatuses": [
                    {"name": "app", "state": {"running": {}}, "ready": true, "restartCount": 0},
                    {"name": "helper", "state": {"waiting": {"reason": "CrashLoopBackOff"}}, "ready": false,
                     "restartCount": 3, "lastState": {"terminated": {"reason": "Error", "exitCode": 1}}},
                ],
                "initContainerStatuses": [
                    {"name": "migrate", "state": {"terminated": {"reason": "Completed"}}, "ready": false,
                     "restartCount": 0},
                    {"name": "proxy-sidecar", "state": {"running": {}}, "ready": true, "restartCount": 1},
                ],
            },
        });
        assert_eq!(
            container_lines(&pod),
            "Container app: running, ready=true, restarts=0\n\
             Container helper: waiting CrashLoopBackOff, ready=false, restarts=3, last terminated: Error (exit 1)\n\
             Init container migrate: terminated Completed, ready=false, restarts=0\n\
             Sidecar container proxy-sidecar: running, ready=true, restarts=1\n\
             Ephemeral container debugger: no status yet\n"
        );
    }

    fn row(ns: &str, name: &str, created: jiff::Timestamp) -> std::sync::Arc<k8s::Row> {
        std::sync::Arc::new(k8s::Row {
            uid: format!("uid-{name}"),
            name: name.into(),
            namespace: Some(ns.into()),
            created: Some(created),
            cells: vec![name.into(), "Running".into(), "node-1".into(), "cell-age".into()],
            labels: "".into(),
            deleting: false,
            deleted_at: None,
        })
    }

    /// The words of each line of a table.
    fn words(text: &str) -> Vec<Vec<String>> {
        text.lines().map(|l| l.split_whitespace().map(String::from).collect()).collect()
    }

    /// A list shows only the rows the rules let the agent see, says how many it hid, and cuts
    /// at the agent's row limit, saying how many more there are.
    #[test]
    fn a_list_shows_the_rows_allowed_up_to_the_limit_and_says_what_it_left_out() {
        let def = |name: &str, priority| k8s::ColumnDef { name: name.into(), priority };
        let defs = [def("Name", 0), def("Status", 0), def("Node", 1), def("Age", 0)];
        let created = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(72);
        let rows =
            [row("app", "a", created), row("app", "b", created), row("app", "c", created), row("hidden", "d", created)];
        let see = |r: &k8s::Row| r.namespace.as_deref() != Some("hidden");
        let out = list_output(&defs, &rows, true, false, 10, see);
        let w = words(&out);
        // A NAMESPACE column first, the columns kubectl prints but wide ones, the age from the
        // creation time rather than the cell.
        assert_eq!(w[0], ["NAMESPACE", "NAME", "STATUS", "AGE"], "{out}");
        assert_eq!(w[1], ["app", "a", "Running", "3d"], "{out}");
        assert_eq!(w.len(), 5, "{out}");
        assert!(!out.contains("hidden"), "{out}");
        assert!(out.ends_with("\n(1 item you may not access was omitted.)"), "{out}");
        assert!(!out.contains("more not shown"), "{out}");

        // Exactly the limit: nothing said about more. Wide: every column.
        let out = list_output(&defs, &rows, false, true, 3, see);
        let w = words(&out);
        assert_eq!(w[0], ["NAME", "STATUS", "NODE", "AGE"], "{out}");
        assert_eq!(w.len(), 5, "{out}");
        assert!(!out.contains("more not shown"), "{out}");
        // Past it: the rest counted, of the rows the agent may see only.
        let out = list_output(&defs, &rows, false, false, 1, |_| true);
        assert_eq!(words(&out).len(), 3, "{out}");
        assert!(out.ends_with("\n… 3 more not shown (limit 1); narrow with namespace or selectors."), "{out}");
        let out = list_output(&defs, &rows, false, false, 1, see);
        assert!(out.contains("\n… 2 more not shown (limit 1);"), "{out}");
        assert!(out.ends_with("(1 item you may not access was omitted.)"), "{out}");

        // Nothing the agent may see.
        let out = list_output(&defs, &rows, false, false, 10, |_| false);
        assert_eq!(out, "No resources found.\n(4 items you may not access were omitted.)");
        assert_eq!(list_output(&defs, &[], false, false, 10, |_| true), "No resources found.");
    }

    #[test]
    fn usage_history_sums_up_each_series_and_sets_it_against_requests_and_limits() {
        // 10m to 1000m, the last one 500m.
        let cpu: Vec<(i64, f64)> =
            (51..=100).chain(1..=50).enumerate().map(|(t, i)| (t as i64, f64::from(i) / 100.0)).collect();
        let mib = 1024.0 * 1024.0;
        let mem = vec![(0, 100.0 * mib), (1, 300.0 * mib), (2, 200.0 * mib)];
        let out = usage_table(&cpu, &mem, (Some(250.0), None), (Some(256.0 * mib), Some(2048.0 * mib)), ["REQ", "LIM"]);
        let w = words(&out);
        assert_eq!(w[0], ["MIN", "AVG", "P95", "MAX", "LAST", "REQ", "LIM"], "{out}");
        assert_eq!(w[1], ["cpu", "10m", "505m", "960m", "1.00", "500m", "250m", "-"], "{out}");
        assert_eq!(w[2], ["memory", "100Mi", "200Mi", "300Mi", "300Mi", "200Mi", "256Mi", "2.00Gi"], "{out}");
        // No samples: nothing made up.
        let out = usage_table(&Vec::new(), &mem, (None, None), (None, None), ["REQ", "LIM"]);
        assert_eq!(words(&out)[1], ["cpu", "-", "-", "-", "-", "-", "-", "-"], "{out}");
    }

    #[test]
    fn a_request_that_could_not_be_checked_is_said_as_written() {
        let r = |namespace: Option<&str>, name: Option<&str>| PlannedRequest {
            context: "dev".into(),
            verb: "delete".into(),
            kind: "pods".into(),
            namespace: namespace.map(String::from),
            name: name.map(String::from),
        };
        assert_eq!(planned(&r(Some("app"), Some("web"))), "delete pods web -n app --context dev");
        assert_eq!(planned(&r(None, None)), "delete pods --context dev");
    }
}
