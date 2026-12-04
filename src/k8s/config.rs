//! Kubeconfig files and contexts: merging, watching, connecting, private copies for tools.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use anyhow::{Context as _, Result};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};

use super::{added_dir, folder_files, gate, login, meter, retry, run};
use crate::paths::tilde;
use crate::private_files::{TempFile, save_new};
pub use recouvrance_core::kubeconfig::{
    ContextTarget, Stamp, exec_command, fingerprint, holds, merge_owned, name_owners, parse_kubeconfig, proxy_text,
    read_kubeconfig_file, risky_contexts, safe_file_part, settle, standalone_cluster, targets_of,
};

#[derive(Clone)]
pub struct Contexts {
    pub names: Vec<String>,
    pub current: Option<String>,
    /// Contexts whose name or user suggests production or admin rights.
    pub risky: Vec<String>,
    /// What each context points to (see `fingerprint`), to notice it changed.
    pub fingerprints: HashMap<String, u64>,
    /// False while a file is read without a context name it had and may be half-written:
    /// the name stays with it until the file has been seen unchanged for `SETTLE`.
    pub settled: bool,
}

/// Every kubeconfig file in use: KUBECONFIG (or ~/.kube/config), the extra files
/// from settings, each file in the watched folders and the kubeconfigs pasted in
/// Settings. Existing files only, no duplicates.
pub fn kubeconfig_files() -> Vec<std::path::PathBuf> {
    let mut files: Vec<std::path::PathBuf> = match std::env::var_os("KUBECONFIG").filter(|v| !v.is_empty()) {
        Some(v) => std::env::split_paths(&v).collect(),
        None => {
            vec![crate::paths::default_kubeconfig()]
        }
    };
    let st = crate::settings::get();
    files.extend(st.kubeconfigs.iter().map(|p| crate::paths::expand(p)));
    for dir in &st.kubeconfig_folders {
        files.extend(folder_files(&crate::paths::expand(dir)));
    }
    // Kubeconfigs pasted in Settings.
    files.extend(folder_files(&added_dir()));
    let mut seen = std::collections::HashSet::new();
    files.retain(|p| p.is_file() && seen.insert(p.canonicalize().unwrap_or_else(|_| p.clone())));
    files
}

/// When and how big each kubeconfig file is, to notice changes.
pub fn kubeconfig_signature() -> Vec<(std::path::PathBuf, Option<std::time::SystemTime>, u64)> {
    kubeconfig_files()
        .into_iter()
        .map(|p| {
            let m = std::fs::metadata(&p).ok();
            let (t, len) = (m.as_ref().and_then(|m| m.modified().ok()), m.map_or(0, |m| m.len()));
            (p, t, len)
        })
        .collect()
}

/// All kubeconfig files merged (see `kubeconfig_files`); unreadable files are skipped.
/// A context name several files have stays with the file that had it first (kept in
/// settings), whatever order the files come in: the others get `name@file`.
pub fn kubeconfig() -> Result<Kubeconfig> {
    read_kubeconfig().map(|(kc, _)| kc)
}

/// Like `kubeconfig`, and whether it is settled (see `Contexts::settled`).
fn read_kubeconfig() -> Result<(Kubeconfig, bool)> {
    static SEEN: LazyLock<std::sync::Mutex<HashMap<String, (Stamp, std::time::Instant)>>> =
        LazyLock::new(Default::default);
    let stamp = |path: &std::path::Path| -> Option<Stamp> {
        let m = std::fs::metadata(path).ok()?;
        Some((m.modified().ok(), m.len()))
    };
    let mut files = Vec::new();
    let mut settled = std::collections::HashSet::new();
    let mut last_err = None;
    for path in kubeconfig_files() {
        let stem = path.file_stem().map_or_else(|| "file".into(), |s| s.to_string_lossy().to_string());
        let key = tilde(&path.canonicalize().unwrap_or_else(|_| path.clone()));
        let before = stamp(&path);
        let kc = read_kubeconfig_file(&path);
        let after = stamp(&path);
        let mut seen = SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if settle(&mut seen, &key, before, after, std::time::Instant::now()) {
            settled.insert(key.clone());
        }
        drop(seen);
        match kc {
            Ok(kc) => files.push((stem, key, Some(kc))),
            Err(e) => {
                last_err = Some(e);
                files.push((stem, key, None));
            }
        }
    }
    let names: Vec<(String, Option<Vec<String>>)> = files
        .iter()
        .map(|(_, key, kc)| (key.clone(), kc.as_ref().map(|k| k.contexts.iter().map(|c| c.name.clone()).collect())))
        .collect();
    let kept = crate::settings::with(|s| s.context_files.clone());
    let mut owners = kept.clone();
    let now = name_owners(&mut owners, &names, |f| crate::paths::expand(f).exists(), |f| settled.contains(f));
    // A name kept for a file read without it: read again to settle it.
    let settled = !owners
        .iter()
        .any(|(name, file)| names.iter().any(|(f, n)| f == file && n.as_ref().is_some_and(|n| !holds(n, name))));
    let read = files.into_iter().filter_map(|(stem, key, kc)| Some((stem, key, kc?))).collect();
    let merged = merge_owned(read, &now, &mut owners);
    if owners != kept {
        crate::settings::update(|s| s.context_files = owners);
    }
    match (merged, last_err) {
        (Some(k), _) => Ok((k, settled)),
        (None, Some(e)) => Err(e).context("reading kubeconfig"),
        (None, None) => anyhow::bail!(
            "no kubeconfig found (KUBECONFIG or ~/.kube/config): add or paste one in Settings → Kubeconfig"
        ),
    }
}

