#!/usr/bin/env bash
# The speed part of the release check (AGENTS.md, "Before a release"): the last release's dev
# build against this checkout's, on one cluster, read only, printed as the table to post on the
# release PR.
#
#   scripts/release-bench.sh <last-tag> <context> [scratch-dir]
#       [--argocd <context> <server> <token-file> | --argocd-cli <context> <config-dir>]
#
# Builds: each is a release build with `--features dev`, kept in
# ${XDG_CACHE_HOME:-~/.cache}/recouvrance-bench/<name>/recouvrance, so the next check reuses it:
# the last tag's under its tag (built once, from a worktree of the tag), this checkout's under
# v<its Cargo.toml version> when that version has no tag yet (the release PR: it is the next
# check's "before"), else under `head`. A kept build is reused while its source tree is the
# same. Builds use the main checkout's target dir, one at a time (AGENTS.md, Building).
#
# Runs, each instance with its own scratch XDG folders and MCP port (never 47070):
# - timings, the builds alternated over two rounds (before, after, then after, before): the
#   pods list (RECOUVRANCE_SMOKE), the Problems scan twice (RECOUVRANCE_PROBLEMS=twice), the
#   Workloads overview (RECOUVRANCE_DASH=1), going back to a list
#   (RECOUVRANCE_BACKTIME=pods,deployments,2), the first rows after a connect with one context
#   and with a context that can't be reached (RECOUVRANCE_FIRSTROWS=1), the whole app's memory
#   with the pods list on screen (RECOUVRANCE_METER=1);
# - two find_problems calls 60 s apart through the agents' MCP server, one build after the other;
# - the Problems page on screen for BENCH_MINUTES (10) with one window, then two
#   (RECOUVRANCE_WINDOWS=2, on builds that have it), every build at once: each process counts
#   its own requests, so they take 10 minutes, not 40;
# - with --argocd, the Argo CD page against that API server (its address, as
#   `https://argocd.example:8443`, and a file holding a token), the context of its cluster
#   connected: from its first open the list's first rows and all of them, a search typed, a
#   filter changed, an environment opened to its cards, its Sync popup, its Sync diff, History
#   and Jobs dialogs (RECOUVRANCE_ARGOTIME=1, or BENCH_ARGO_ENV), each with the requests and MB
#   the Argo CD API answered and the memory; then the list on screen for BENCH_ARGO_MINUTES (5),
#   every build at once (RECOUVRANCE_ARGOTIME=watch). Each instance reads only that server: its
#   own scratch settings and tokens file, no argocd CLI config (ARGOCD_CONFIG_DIR is empty;
#   with BENCH_ARGO_INSECURE=1, for a server with a self-signed certificate, it holds only that
#   server marked `--insecure`, with no token). Without --argocd the section is skipped with a
#   note. A build without the hook (an older tag) gets n/a.
# - with --argocd-cli instead, the same against the servers of the argocd CLI config in
#   <config-dir> (the developer's own login, read in place, never copied). Every Argo CD run
#   sets RECOUVRANCE_ARGO_READ_ONLY_LOGIN=1, so the CLI is never run to renew that login and
#   nothing is written under its folder; a build without that switch could renew and rotate it,
#   so it is not run against a CLI config at all and gets n/a (the last tag, say: the numbers
#   of the build of this checkout are then the baseline). An expired CLI login is not renewed:
#   log in with the CLI first.
#
# Read only: write mode stays off, and the agent made for find_problems may only get and list.
#
# BENCH_PARTS picks the parts (default: all of them):
#   smoke problems dash back first unreachable memory find_problems rate argo argo_rate
# BENCH_MINUTES: how long the request-rate runs last (default 10).
# BENCH_ROUNDS: how many rounds of timings (default 2).
# BENCH_ARGO_INSECURE=1: don't check the Argo CD server's certificate (a self-signed one).
# BENCH_BEFORE, BENCH_AFTER: a dev build to measure instead of the last tag's or this
# checkout's (the tag with a hook cherry-picked onto it, say).
#
#   scripts/release-bench.sh --self-test
#
# runs the table's parser over sample log lines and checks the table (CI runs it).
set -euo pipefail

