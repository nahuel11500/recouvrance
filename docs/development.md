# Development

## Build

The latest stable Rust (`rustup update stable`). On Linux, install the libraries gpui needs:

```sh
sudo apt install pkg-config clang cmake libfontconfig-dev libfreetype-dev libxkbcommon-dev \
  libxkbcommon-x11-dev libwayland-dev libvulkan-dev libx11-xcb-dev libxcb1-dev
```

```sh
cargo run              # debug build
cargo run --release    # what you would use daily
scripts/install.sh     # installs ~/.local/bin/recouvrance and a desktop entry
```

## Checks (what CI runs)

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --features dev -- -D warnings
cargo test --workspace --features dev
cargo deny check        # licenses, advisories, sources (cargo install cargo-deny)
typos                   # spelling (cargo install typos-cli)
```

## Developer tools (`--features dev`)

The `dev` feature adds tools that are not part of the app. The `RECOUVRANCE_*` variables below are
read only in `dev` builds; a release build ignores them.

**Snapshots**: render the real UI off-screen to a PNG, against a real cluster:

```sh
RECOUVRANCE_CONTEXT=kind-dev RECOUVRANCE_KIND=pods RECOUVRANCE_NS=default RECOUVRANCE_SELECT=0 \
RECOUVRANCE_TAB=logs cargo run --features dev -- --snapshot out.png 8
```

Useful variables: `RECOUVRANCE_PAGE` (`apply`, `settings`, `cluster`, `access`, `assistant-dock`…),
`RECOUVRANCE_FILTER`, `RECOUVRANCE_ACT` (comma-separated hooks, see `src/app/demo.rs` and
`src/details/demo.rs`; `timeline:all` shows every event on the Timeline, `page:argo,argo-example`
shows the Argo CD dashboard on a made-up example, no real data (`argo-example-expired`: after its
login expired; `argo-example-view:resources`, or `sync`, `history`, `details`: one of its
views; `argo-example-view:all`: its Overview with every part unfolded; `argo-example-sync:running`, `:failed`
or `:done`: its Sync dialog, `:opened` the sync running opened with no journal (times from Argo CD's data), `:presync`
one opened while Argo CD deletes the last run of its PreSync hook, `:running-card` the Overview during that sync, `:running-stop` what Stop the sync says of it; `argo-example-dialog:diff`, or `problems`, `pods`, `jobs`, `jobs-failed`, `history`: one of
its details in its dialog), `page:argo,argo-journal-example`
its sync journal, `page:argo,argo-example-list` its list of environments,
`page:argo,argo-example-overview` its overview, `page:argo,argo-example-diff` a grouped diff, and
`page:argo,argo-sync-example-oos` (or `-example`, `-example-oos-armed`) its grouped sync, and
`-example-running` or `-example-done` the same once sent, followed resource by resource), `RECOUVRANCE_INPUT`
(`click:x,y;key:enter;wait:2`, `move:x,y` to hover, `drag:x1,y1,x2,y2` and `selected:` to print the text a drag selected; `shot:name.png` saves a frame next to the snapshot, for
recordings), `RECOUVRANCE_WRITES=1`, `RECOUVRANCE_DARK=1`, `RECOUVRANCE_ZOOM`,
`RECOUVRANCE_SIZE=1000x800` (the window's size, 1500x920 by default), and `RECOUVRANCE_METER=1`, which prints at the end what the run cost: each cluster's API requests and
bytes by kind, the heaviest requests, and the peak memory. Point `XDG_CONFIG_HOME` at a scratch
folder to keep your settings untouched. Give it another MCP port too
(`{"port": 47199, "version": 1}` in `$XDG_CONFIG_HOME/recouvrance/agents.json`), so it doesn't
take 47070 from the Recouvrance you have open.

`RECOUVRANCE_BACKTIME=pods,deployments[,rounds]` in a snapshot run lists the first kind, then the
second, then goes back to the first, `rounds` times (2 by default). Each return prints when its rows
showed and when it was live, the requests it sent (as Settings → API requests counts them) and the
process's resident memory (Linux):

```sh
RECOUVRANCE_CONTEXT=kind-dev RECOUVRANCE_BACKTIME=pods,deployments,3 cargo run --features dev -- --snapshot out.png 8
```

`RECOUVRANCE_WINDOWS=2` opens a second window on the same contexts, drawn like the first and put
on the same `RECOUVRANCE_PAGE`: what a second window costs, its scans shared with the first.

`RECOUVRANCE_FIRSTROWS=1` prints to stderr, from the moment a connect starts, when each cluster's
first rows reach the table and when its list is complete. With a context that can't be reached
among the ones connected, it shows whether the others' rows wait for it:

```sh
RECOUVRANCE_CONTEXT=kind-dev,unreachable RECOUVRANCE_FIRSTROWS=1 cargo run --features dev -- --snapshot out.png 40
```

`RECOUVRANCE_ARGOTIME=1` times the Argo CD page from its first open: the list's first rows
and all of them, a search typed a key at a time (`RECOUVRANCE_ARGOTIME_SEARCH`, `prod` by
default), a filter changed, the environment of the most Applications opened (`=<name>` for
another) to its cards and its Versions card, its Sync popup to the Application read, and its
Sync diff, History and Jobs dialogs. Each step prints, on lines starting with `argo-time:`, its
time, the requests and bytes the Argo CD API servers answered by path shape (an Application's
name left out, so a request sent per Application adds up on one line), and the memory.
`RECOUVRANCE_ARGOTIME=watch:<seconds>` leaves the list on screen that long instead, then prints
its requests and MB per minute, how often its rows were worked out again, and the peak memory.
`RECOUVRANCE_METER=1` also prints the Argo CD API's requests (`argo-api` lines):

```sh
RECOUVRANCE_CONTEXT=kind-dev RECOUVRANCE_ARGOTIME=1 cargo run --features dev -- --snapshot out.png 3
```

`RECOUVRANCE_REQUESTS=<seconds>` counts what the page on screen asks of the API server: once the
other variables have set it up (a detail page opened with `RECOUVRANCE_SELECT`, say), the problem
badge stops counting (its scans would hide the page's requests), the counts of Settings → API
requests start again, and after that many seconds the run prints the requests and bytes of each
kind, the heaviest requests, and the process's memory (`VmRSS`, `VmHWM`).

**Smoke checks**: `RECOUVRANCE_SMOKE=<context> cargo run --features dev` lists types and watches
pods in every namespace: when the list is complete and live (`listed at=`), it prints what the
requests read so far and the peak memory (Linux); add `RECOUVRANCE_LISTTIME=1`, `RECOUVRANCE_PROBLEMS=1` (the Problems scan's time and, on
Linux, the process's peak memory, the Argo CD Applications deploying there included;
`RECOUVRANCE_PROBLEMS=kinds` runs each kind's check alone, then the Argo CD one, each with its own
peak; `RECOUVRANCE_PROBLEMS=twice` runs two scans in a row, each with its time, requests and
bytes), `RECOUVRANCE_EVENTS=<seconds>` (the Timeline's "All events" on every namespace for
that long, then what it cost), or dry runs such as `RECOUVRANCE_NODESHELLDRY=<node>` (see
`src/dev/smoke.rs`).
`RECOUVRANCE_PODRES=<seconds>` reads the usage bars' requests and limits of every pod for that long,
and `RECOUVRANCE_CLUSTERLOAD=<rounds>` loads the cluster overview that many times in a row; both then
print what their requests read (as Settings → API requests counts it) and the peak memory (`VmHWM`).
`RECOUVRANCE_DASH=<runs>` loads the Workloads overview that many times in a row: each part as it
arrives with its counts, then each load's requests and bytes received (the heaviest requests too)
and the peak memory (Linux).

**Timings**: `RECOUVRANCE_TIMINGS=1` prints to stderr every 10 seconds where the time went (frames,
table filtering, watch batches, the assistant's API requests) and, for the assistant with an API
key, its input tokens: uncached, written to the prompt cache and read from it.

**Argo CD with your own login**: `RECOUVRANCE_ARGO_READ_ONLY_LOGIN=1` keeps a test instance (a
release check, a bench) from renewing, rotating or rewriting the argocd CLI's login it reads through
`ARGOCD_CONFIG_DIR` (or the CLI's default folder). The app never runs the argocd CLI then (running it
renews an expired session with the CLI's refresh token, which logs your own CLI and app out), and
writes nothing under the CLI's config folder. The token is used as it is: once it has expired or is
refused, the page says to log in again, and nothing more. Set it on every test instance that reads a
real Argo CD with your login.

**README screenshots** live on the `media` branch, so `main` stays small. Take them on a throwaway
kind cluster with demo workloads, never a real one (names of clusters, namespaces and objects show).
Use a scratch `XDG_CONFIG_HOME` and `XDG_DATA_HOME` too, so your settings and agent activity stay out
of the picture.

## Fuzzing

`fuzz/` holds [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for the code that reads
untrusted text: the table filter (`filter`), Kubernetes quantities (`quantity`) and YAML (`yaml`,
which also checks that what the YAML view writes reads back as the same value). They build the
app's own `src/filter_syntax.rs` and `crates/recouvrance-core/src/{quantity,glob,yaml}.rs` through
`#[path]`, so those files may only use std, regex and serde. ClusterFuzzLite runs them
(`.clusterfuzzlite/`, `.github/workflows/fuzz.yml`): 5 minutes after each push to `main` that
touches the code, 30 every week. Locally, with a nightly toolchain:

```sh
cargo install cargo-fuzz
cargo +nightly fuzz run filter -- -max_total_time=60
```

## Testing writes

Use a throwaway cluster, never a shared one:

```sh
kind create cluster --name recouvrance-dev
RECOUVRANCE_CONTEXT=kind-recouvrance-dev cargo run --features dev
```

## Code conventions

- `cargo fmt` (see `rustfmt.toml`) and clippy clean.
- Modules by concern; files under ~800 lines. UI in `app/`, `details/`, `overview/`, `ui/`; API
  calls in `k8s/`; logic that can be unit-tested in plain modules (`diagnose`, `rbac`, `schema`…).
- Comments explain *why*; doc comments on public items say what they return.
- Writes always go through a confirmation that shows the `kubectl` equivalent, and a dry run when
  the API allows it.

## Maintainers

`main` is protected by the ruleset in `.github/rulesets/main.json` (pull requests with squash
merges, linear and signed history, the `CI result` check) and release tags by
`.github/rulesets/tags.json` (only repository admins create, move or delete `v*` tags).
`scripts/protect-main.sh` creates or updates both by name, so run it again after changing them
(rulesets need a public repository or a paid GitHub plan).

### Releases

The flow is in [CONTRIBUTING](../CONTRIBUTING.md#releases): merge the *Release vX.Y.Z* pull request
that release-plz opens. Behind it:

- **Workflows.** `release-plz.yml` opens the release pull request, or brings it up to date with
  `main`, every two hours and when it is run by hand (Actions → Release-plz → Run workflow), so the
  pull request's CI runs then rather than on every push to `main`. Once it is merged, the run on that push
  pushes the tag through the GitHub API and drafts the GitHub release. The tag starts `release.yml` (generated by dist), which builds the archives, the install
  script and the updater, calls `linux-packages.yml` for the `.deb` and AppImage, then uploads
  everything and publishes the release. release-plz does nothing until the repository variable
  `RELEASES_ENABLED` is `true`, and without its tags `release.yml` never starts.
- **Release notes.** Before merging the release pull request, read its changelog: add the pull
  requests that fixed an issue labelled `security` to the Security parser of `release-plz.toml`
  (they are listed first, under Security; SECURITY.md promises it), and skip internal lines there.
  release-plz regenerates the pull request each time it is run, so a hand edit of its changelog is
  lost. Before merging, check it is at most two hours behind `main` (or run it by hand), so the
  release has every change.
- **The `release` environment** holds the release secrets. Both release-plz jobs run in it, and its
  deployment branch rule (`main` only) keeps every other branch and workflow away from them. Keep
  release secrets out of the repository-level secrets: `release.yml` calls `linux-packages.yml`
  with `secrets: inherit` (dist writes that line), which passes repository secrets, not environment
  ones.
  - `RELEASE_PLZ_TOKEN`: a fine-grained token of a repository admin (the tag ruleset lets admins
    through), for this repository only, with contents and pull requests: write. A personal token
    rather than `GITHUB_TOKEN`, because events made with `GITHUB_TOKEN` start no workflow: the tag
    must start `release.yml` and the release pull request must get CI.
  - `CARGO_REGISTRY_TOKEN`: only for a first crates.io publish (below); not set today.
- **GitHub only.** `release-plz.toml` sets `publish = false` and `git_only = true` for the crate:
  releases go to GitHub only, nothing is published to crates.io, and versions come from the `v*`
  tags. A release on GitHub can be deleted (release and tag) if something is wrong; a crates.io
  version never can.
- **Publishing to crates.io, if decided: token first, then trusted publishing.** Trusted publishing
  (OIDC, no stored token) only works for a crate that already exists, so:
  1. Create a crates.io token scoped to `recouvrance` with **publish-new** and publish-update,
     store it as `CARGO_REGISTRY_TOKEN` in the `release` environment (or run `cargo publish` by
     hand once), then remove the `[[package]]` section of `release-plz.toml` in the release pull
     request. Without the token the publish job fails, so no tag and no binaries.
  2. Once the crate is on crates.io, add a trusted publisher in its settings: owner `nahuel11500`,
     repository `recouvrance`, workflow `release-plz.yml`, environment `release`.
  3. Delete the `CARGO_REGISTRY_TOKEN` secret and revoke the token on crates.io. Without it, the
     publish job gets a short-lived token through `id-token: write`.
- **dist.** `.github/workflows/release.yml` was generated by dist, then edited by hand (its header
  lists the changes), so `dist-workspace.toml` sets `allow-dirty = ["ci"]` and dist doesn't
  overwrite it. Set what you can through dist's config (such as `github-custom-job-permissions`
  for the packages job); after changing `dist-workspace.toml` or upgrading dist
  (`dist selfupdate`), regenerate into a scratch file and port the changes to `release.yml` by
  hand. Dependabot skips it (`exclude-paths` in `.github/dependabot.yml`); its actions are pinned
  in `[dist.github-action-commits]`.