/// Contexts from the kubeconfig files, cached: the files are only read again when
/// they change (checked at most every two seconds). Safe to call while rendering.
pub fn load_contexts() -> Result<Contexts> {
    cached_contexts(std::time::Duration::from_secs(2))
}

/// Like `load_contexts`, but checks the files now: for the watcher that just saw them change.
pub fn reload_contexts() -> Result<Contexts> {
    cached_contexts(std::time::Duration::ZERO)
}

fn cached_contexts(max_age: std::time::Duration) -> Result<Contexts> {
    type Cached = (std::time::Instant, Vec<(std::path::PathBuf, Option<std::time::SystemTime>, u64)>, Contexts);
    static CACHE: std::sync::Mutex<Option<Cached>> = std::sync::Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((checked, _, contexts)) = cache.as_ref()
        && checked.elapsed() < max_age
    {
        return Ok(contexts.clone());
    }
    let signature = kubeconfig_signature();
    if let Some((checked, sig, contexts)) = cache.as_mut()
        && *sig == signature
        && contexts.settled
    {
        *checked = std::time::Instant::now();
        return Ok(contexts.clone());
    }
    let contexts = read_contexts()?;
    *cache = Some((std::time::Instant::now(), signature, contexts.clone()));
    Ok(contexts)
}

fn read_contexts() -> Result<Contexts> {
    let (kc, settled) = read_kubeconfig()?;
    let mut names: Vec<String> = kc.contexts.iter().map(|c| c.name.clone()).collect();
    names.sort();
    let risky = risky_contexts(&kc);
    let fingerprints = kc.contexts.iter().filter_map(|c| Some((c.name.clone(), fingerprint(&kc, &c.name)?))).collect();
    Ok(Contexts { names, current: kc.current_context, risky, fingerprints, settled })
}

/// The longest wait for a response to start (headers). It also covers a token refresh by an
/// exec plugin, which can be a browser login (kubelogin): long enough for a person to log in.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// A client for the UI: its writes and shells need write mode when they are sent
/// ([`gate::WriteGate`]).
pub async fn connect(context: String) -> Result<Client> {
    connect_with(context, true).await
}

/// A client for the agents' MCP server: their rules decide what it may do, not the UI's
/// write mode.
pub async fn connect_for_agents(context: String) -> Result<Client> {
    connect_with(context, false).await
}

async fn connect_with(context: String, gated: bool) -> Result<Client> {
    run(async move {
        let kc = kubeconfig()?;
        // Building the client runs the context's exec plugin. With an expired token,
        // `kubelogin` and the like open a browser login on each run: let one run log in
        // and cache the token, the others then find it.
        let _login = match exec_command(&kc, &context) {
            Some(cmd) => Some(exec_lock(cmd).lock_owned().await),
            None => None,
        };
        let proxy_cut = proxy_text(&kc, &context).is_some_and(|text| text.contains('#'));
        let opts = KubeConfigOptions { context: Some(context.clone()), ..Default::default() };
        let config =
            Config::from_custom_kubeconfig(kc, &opts).await.with_context(|| format!("loading context {context}"))?;
        // The exec plugin runs as a blocking process here (a browser login can take minutes):
        // off the shared runtime's few threads, so other clusters keep streaming meanwhile.
        tokio::task::spawn_blocking(move || client(config, context, gated, proxy_cut))
            .await
            .context("building the client")?
    })
    .await
}