usage() {
    sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'
    exit "${1:-0}"
}
if [ "${1:-}" = "--self-test" ]; then
    logs=$(mktemp -d)
    trap 'rm -rf "$logs"' EXIT
    # Times as the builds log them: a `Duration`'s `{:?}` is in s, ms, µs or ns by its size.
    printf '%s\n' "first scan: 15 problems in 51.995769ms, 21 requests, 0 MB received" \
        "second scan: 15 problems in 2.5ms, 20 requests, 0 MB received" >"$logs/problems1-before.log"
    printf '%s\n' "first scan: 340 problems in 12.345678s, 900 requests, 85 MB received" \
        "second scan: 340 problems in 812.5µs, 3 requests, 0 MB received" >"$logs/problems1-after.log"
    echo "dashboard load 1: 19.451179ms ok=true" >"$logs/dash1-before.log"
    echo "dashboard load 1: 850ns ok=true" >"$logs/dash2-before.log"
    echo "dashboard load 1: 1.5s ok=true" >"$logs/dash1-after.log"
    printf '%s\n' "listed at=1.2s" "Lists and reads: 12 requests (0 failed), 3.4 MB" >"$logs/smoke1-before.log"
    echo "round 1: back to pods: rows at 15 ms, live at 230 ms, 4 requests, 0.2 MB read, RSS 300 MB" \
        >"$logs/back1-after.log"
    printf '%s\n' "first-rows: ctx rows at 0.41s" "first-rows: ctx listed at 0.93s" >"$logs/first1-after.log"
    # The table's own Python, taken from below.
    table=$(sed -n '/^python3 -I - "$out\/logs"/,/^PY$/p' "$0" | sed '1d;$d')
    got=$(python3 -I -c "$table" "$logs" v1 v2 2)
    want=$(
        cat <<'TABLE'
| Measure | v1 | v2 | |
|---|---|---|---|
| Pods list, all namespaces (`RECOUVRANCE_SMOKE`): listed | 1.2s | n/a |  |
| ↳ requests / MB | 12 / 3.4 | n/a |  |
| Problems scan (`RECOUVRANCE_PROBLEMS=twice`): first | 52 ms | 12.3 s |  |
| ↳ second scan | 2.50 ms | 0.81 ms |  |
| ↳ requests / MB, first then second | 21 / 0, then 20 / 0 | 900 / 85, then 3 / 0 |  |
| ↳ problems found | 15 | 340 |  |
| Workloads overview (`RECOUVRANCE_DASH=1`) | 19 ms; 0.00 ms | 1.50 s |  |
| ↳ requests / MB | n/a; n/a | n/a |  |
| ↳ peak memory (MB) | n/a; n/a | n/a |  |
| Back to pods after deployments (`RECOUVRANCE_BACKTIME`): rows / live | n/a | 15 ms / 230 ms |  |
| ↳ requests, MB on each return | n/a | 4, 0.2 MB |  |
| First rows after a connect, one context (`RECOUVRANCE_FIRSTROWS=1`): rows / listed | n/a | 0.41s / 0.93s |  |
TABLE
    )
    if [ "$got" != "$want" ]; then
        diff <(echo "$want") <(echo "$got") >&2 || true
        echo "release-bench --self-test: the table isn't the one expected (< expected, > got)" >&2
        exit 1
    fi
    echo "release-bench --self-test: ok"
    exit 0
fi
[ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ] && usage
positional=()
argo_context="" argo_server="" argo_token="" argo_cli=""
while [ $# -gt 0 ]; do
    case $1 in
    --argocd)
        [ $# -ge 4 ] || usage 1
        argo_context=$2 argo_server=${3%/} argo_token=$4
        shift 4
        ;;
    --argocd-cli)
        [ $# -ge 3 ] || usage 1
        argo_context=$2 argo_cli=$3
        shift 3
        ;;
    -h | --help) usage ;;
    *)
        positional+=("$1")
        shift
        ;;
    esac