- **Pinned tools.** Workflows that hold write tokens or secrets (`release-plz.yml`,
  `linux-packages.yml`, `pr-title.yml`) pin actions by commit SHA, with the version in a comment;
  Dependabot updates both. `linux-packages.yml` also checks appimagetool and the AppImage runtime
  against pinned sha256 sums: to update them, download the new assets, compute their sha256 and
  replace the URL and sum together.
- **Attestations.** dist attests the archives (`github-attestations`) and `linux-packages.yml`
  attests the `.deb` and AppImage. Check any of them with
  `gh attestation verify <file> --repo nahuel11500/recouvrance`.

### Launch checklist

Before the first release of the public repository:

1. Make the repository public; add the topics `kubernetes`, `mcp`, `rust`, `gpui`, `desktop`.
2. Run `scripts/protect-main.sh` (both rulesets).
3. Settings → Code security: enable secret scanning, push protection and private vulnerability
   reporting (SECURITY.md and the code of conduct send reports there).
4. Settings → Actions → General: require approval for workflows from fork pull requests of all
   outside collaborators.
5. Settings → Environments: create `release`, deployment branches limited to `main`, with the
   secret `RELEASE_PLZ_TOKEN`.
6. Set the repository variable `RELEASES_ENABLED` to `true`. The next push to `main` tags `v0.0.1`
   (no tag exists yet), opens its GitHub release and starts the release build: a test release,
   GitHub only.

Releases stay GitHub only until the crate is published to crates.io (above).