/// A context's client from its config, with the app's layers. Runs the exec plugin, if any:
/// when it fails, here or on a later request, the error says its program and its error only
/// (`login`), not its command line or output. `proxy_cut`: the proxy's text holds a `#` (see
/// `proxy_text`).
fn client(mut config: Config, context: String, gated: bool, proxy_cut: bool) -> Result<Client> {
    // kube's retry sends a 503 again for about three minutes: an aggregated API that is down
    // (metrics-server) held pages that long. `retry` only waits when the server says when.
    config.default_retry = false;
    // kube sets no read timeout: on a connection that died without a word (sleep, VPN,
    // NAT), a request would wait forever. This bounds the wait for the response headers;
    // watches, logs and shells stream after that and are not cut.
    let timeout = tower::timeout::TimeoutLayer::new(REQUEST_TIMEOUT);
    // Outside the timeout, so a request it cuts is counted as failed.
    let write_gate = gate::WriteGateLayer { context: context.as_str().into() };
    let meter = meter::MeterLayer { context };
    // kube's error for a failed login command names its program among its arguments, or not at
    // all (when it could not be started): it is named from the kubeconfig instead.
    let program = login::program(&config.auth_info);
    let builder = kube::client::ClientBuilder::try_from(config)
        .map_err(|e| login::build_error(e, program.as_deref(), proxy_cut))?;
    // Right around kube's own layers, where a failed token refresh comes out: the app's layers
    // and every caller only see it said by `login`.
    let builder = builder
        .with_layer(&login::LoginErrorLayer::new(program.as_deref()))
        .with_layer(&retry::RetryLayer)
        .with_layer(&timeout)
        .with_layer(&meter);
    Ok(if gated { builder.with_layer(&write_gate).build() } else { builder.build() })
}

/// What each context of the merged kubeconfig points to.
pub fn context_targets() -> Result<Vec<ContextTarget>> {
    Ok(targets_of(&kubeconfig()?))
}

/// One lock per exec plugin command line, so contexts that share a login wait for each other.
fn exec_lock(cmd: String) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: LazyLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        LazyLock::new(Default::default);
    LOCKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(cmd).or_default().clone()
}

/// A copy of the merged kubeconfig with `context` (and `namespace`) selected,
/// readable only by the user, for tools run on this machine (shell, helm).
/// Each call gets its own file, so concurrent uses never share or overwrite one. It is
/// removed when dropped: keep it alive as long as the process using it.
pub fn private_kubeconfig(context: &str, namespace: Option<&str>, purpose: &str) -> Result<TempFile> {
    let kc = only_context(kubeconfig()?, context, namespace);
    Ok(TempFile::in_runtime_dir(purpose, "yaml", crate::yaml::to_string(&kc)?.as_bytes())?)
}

/// `kc` with only `context` (selected, in `namespace` when given), its cluster and its user.
fn only_context(mut kc: Kubeconfig, context: &str, namespace: Option<&str>) -> Kubeconfig {
    kc.current_context = Some(context.to_string());
    // Only this context, its cluster and its user: a plugin or helm never sees other clusters' credentials.
    kc.contexts.retain(|c| c.name == context);
    let (cluster, user) =
        kc.contexts.first().and_then(|c| c.context.as_ref()).map_or_default(|c| (c.cluster.clone(), c.user.clone()));
    kc.clusters.retain(|c| c.name == cluster);
    kc.auth_infos.retain(|a| Some(&a.name) == user.as_ref());
    if let Some(ns) = namespace {
        for c in kc.contexts.iter_mut().filter(|c| c.name == context) {
            if let Some(ctx) = c.context.as_mut() {
                ctx.namespace = Some(ns.to_string());
            }
        }
    }
    kc
}

/// Longest ServiceAccount token lifetime handed out, in hours.
pub const MAX_TOKEN_HOURS: i64 = 24;