done
[ ${#positional[@]} -ge 2 ] || usage 1

tag=${positional[0]}
context=${positional[1]}
out=${positional[2]:-$(mktemp -d -t recouvrance-bench.XXXXXX)}
parts=${BENCH_PARTS:-smoke problems dash back first unreachable memory find_problems rate argo argo_rate}
argo_minutes=${BENCH_ARGO_MINUTES:-5}
[ -z "$argo_token" ] || [ -s "$argo_token" ] || {
    echo "release-bench: the Argo CD token file $argo_token is empty or missing" >&2
    exit 1
}
[ -z "$argo_cli" ] || [ -s "$argo_cli/config" ] || {
    echo "release-bench: no argocd CLI config in $argo_cli" >&2
    exit 1
}
[ -z "$argo_cli" ] || [ -z "$argo_server" ] || usage 1
minutes=${BENCH_MINUTES:-10}
rounds=${BENCH_ROUNDS:-2}
cache=${XDG_CACHE_HOME:-$HOME/.cache}/recouvrance-bench
repo=$(git rev-parse --show-toplevel)
main=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
kubeconfig=${KUBECONFIG:-$HOME/.kube/config}

want() { [[ " $parts " == *" $1 "* ]]; }
say() { printf '%s %s\n' "$(date +%T)" "$*" >&2; }

mkdir -p "$out/logs" "$cache"
git -C "$repo" rev-parse --verify --quiet "$tag^{commit}" >/dev/null || {
    echo "release-bench: no tag $tag (git fetch --tags?)" >&2
    exit 1
}

# --- Builds ---------------------------------------------------------------------------------

# Build the checkout at $1 into $2/recouvrance, one build at a time on this machine.
build() {
    local src=$1 dest=$2 target="$main/target"
    mkdir -p "$target" "$dest"
    exec 8>"$target/.pre-push.lock"
    flock 8
    while pgrep -x cargo >/dev/null; do
        say "waiting for another cargo to finish"
        sleep 20
    done
    say "building $src (release, --features dev)"
    # The target dir is shared with other checkouts: a source file older than the last build
    # there would pass for built, so the crate is always compiled again.
    touch "$src/src/main.rs"
    (cd "$src" && CARGO_TARGET_DIR="$target" CARGO_BUILD_JOBS=$(($(nproc) / 2)) \
        cargo build --locked --release --features dev)
    cp "$target/release/recouvrance" "$dest/recouvrance.new"
    mv "$dest/recouvrance.new" "$dest/recouvrance"
    exec 8>&-
}

# Whether the kept build in $1 was made from the tree of commit $2.
kept() {
    [ -x "$1/recouvrance" ] && [ -f "$1/tree" ] && [ "$(cat "$1/tree")" = "$(git -C "$repo" rev-parse "$2^{tree}")" ]
}

before_dir="$cache/$tag"
if [ -n "${BENCH_BEFORE:-}" ]; then
    before=$BENCH_BEFORE
elif ! kept "$before_dir" "$tag"; then
    wt=$(mktemp -d -t recouvrance-bench-src.XXXXXX)
    git -C "$repo" worktree add --detach --quiet "$wt" "$tag"
    build "$wt" "$before_dir"
    git -C "$repo" worktree remove --force "$wt"
    git -C "$repo" rev-parse "$tag^{tree}" >"$before_dir/tree"
fi
before=${before:-$before_dir/recouvrance}

if [ -n "${BENCH_AFTER:-}" ]; then
    after=$BENCH_AFTER
    after_name=$(basename "$after")
else
    [ -z "$(git -C "$repo" status --porcelain --untracked-files=no)" ] || {
        echo "release-bench: commit or stash the changes first: the build is kept by commit" >&2
        exit 1
    }
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$repo/Cargo.toml" | head -1)
    after_name=head
    git -C "$repo" rev-parse --verify --quiet "v$version^{commit}" >/dev/null || after_name="v$version"
    after_dir="$cache/$after_name"
    if ! kept "$after_dir" HEAD; then
        build "$repo" "$after_dir"
        git -C "$repo" rev-parse "HEAD^{tree}" >"$after_dir/tree"
    fi
    after="$after_dir/recouvrance"
    after_name="$after_name ($(git -C "$repo" rev-parse --short HEAD))"
fi
say "before: $before"
say "after:  $after"

# --- Running one instance -------------------------------------------------------------------

# A scratch config for one instance, `$out/xdg/<name>`: its own folders and MCP port $2 (never
# 47070, the user's own Recouvrance's), write mode off.
scratch() {
    local dir="$out/xdg/$1"
    mkdir -p "$dir/config/recouvrance" "$dir/data" "$dir/cache"
    [ -f "$dir/config/recouvrance/agents.json" ] ||
        printf '{"port": %d, "version": 1}\n' "$2" >"$dir/config/recouvrance/agents.json"
    echo "$dir"
}

# run <label> <binary> <xdg> <snapshot seconds | smoke> [VAR=value...]: one run, its output in
# logs/<label>.log, with its wall time at the end.
run() {
    local label=$1 bin=$2 xdg=$3 mode=$4
    shift 4
    local log="$out/logs/$label.log" start end
    say "run $label"
    start=$(date +%s.%N)
    if [ "$mode" = smoke ]; then
        env XDG_CONFIG_HOME="$xdg/config" XDG_DATA_HOME="$xdg/data" XDG_STATE_HOME="$xdg/data" \
            XDG_CACHE_HOME="$xdg/cache" KUBECONFIG="$kubeconfig" "$@" \
            timeout 900 "$bin" >"$log" 2>&1 || echo "EXIT $?" >>"$log"
    else
        mkdir -p "$out/shots"
        env XDG_CONFIG_HOME="$xdg/config" XDG_DATA_HOME="$xdg/data" XDG_STATE_HOME="$xdg/data" \
            XDG_CACHE_HOME="$xdg/cache" KUBECONFIG="$kubeconfig" "$@" \
            timeout $((minutes * 60 + 900)) "$bin" --snapshot "$out/shots/$label.png" "$mode" >"$log" 2>&1 ||
            echo "EXIT $?" >>"$log"
    fi
    end=$(date +%s.%N)
    echo "WALL $(echo "$end - $start" | bc)" >>"$log"
}

xdg_before=$(scratch before 47199)
xdg_after=$(scratch after 47198)
bin_of() { if [ "$1" = before ]; then echo "$before"; else echo "$after"; fi; }
xdg_of() { if [ "$1" = before ]; then echo "$xdg_before"; else echo "$xdg_after"; fi; }

# A context that refuses connections, next to the real ones.
unreachable="$out/unreachable.yaml"
cat >"$unreachable" <<'EOF'
apiVersion: v1
kind: Config
clusters:
  - name: bench-unreachable
    cluster: {server: "https://127.0.0.1:1"}
users:
  - name: bench-unreachable
    user: {token: unused}
contexts:
  - name: bench-unreachable
    context: {cluster: bench-unreachable, user: bench-unreachable}
EOF

# --- Timings, alternated --------------------------------------------------------------------

for i in $(seq 1 "$rounds"); do
    order="before after"
    [ $((i % 2)) -eq 0 ] && order="after before"
    for b in $order; do
        bin=$(bin_of $b) xdg=$(xdg_of $b)
        ! want smoke || run "smoke$i-$b" "$bin" "$xdg" smoke RECOUVRANCE_SMOKE="$context"
        ! want problems || run "problems$i-$b" "$bin" "$xdg" smoke RECOUVRANCE_SMOKE="$context" RECOUVRANCE_PROBLEMS=twice
        ! want dash || run "dash$i-$b" "$bin" "$xdg" smoke RECOUVRANCE_SMOKE="$context" RECOUVRANCE_DASH=1
        ! want back || run "back$i-$b" "$bin" "$xdg" 8 RECOUVRANCE_CONTEXT="$context" RECOUVRANCE_BACKTIME=pods,deployments,2
        ! want first || run "first$i-$b" "$bin" "$xdg" 30 RECOUVRANCE_CONTEXT="$context" RECOUVRANCE_FIRSTROWS=1
        if want unreachable; then
            kubeconfig="${KUBECONFIG:-$HOME/.kube/config}:$unreachable" \
                run "unreachable$i-$b" "$bin" "$xdg" 40 RECOUVRANCE_CONTEXT="$context,bench-unreachable" RECOUVRANCE_FIRSTROWS=1
        fi
        ! want memory || run "memory$i-$b" "$bin" "$xdg" 45 RECOUVRANCE_CONTEXT="$context" RECOUVRANCE_METER=1
    done
done

# --- Two find_problems calls 60 s apart -----------------------------------------------------

# mcp <port> <token-file> <log>: initialize, then find_problems, 60 s, find_problems again.
mcp() {
    python3 -I - "$1" "$2" "$context" >"$3" 2>&1 <<'PY' || true
import json, sys, time, urllib.request

port, token, context = sys.argv[1], open(sys.argv[2]).read().strip(), sys.argv[3]
url = f"http://127.0.0.1:{port}/mcp"
session = None

def post(msg):
    global session
    headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
               "Authorization": "Bearer " + token}
    if session:
        headers["Mcp-Session-Id"] = session
    req = urllib.request.Request(url, json.dumps(msg).encode(), headers)
    with urllib.request.urlopen(req, timeout=600) as r:
        session = r.headers.get("Mcp-Session-Id") or session
        body = r.read().decode()
    data = [json.loads(l[5:]) for l in body.splitlines() if l.startswith("data:") and l[5:].strip()]
    return data or ([json.loads(body)] if body.strip().startswith("{") else [])

for _ in range(60):  # the app's MCP server starts with it
    try:
        post({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "release-bench", "version": "1"}}})
        break
    except OSError:
        time.sleep(1)
post({"jsonrpc": "2.0", "method": "notifications/initialized"})
for n in (1, 2):
    if n == 2:
        time.sleep(60)
    t = time.time()
    r = post({"jsonrpc": "2.0", "id": n, "method": "tools/call",
              "params": {"name": "find_problems", "arguments": {"context": context}}})
    took = time.time() - t
    res = (r[-1].get("result") or r[-1].get("error")) if r else {}
    text = " | ".join(c.get("text", "") for c in res.get("content", [])) if isinstance(res, dict) else str(res)
    rows = max(0, len(text.splitlines()) - 1)
    print(f"find_problems {n}: {took:.2f}s error={res.get('isError') if isinstance(res, dict) else None} lines={rows}")
    print("  " + text.splitlines()[0][:200] if text else "  (empty)")
PY
}

if want find_problems; then
    for b in before after; do
        port=47197
        [ $b = after ] && port=47196
        bin=$(bin_of $b) xdg=$(scratch "fp-$b" $port)
        token="$xdg/token"
        [ -s "$token" ] || XDG_CONFIG_HOME="$xdg/config" XDG_DATA_HOME="$xdg/data" "$bin" agent-create bench "$context" >"$token"
        # Reads only: get and list, on the context measured.
        cat >"$xdg/config/recouvrance/rules.yaml" <<EOF