/// A kubeconfig that authenticates as a ServiceAccount, with a token from the
/// TokenRequest API (expires after `hours`, at most a day). Saved to ~/Downloads, private.
pub async fn service_account_kubeconfig(
    client: Client,
    context: String,
    ns: String,
    sa: String,
    hours: i64,
) -> Result<std::path::PathBuf> {
    let hours = hours.clamp(1, MAX_TOKEN_HOURS);
    let kc = kubeconfig()?;
    let ctx = kc
        .contexts
        .iter()
        .find(|c| c.name == context)
        .and_then(|c| c.context.clone())
        .context("context not in kubeconfig")?;
    let cluster = kc
        .clusters
        .iter()
        .find(|c| c.name == ctx.cluster)
        .and_then(|c| c.cluster.clone())
        .context("cluster not in kubeconfig")?;
    let token = run(async move {
        let body = serde_json::json!({"apiVersion": "authentication.k8s.io/v1", "kind": "TokenRequest", "spec": {"expirationSeconds": hours * 3600}});
        let req = http::Request::post(format!("/api/v1/namespaces/{ns}/serviceaccounts/{sa}/token")).header("content-type", "application/json").body(serde_json::to_vec(&body)?)?;
        let resp: serde_json::Value = client.request(req).await?;
        let token = resp.pointer("/status/token").and_then(|v| v.as_str()).context("no token returned")?.to_string();
        Ok((token, ns, sa))
    })
    .await?;
    let (token, ns, sa) = token;
    let name = format!("{context}-{ns}-{sa}");
    let c = standalone_cluster(&cluster);
    let config = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": [{"name": name, "cluster": c}],
        "users": [{"name": name, "user": {"token": token}}],
        "contexts": [{"name": name, "context": {"cluster": name, "user": name, "namespace": ns}}],
        "current-context": name,
    });
    let stem = format!("kubeconfig-{}", safe_file_part(&name));
    Ok(save_new(&crate::paths::downloads_dir(), &stem, "yaml", crate::yaml::to_string(&config)?.as_bytes())?)
}

#[cfg(test)]
mod tests {
    use kube::config::Kubeconfig;

    /// An aggregated API whose backend is down answers 503 at once: so must the client,
    /// not after minutes of retries (#742).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_503_comes_back_at_once() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = conn.read(&mut buf).await;
                let body = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"service unavailable","reason":"ServiceUnavailable","code":503}"#;
                let res = format!(
                    "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = conn.write_all(res.as_bytes()).await;
            }
        });
        let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
        let client = super::client(config, "test".into(), false, false).unwrap();
        let read =
            client.request_text(http::Request::get("/apis/metrics.k8s.io/v1beta1/nodes").body(Vec::new()).unwrap());
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), read).await;
        let err = answer.expect("the 503 should come back at once").expect_err("a 503 is an error");
        assert!(matches!(err, kube::Error::Api(ref s) if s.code == 503), "{err}");
    }

    /// The meter is outside kube's decompression: a gzipped answer counts the bytes it
    /// decompresses to, and one time to its last byte once it is read.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_meter_counts_an_answer_decompressed() {
        use std::io::Write as _;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let text = "x".repeat(10_000);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(text.as_bytes()).unwrap();
        let body = gz.finish().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = conn.read(&mut buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = conn.write_all(head.as_bytes()).await;
                let _ = conn.write_all(&body).await;
            }
        });
        let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
        let client = super::client(config, "gzip-test".into(), false, false).unwrap();
        let get = http::Request::get("/api/v1/namespaces/shop/configmaps/big").body(Vec::new()).unwrap();
        let read = tokio::time::timeout(std::time::Duration::from_secs(5), client.request_text(get)).await;
        assert_eq!(read.expect("the answer should come at once").unwrap(), text);
        let snapshot = super::meter::snapshot(super::meter::now_minute());
        let (_, _, stats) = snapshot
            .classes
            .iter()
            .find(|(c, k, _)| c == "gzip-test" && *k == super::meter::Class::List)
            .expect("the request is counted");
        assert_eq!((stats.count, stats.bytes, stats.last_byte.count()), (1, 10_000, 1));
        let heavy = snapshot.heaviest.iter().find(|h| h.context == "gzip-test").expect("the request is listed");
        assert_eq!((heavy.path.as_str(), heavy.bytes), ("/api/v1/namespaces/{namespace}/configmaps/{name}", 10_000));
    }

    /// A context whose login command is `sh -c script`, given an OIDC client secret in its
    /// arguments as kubelogin is and another in its environment, with `MARK` set to `mark`.
    /// Its stderr is kept, not shown.
    fn login_by(script: &str, mark: &std::path::Path) -> kube::Config {
        let var = |name: &str, value: &str| {
            std::collections::HashMap::from([
                ("name".to_string(), name.to_string()),
                ("value".to_string(), value.to_string()),
            ])
        };
        let mut config = kube::Config::new("http://127.0.0.1:1".parse().unwrap());
        config.auth_info.exec = Some(kube::config::ExecConfig {
            api_version: Some("client.authentication.k8s.io/v1".into()),
            command: Some("sh".into()),
            args: Some(vec!["-c".into(), script.into(), "login".into(), "--oidc-client-secret=s3cr3t-arg".into()]),
            env: Some(vec![var("LOGIN_ENV", "s3cr3t-env"), var("MARK", &mark.to_string_lossy())]),
            drop_env: Some(vec!["S3CR3T_DROPPED".into()]),
            interactive_mode: Some(kube::config::ExecInteractiveMode::Never),
            ..Default::default()
        });
        config
    }

    const LOGIN_FAILED: &str = "the login command `sh` failed (exit 3): error: refresh token expired";

    /// A login command that fails while the client is built: the error says its program, exit
    /// code and last stderr line, never its arguments, environment or output (#827).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_login_command_keeps_its_secrets() {
        let script = "echo \"token: $LOGIN_ENV\"; echo 'warning: no cached token' >&2; \
                      echo 'error: refresh token expired' >&2; exit 3";
        let mark = std::env::temp_dir().join("recouvrance-login-unused");
        let Err(e) = super::client(login_by(script, &mark), "test".into(), false, false) else {
            panic!("the login command fails");
        };
        assert_eq!(crate::k8s::short_error(&e), LOGIN_FAILED);
        assert_eq!(format!("{e:#}"), LOGIN_FAILED);
        assert!(!format!("{e:?}").contains("s3cr3t"), "{e:?}");
    }

    /// One that fails when it runs again to refresh the token, on a request: the same (#827).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_command_failing_on_refresh_keeps_its_secrets() {
        let mark = std::env::temp_dir().join(format!("recouvrance-login-{}", uuid::Uuid::new_v4().simple()));
        // The first run logs in, with a token expired already; every run after fails.
        let script = r#"if [ -e "$MARK" ]; then echo "$LOGIN_ENV"; echo 'error: refresh token expired' >&2; exit 3; fi