version: 2
agents:
  bench:
    allow:
      - "get,list * --context $context"
EOF
        chmod 600 "$xdg/config/recouvrance/rules.yaml"
        (
            sleep 60
            mcp "$port" "$token" "$out/logs/find_problems-$b.mcp"
        ) &
        run "find_problems-$b" "$bin" "$xdg" 200 RECOUVRANCE_CONTEXT="$context" RECOUVRANCE_METER=1
        wait
    done
fi

# --- Requests per minute, every instance at once --------------------------------------------

if want rate; then
    secs=$((minutes * 60))
    say "Problems page on screen for $minutes minutes, every build at once"
    port=47195
    for b in before after; do
        bin=$(bin_of $b)
        run "rate1-$b" "$bin" "$(scratch "rate1-$b" $port)" 5 RECOUVRANCE_CONTEXT="$context" \
            RECOUVRANCE_PAGE=problems RECOUVRANCE_INPUT="wait:$secs" RECOUVRANCE_METER=1 &
        if grep -qa RECOUVRANCE_WINDOWS "$bin"; then
            run "rate2-$b" "$bin" "$(scratch "rate2-$b" $((port - 1)))" 5 RECOUVRANCE_CONTEXT="$context" \
                RECOUVRANCE_WINDOWS=2 RECOUVRANCE_PAGE=problems RECOUVRANCE_INPUT="wait:$secs" RECOUVRANCE_METER=1 &
        fi
        port=$((port - 2))
    done
    wait
fi

# --- The Argo CD page -----------------------------------------------------------------------

# argo_scratch <name> <port>: a scratch config that reads only the Argo CD server given, with
# its token, and no argocd CLI config.
argo_scratch() {
    local dir
    dir=$(scratch "$1" "$2")
    mkdir -p "$dir/argocd"
    python3 -I - "$dir/config/recouvrance" "$argo_server" "$argo_token" "$dir/argocd" \
        "${BENCH_ARGO_INSECURE:-}" <<'PY'
import json, os, sys

folder, server, token_file, cli_dir, insecure = sys.argv[1:6]
settings = os.path.join(folder, "settings.json")
s = json.load(open(settings)) if os.path.exists(settings) else {}
s["argocd_api_servers"] = [server]
s.setdefault("last_seen_version", "999.0.0")  # no What's new over the page
json.dump(s, open(settings, "w"), indent=2)
tokens = os.path.join(folder, "argocd-api-tokens.json")
fd = os.open(tokens, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w") as f:
    json.dump({server: open(token_file).read().strip()}, f)
# Settings has no `--insecure`: an argocd CLI entry for the same server says it, without a
# token (the one above is used, so the CLI is never run to renew it).
if insecure == "1":
    host = server.split("://", 1)[1]
    with open(os.path.join(cli_dir, "config"), "w") as f:
        f.write(
            f"contexts:\n- name: bench\n  server: '{host}'\n  user: bench\n"
            f"current-context: bench\nservers:\n- server: '{host}'\n  insecure: true\n"
            "users:\n- name: bench\n  auth-token: ''\n"
        )
PY
    echo "$dir"
}

# argo_run <label> <build> <port> <RECOUVRANCE_ARGOTIME value>: one Argo CD run, with the
# argocd CLI never run to renew a login and nothing written under its folder. Against a CLI
# config (--argocd-cli), only a build with that switch runs.
argo_run() {
    local label=$1 bin=$2 port=$3 spec=$4 xdg cli
    if [ -n "$argo_cli" ]; then
        if ! grep -qa RECOUVRANCE_ARGO_READ_ONLY_LOGIN "$bin"; then
            say "Argo CD: $label skipped: the build has no RECOUVRANCE_ARGO_READ_ONLY_LOGIN and could renew the CLI's login: n/a"
            return
        fi
        xdg=$(scratch "$label" "$port")
        python3 -I - "$xdg/config/recouvrance" <<'PY'
import json, os, sys

settings = os.path.join(sys.argv[1], "settings.json")
s = json.load(open(settings)) if os.path.exists(settings) else {}
s.setdefault("last_seen_version", "999.0.0")  # no What's new over the page
json.dump(s, open(settings, "w"), indent=2)
PY
        cli=$argo_cli
    else
        xdg=$(argo_scratch "$label" "$port")
        cli=$xdg/argocd
    fi
    ARGOCD_CONFIG_DIR="$cli" run "$label" "$bin" "$xdg" 3 RECOUVRANCE_ARGO_READ_ONLY_LOGIN=1 \
        RECOUVRANCE_CONTEXT="$argo_context" RECOUVRANCE_ARGOTIME="$spec"
}

argo_runs() {
    if [ -z "$argo_server" ] && [ -z "$argo_cli" ]; then
        say "Argo CD: skipped (no --argocd <context> <server> <token-file> or --argocd-cli <context> <config-dir>)"
        return
    fi
    if want argo; then
        for i in $(seq 1 "$rounds"); do
            order="before after"
            [ $((i % 2)) -eq 0 ] && order="after before"
            for b in $order; do
                bin=$(bin_of $b)
                if ! grep -qa RECOUVRANCE_ARGOTIME "$bin"; then
                    say "Argo CD: $b has no RECOUVRANCE_ARGOTIME: n/a"
                    continue
                fi
                port=47191
                [ $b = after ] && port=47190
                argo_run "argo$i-$b" "$bin" $port "${BENCH_ARGO_ENV:-1}"
            done
        done
    fi
    if want argo_rate; then
        say "Argo CD list on screen for $argo_minutes minutes, every build at once"
        port=47189
        for b in before after; do
            bin=$(bin_of $b)
            grep -qa RECOUVRANCE_ARGOTIME "$bin" || continue
            argo_run "argorate-$b" "$bin" $port "watch:$((argo_minutes * 60))" &
            port=$((port - 1))
        done
        wait
    fi
}
argo_runs

# --- The table ------------------------------------------------------------------------------

python3 -I - "$out/logs" "$tag" "$after_name" "$rounds" >"$out/table.md" <<'PY'
import os, re, sys

logs, tag, after, rounds = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])

def read(name):
    p = os.path.join(logs, name)
    return open(p, encoding="utf-8", errors="replace").read() if os.path.exists(p) else None

def runs(part, b):
    return [t for t in (read(f"{part}{i}-{b}.log") for i in range(1, rounds + 1)) if t is not None]

def groups(pat, t):
    m = re.search(pat, t)
    return m.groups() if m else None

def first(pat, t):
    g = groups(pat, t)
    return g[0] if g else None

def mib(kb):
    return None if kb is None else str(round(int(kb) / 1024))

# A Rust `Duration` as `{:?}` prints it: the unit changes with the size (1.5s, 52.1ms, 19µs, 850ns).
DURATION = r"([\d.]+(?:s|ms|µs|μs|us|ns))\b"
UNITS = {"s": 1, "ms": 1e-3, "µs": 1e-6, "μs": 1e-6, "us": 1e-6, "ns": 1e-9}

def took(d, digits=1):
    """A logged duration in seconds, or in ms under a second (a small cluster's times)."""
    if d is None:
        return None
    n, unit = re.fullmatch(r"([\d.]+)(\D+)", d).groups()
    s = float(n) * UNITS[unit]
    return f"{s:.{digits}f} s" if s >= 1 else f"{s * 1000:.{0 if s >= 0.01 else 2}f} ms"

def pair(pat, fmt="{} / {}"):
    return lambda t: (lambda g: fmt.format(*g) if g else None)(groups(pat, t))