touch "$MARK"
echo '{"apiVersion":"client.authentication.k8s.io/v1","kind":"ExecCredential","status":{"token":"s3cr3t-token","expirationTimestamp":"2020-01-01T00:00:00Z"}}'"#;
        let client = super::client(login_by(script, &mark), "test".into(), false, false).unwrap();
        let read = client.request_text(http::Request::get("/version").body(Vec::new()).unwrap()).await;
        let _ = std::fs::remove_file(mark);
        let e = read.expect_err("the token refresh fails");
        assert_eq!(e.to_string(), format!("ServiceError: {LOGIN_FAILED}"));
        assert!(!format!("{e:?}").contains("s3cr3t"), "{e:?}");
        assert_eq!(crate::k8s::short_error(&anyhow::Error::from(e)), LOGIN_FAILED);
    }

    /// A login command that is not there, as when it is not on the `PATH` the app was started
    /// with: the error names it and says why it could not start (#827).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_command_that_is_not_there_is_named() {
        let mut config = login_by("exit 0", &std::env::temp_dir().join("recouvrance-login-unused"));
        config.auth_info.exec.as_mut().unwrap().command = Some("/nonexistent/recouvrance-login".into());
        let Err(e) = super::client(config, "test".into(), false, false) else {
            panic!("the login command is not there");
        };
        let said = crate::k8s::short_error(&e);
        assert!(said.starts_with("the login command `recouvrance-login` could not be started: "), "{said}");
        assert!(said.contains("os error 2"), "{said}");
    }

    /// A proxy kube can't use, by its scheme or for having none (an `HTTPS_PROXY` that curl
    /// reads as http): the error of building the client names it by its host and port, never
    /// its user and password, however it is printed (#859).
    #[test]
    fn a_proxy_s_password_stays_out_of_the_connect_error() {
        let cases = [
            ("socks5h://user:secret@proxy.corp:1080", "socks5h://proxy.corp:1080/"),
            ("user:secret@proxy.corp:3128", "proxy.corp:3128"),
        ];
        for (url, shown) in cases {
            let mut config = kube::Config::new("https://127.0.0.1:1".parse().unwrap());
            config.proxy_url = Some(url.parse().unwrap());
            // kube's own error prints the URL whole.
            let Err(raw) = kube::Client::try_from(config.clone()) else { panic!("kube uses {url}") };
            assert!(raw.to_string().contains("user:secret@"), "{raw}");
            let Err(e) = super::client(config, "test".into(), false, false) else { panic!("kube uses {url}") };
            assert_eq!(crate::k8s::short_error(&e), format!("configured proxy {shown} uses an unsupported protocol"));
            for said in [crate::k8s::error_chain(&e), format!("{e:#}"), format!("{e:?}"), format!("{e:#?}")] {
                assert!(!said.contains("secret") && !said.contains("user:"), "{said}");
                assert!(said.contains("proxy.corp:"), "{said}");
            }
        }
    }

    /// A password of digits up to an unescaped `#` reads as a port in the URL kube keeps
    /// (`user:1234`): the proxy's text, as written in the kubeconfig, tells that it was cut, and
    /// only the scheme is shown then (#889).
    #[test]
    fn a_proxy_password_cut_at_a_hash_stays_out_of_the_connect_error() {
        let url = "socks5h://user:1234#secret@proxy.corp:1080";
        let kc = Kubeconfig::from_yaml(&format!(
            "clusters: [{{name: c, cluster: {{server: https://127.0.0.1:1, proxy-url: '{url}'}}}}]\n\
             contexts: [{{name: ctx, context: {{cluster: c}}}}]\n"
        ))
        .unwrap();
        // The kubeconfig's text comes before `HTTPS_PROXY`.
        let text = super::proxy_text(&kc, "ctx");
        assert_eq!(text.as_deref(), Some(url));
        let connect = |cut: bool| {
            let mut config = kube::Config::new("https://127.0.0.1:1".parse().unwrap());
            config.proxy_url = Some(url.parse().unwrap());
            let Err(e) = super::client(config, "test".into(), false, cut) else { panic!("kube uses {url}") };
            e
        };
        // From the URL kube keeps alone, the password reads as a port.
        assert!(format!("{:#}", connect(false)).contains("user:1234"));
        let e = connect(text.is_some_and(|t| t.contains('#')));
        assert_eq!(crate::k8s::short_error(&e), "configured proxy socks5h://… uses an unsupported protocol");
        for said in [crate::k8s::error_chain(&e), format!("{e:#}"), format!("{e:?}"), format!("{e:#?}")] {
            assert!(!said.contains("1234") && !said.contains("user"), "{said}");
        }
    }

    /// A tool given a private kubeconfig sees one context, its cluster and its user: never
    /// another cluster's credentials, even with a cluster or user of the same name missing.
    #[test]
    fn a_private_kubeconfig_holds_one_context_only() {
        let kc = Kubeconfig::from_yaml(
            "clusters: [{name: a, cluster: {server: 'https://a'}}, {name: b, cluster: {server: 'https://b'}}]\n\
             users: [{name: ua, user: {token: ta}}, {name: ub, user: {token: tb}}]\n\
             contexts: [{name: ctx-a, context: {cluster: a, user: ua, namespace: one}}, {name: ctx-b, context: {cluster: b, user: ub}}]\n\
             current-context: ctx-b\n",
        )
        .unwrap();
        let names = |kc: &Kubeconfig| {
            (
                kc.contexts.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
                kc.clusters.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
                kc.auth_infos.iter().map(|a| a.name.clone()).collect::<Vec<_>>(),
            )
        };
        let only = super::only_context(kc.clone(), "ctx-a", None);
        assert_eq!(names(&only), (vec!["ctx-a".to_string()], vec!["a".to_string()], vec!["ua".to_string()]));
        assert_eq!(only.current_context.as_deref(), Some("ctx-a"));
        let namespace = |kc: &Kubeconfig| kc.contexts[0].context.as_ref().and_then(|c| c.namespace.clone());
        assert_eq!(namespace(&only).as_deref(), Some("one"));
        let only = super::only_context(kc.clone(), "ctx-a", Some("two"));
        assert_eq!(namespace(&only).as_deref(), Some("two"));
        let only = super::only_context(kc.clone(), "ctx-b", Some("two"));
        assert_eq!(names(&only), (vec!["ctx-b".to_string()], vec!["b".to_string()], vec!["ub".to_string()]));
        // A context not there: nothing of the others.
        let only = super::only_context(kc, "gone", None);
        assert_eq!(names(&only), (vec![], vec![], vec![]));
    }
}