def metered(t):
    """What the run's RECOUVRANCE_METER lines add up to: requests and MB, every cluster."""
    lines = re.findall(r"^api .+?: (\d+) requests, \d+ failed, ([\d.]+) MB", t, re.M)
    return sum(int(r) for r, _ in lines), sum(float(m) for _, m in lines)

rows = []

def row(name, part, f, note=""):
    cells = []
    for b in ("before", "after"):
        values = [f(t) for t in runs(part, b)]
        cells.append("; ".join(v or "n/a" for v in values) if values else "n/a")
    if cells != ["n/a", "n/a"]:
        rows.append((name, *cells, note))

READS = r"Lists and reads: (\d+) requests \(\d+ failed\), ([\d.]+) MB"
row("Pods list, all namespaces (`RECOUVRANCE_SMOKE`): listed", "smoke", lambda t: first(r"listed at=([\d.]+s)", t))
row("↳ requests / MB", "smoke", pair(READS))
row("↳ peak memory (MiB)", "smoke", lambda t: mib(first(r"VmHWM:\s+(\d+)", t)))
row("Problems scan (`RECOUVRANCE_PROBLEMS=twice`): first", "problems",
    lambda t: took(first(r"first scan: .*? in " + DURATION, t)))
row("↳ second scan", "problems", lambda t: took(first(r"second scan: .*? in " + DURATION, t)))
row("↳ requests / MB, first then second", "problems",
    lambda t: (lambda f, s: f"{f[0]} / {f[1]}, then {s[0]} / {s[1]}" if f and s else None)(
        groups(r"first scan: .*?, (\d+) requests, (\d+) MB", t), groups(r"second scan: .*?, (\d+) requests, (\d+) MB", t)))
row("↳ problems found", "problems", lambda t: first(r"first scan: (\d+) problems", t))
row("Workloads overview (`RECOUVRANCE_DASH=1`)", "dash", lambda t: took(first(r"dashboard load 1: " + DURATION, t), 2))
row("↳ requests / MB", "dash", pair(READS))
row("↳ peak memory (MB)", "dash", lambda t: first(r"peak (\d+) MB", t))
row("Back to pods after deployments (`RECOUVRANCE_BACKTIME`): rows / live", "back",
    lambda t: " · ".join(f"{r} / {l}" for r, l in re.findall(r"back to pods: rows at (\d+ ms), live at (\d+ ms)", t)) or None)
row("↳ requests, MB on each return", "back",
    lambda t: " · ".join(f"{r}, {m} MB" for r, m in re.findall(r"back to pods: .*?, (\d+) requests, ([\d.]+) MB", t)) or None)
row("↳ first visit to deployments: rows / live", "back", pair(r"round 1: deployments: rows at (\d+ ms), live at (\d+ ms)"))
row("First rows after a connect, one context (`RECOUVRANCE_FIRSTROWS=1`): rows / listed", "first",
    pair(r"first-rows: \S+ rows at ([\d.]+s)[\s\S]*?first-rows: \S+ listed at ([\d.]+s)"))
row("↳ plus a context that refuses connections", "unreachable",
    pair(r"first-rows: (?!bench-unreachable)\S+ rows at ([\d.]+s)[\s\S]*?first-rows: (?!bench-unreachable)\S+ listed at ([\d.]+s)"),
    "the reachable one's rows don't wait")
row("Pods list on screen 45 s, badge scanning (`RECOUVRANCE_METER=1`): peak memory (MiB)", "memory",
    lambda t: mib(first(r"peak memory \(VmHWM\): (\d+) kB", t)))
row("↳ requests / MB", "memory", lambda t: (lambda r, m: f"{r:,} / {m:,.0f}" if r else None)(*metered(t)))

def answered(b):
    m = read(f"find_problems-{b}.mcp")
    if m is None:
        return None
    calls = re.findall(r"find_problems \d: ([\d.]+)s error=(\S+)", m)
    return ", then ".join(f"{s} s" + ("" if e in ("False", "None") else " (error)") for s, e in calls) or "no answer"

cells = [answered(b) for b in ("before", "after")]
if any(cells):
    rows.append(("Two `find_problems` 60 s apart, app on the pods list", *(c or "n/a" for c in cells),
                 "the second answers from the first's scan"))

def rate(t):
    if t is None:
        return None
    reqs, mb = metered(t)
    wall = first(r"WALL ([\d.]+)", t)
    if not reqs or not wall:
        return None
    minutes = float(wall) / 60
    peak = mib(first(r"peak memory \(VmHWM\): (\d+) kB", t))
    return f"{reqs / minutes:,.0f}/min ({reqs:,} in {minutes:.1f} min), {mb / minutes:,.0f} MB/min, peak {peak} MiB"

for n, label in ((1, "one window"), (2, "two windows on the same context")):
    cells = [rate(read(f"rate{n}-{b}.log")) for b in ("before", "after")]
    if any(cells):
        rows.append((f"Problems page on screen, {label}", *(c or "n/a" for c in cells), "run at the same time"))

ARGO = r"argo-time: {}: (\d+) ms, (\d+) requests, ([\d.]+) MB, RSS \d+ MB, peak (\d+) MB"

def argo(step, what="time"):
    def f(t):
        g = groups(ARGO.format(re.escape(step)), t)
        if not g:
            return None
        ms, reqs, mb, peak = g
        return {"time": f"{int(ms) / 1000:.2f} s", "cost": f"{reqs} / {float(mb):.2f} MB", "peak": peak}[what]
    return f

def argo_frame(step):
    return lambda t: first(rf"argo-time: {re.escape(step)} frame: median ([\d.]+ ms)", t)

row("Argo CD list, first open (`RECOUVRANCE_ARGOTIME`): first rows / all rows", "argo",
    lambda t: (lambda a, b: f"{a} / {b}" if a and b else None)(argo("first rows")(t), argo("all rows")(t)))
row("↳ environments, Applications", "argo", lambda t: first(r"argo-time: all rows: .*?; (\d+ environments, \d+ Applications)", t))
row("↳ Argo CD API requests / MB, peak memory (MB)", "argo",
    lambda t: (lambda c, p: f"{c}, {p}" if c else None)(argo("all rows", "cost")(t), argo("all rows", "peak")(t)))
row("↳ a frame of the list (median)", "argo", argo_frame("list"))
row("Search typed a key at a time: all keys / slowest key", "argo",
    lambda t: (lambda a, k: f"{a} / {k} ms" if a else None)(argo("search")(t), first(r"slowest key (\d+) ms", t)))
row("Filter changed (out of sync): rows drawn", "argo", argo("filter"))
row("Environment opened: cards / Versions read", "argo",
    lambda t: (lambda a, b: f"{a} / {b}" if a and b else None)(argo("environment cards")(t), argo("environment settled")(t)))
row("↳ Argo CD API requests / MB to its Versions", "argo", argo("environment settled", "cost"))
row("↳ a frame of the environment page (median)", "argo", argo_frame("environment"))
row("Sync popup: the Application read", "argo", argo("sync popup"))
row("↳ requests / MB, a frame (median)", "argo",
    lambda t: (lambda c, f: f"{c}, {f}" if c else None)(argo("sync popup", "cost")(t), argo_frame("sync popup")(t)))
for which, label in (("diff", "Sync diff"), ("history", "History"), ("jobs", "Jobs")):
    row(f"{label} dialog: first frame / a frame (median)", "argo",
        lambda t, w=which: (lambda a, f: f"{a} / {f}" if a else None)(argo(f"{w} dialog")(t), argo_frame(f"{w} dialog")(t)))

def argo_rate(t):
    if t is None:
        return None
    g = groups(r"argo-watch: (\d+) s: ([\d.]+) requests/min, ([\d.]+) MB/min, rows worked out (\d+) times "
               r"\((\d+) ms off the UI thread, (\d+) ms on it\), RSS \d+ MB, peak (\d+) MB", t)
    if not g:
        return None
    secs, rpm, mbpm, n, off, on, peak = g
    return f"{rpm}/min, {mbpm} MB/min, rows worked out {n} times ({off} ms off the UI thread, {on} ms on it), peak {peak} MB"

cells = [argo_rate(read(f"argorate-{b}.log")) for b in ("before", "after")]
if any(cells):
    rows.append(("Argo CD list on screen (`RECOUVRANCE_ARGOTIME=watch`)", *(c or "n/a" for c in cells), "run at the same time"))

print(f"| Measure | {tag} | {after} | |")
print("|---|---|---|---|")
for name, b, a, note in rows:
    print(f"| {name} | {b} | {a} | {note} |")
failed = [f for f in sorted(os.listdir(logs)) if f.endswith(".log") and re.search(r"^EXIT \d+", read(f), re.M)]
if failed:
    print()
    print("Runs that ended with an error (see their logs): " + ", ".join(failed))
PY

cat "$out/table.md"
say "logs and snapshots in $out; the table in $out/table.md"
