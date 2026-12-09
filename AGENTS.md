# Notes for coding agents

## Building

- **Check locally what you can before pushing.** The pre-push hook (below) runs what CI runs on
  a PR: format, spelling, licenses, clippy with and without the `dev` feature, and the tests.
  A push that CI then refuses costs a round trip of several minutes. While working, build
  only what you need, with the narrowest command (one test) and `--profile ci` (no debug
  info). Worktrees share one target dir, so touch `src/main.rs` first or cargo may run
  another worktree's build. The end-to-end run on kind and macOS run on `main` after the
  merge; when a run on `main` fails, fixing it comes before anything else.
- **Logic without UI lives in its own crates** (`crates/`), which build and test without gpui
  in seconds: `recouvrance-rules` (the agent rule engine, rules.yaml) and `recouvrance-core`
  (settings.json loading, the kubeconfig merge, the write gate's rules, `podspec`,
  `pod_selection`, condition polarity, `age_seconds`, and the paths, private files and YAML
  helpers they use). Change and test them there with `cargo test -p recouvrance-rules` (or
  `-p recouvrance-core`): the app isn't compiled. The app re-exports them where their modules
  were (`mcp::rules_file`, `settings`, `k8s::gate`...); its gpui and cluster glue stays in the
  app. Keep these crates free of gpui, kube's client and the app's types.
- **Push through the pre-push hook.** Once per checkout: `git config core.hooksPath scripts/hooks`.
  Before each push it runs CI's PR checks: `cargo fmt --check`, `typos`, `cargo deny`, then
  clippy (with and without `dev`) and the tests, with half the cores, after any other cargo
  build, and with a scratch `XDG_CONFIG_HOME` and no kubeconfig. Fix what it finds and push
  again. Never skip it with `--no-verify`; `PRE_PUSH_QUICK=1` (only the checks that don't
  compile) is for a push that changes no code, such as docs.
- **Use at most half the machine's cores.** Set the job count on every cargo command
  that compiles (build, run, test, clippy, check, doc), and the test threads on every test run
  (`cargo test` and `cargo mutants` otherwise run one test thread per core):

  ```bash
  CARGO_BUILD_JOBS=$(( $(nproc) / 2 )) cargo build --release --features dev
  CARGO_BUILD_JOBS=$(( $(nproc) / 2 )) RUST_TEST_THREADS=$(( $(nproc) / 2 )) cargo test
  ```

  A release build links with thin LTO in one codegen unit and takes several minutes;
  with every core busy the machine becomes unusable for the person working on it.
- **One build at a time.** Several agents or worktrees may share the machine. Before
  starting a build, check that no other is running (`pgrep -a cargo`) and wait for it to
  finish: two builds at half the cores each take all of them. Never get around a busy build
  with another `--profile`, `--target-dir` or `CARGO_TARGET_DIR`: a new one rebuilds every
  dependency (gpui, wgpu...) from scratch, in parallel with the others.
- Only the full run on `main` builds the docs, so a doc comment with a bare `<word>` (read as an
  HTML tag) breaks `main`, not the PR: put it in backticks.

## Pull requests

- One issue per PR, branched from `origin/main`, never stacked. The body says `Fixes #<n>.`
  with that issue's number: a wrong number closes the wrong issue when the PR merges.
- Confirm the bug on current `main` before fixing it; an audit report can be wrong or already
  fixed.
- Fix every copy of the bug. The same logic often lives twice (a page and its MCP tool, the
  form and the Apply view): search for the pattern before calling it done.
- Check the default case doesn't regress: one cluster, all namespaces accessible, no agent
  rules. A fix for the narrow case has broken the common one before.
- Fix the cause, not the reported case: about 10 of the 56 bugs of the fourth audit round
  were regressions or incomplete fixes from the round before, each tested only on the
  reported case. Write the test for the rule the code must keep (a `proptest!` when it is
  "for every input"), then make it pass.
- Review the change, not the codebase: each PR's diff is reviewed as it lands, fixes
  included. Whole-codebase audits are not repeated; bug reports from users set the
  priorities for the long tail.
- Merge without asking: once the diff has been reviewed, squash merge it as soon as `CI result`
  passes (`gh pr checks <n> --watch`, then `gh pr merge <n> --squash`; check with
  `gh pr view <n> --json state`). Don't bring the branch up to date first unless GitHub says it
  conflicts: main's full run checks the combination, and updating every PR after each merge
  only queues CI runs. A failing CI is fixed on the branch, never merged around.
  Then watch the run on `main`: if it fails, fix it right away in a new PR. Dependabot's PRs
  merge the same way once their CI passes on the current `main`.
- Nothing is tried in the running app before merging; the test before a release is (see
  below).
- `gh pr edit` fails on this repository (Projects classic); change a PR's title or body with
  `gh api -X PATCH repos/nahuel11500/recouvrance/pulls/<n> -f body=...`.

## Before a release

The release is the *chore: release vX.Y.Z* PR that release-plz opens; it is merged only after
an agent has used the app end to end and found nothing blocking:

- Build once with `--features dev` (the rules under Building apply) and drive the real app with
  the developer tools in [docs/development.md](docs/development.md#developer-tools---features-dev):
  snapshots, `RECOUVRANCE_ACT` hooks and `RECOUVRANCE_INPUT` clicks, with `XDG_CONFIG_HOME` in a
  scratch folder. Give that instance its own MCP port before starting it
  (`echo '{"port": 47199, "version": 1}' > "$XDG_CONFIG_HOME/recouvrance/agents.json"`): on the
  default 47070 it takes the port of the user's own Recouvrance, whose agents then can't connect.
- Cover every feature and fix merged since the last tag (`git log <last tag>..origin/main`,
  and the PRs it names), then the main paths of [docs/features.md](docs/features.md): switching
  and combining contexts and namespaces, tables, a detail page and its tabs, logs, shells,
  Problems, Apply, Settings, the agents' MCP server.
- Against real clusters, only read. Writes, shells and deletes are tried on a kind cluster (or
  on another cluster only when the user says so).
- A test instance that reads a real Argo CD with the developer's own argocd CLI login runs with
  `RECOUVRANCE_ARGO_READ_ONLY_LOGIN=1`: it then never runs the argocd CLI, which would renew that
  login, rotate its refresh token and log the developer's own CLI and app out.
- Measure speed against the last release, once per release rather than per PR, with
  `scripts/release-bench.sh <last tag> <context> [scratch folder]` on the release PR's branch
  (read-only; a cluster the user named for measurements, else kind). It builds the last tag
  once and keeps each release's dev build in `~/.cache/recouvrance-bench/<tag>` (the release
  PR's own as its new version, the next check's "before"), runs both builds alternately for
  the timings (pods list, the Problems scan twice, the Workloads overview, going back to a
  list, the first rows after a connect with one context and with one that can't be reached,
  the app's memory), two `find_problems` calls 60 s apart (the second answers from the first's
  scan), and the Problems page on screen for 10 minutes with one window and with two, every
  build at once since each counts its own requests. It prints the before/after table: post it
  on the release PR with what the numbers mean. `--help` says how to run some parts only.

  A hook the last tag doesn't have yet has no "before" number that once (`n/a`): cherry-pick
  the commit that added it onto the tag and pass that build as `BENCH_BEFORE`, or post the new
  numbers alone as the baseline. A measurement the script doesn't make yet goes into the
  script, not into a one-off. The end-to-end pass can use the script's build of the release PR
  (`~/.cache/recouvrance-bench/v<version>/recouvrance`). A clear regression is a bug like any
  other: file it, and say whether it blocks.
- File an issue for each bug found, with what was done and a snapshot; don't fix them in the
  same pass. Then say whether the release can go, and which issues block it.

## Use the shared helpers

Each of these replaced several hand-written copies that disagreed. Use them instead of a new
copy; if one doesn't fit, extend it.

- **Async loads in a view: `crate::latest::Latest`.** One per kind of load. `spawn` /
  `spawn_in` replaces (and cancels) the running one, so a slow old result never lands over a
  newer one; `cancel` when the input goes away (a document with no kind, other pods).
- **Writes from the UI:** every request of the UI's clients passes `k8s::gate::WriteGate`,
  which refuses writes and shells while write mode is off, or always on a context set
  read-only in Settings → Contexts, at the moment they are sent. A write path outside the
  gated clients (helm, a plugin, a local kubectl, Argo CD's API) checks
  `k8s::gate::refusal(context)` right before it sends, not `ui_writes()` alone, and
  `details::not_read_only` before it asks. Turn write mode on or off with
  `details::set_writes`, never by setting the `WriteMode` global alone. The agents' MCP
  server builds its clients with `connect_for_agents` (no gate: their rules decide, except on
  a read-only context).
- **Agent writes:** call `recheck` (or `stale_reason`) right before the cluster call. It
  decides again on the agent's current rules, so changes made while the call waited count. A
  write to a read-only context is refused before the rules decide (`authorize_inner`,
  `stale_reason` and `stop_check`): a new agent write path goes through them.
- **A pod's requests and limits: `k8s::podspec`.** `of_value` / `LeanSpec::effective` with
  `Count::Scheduled` (what a node reserves: init containers count) or `Count::Running` (to
  set usage against). `podspec::total` adds them up over pods. It covers sidecars, init
  containers, overhead and pod-level resources; don't add up `spec.containers` by hand.
- **Which pods an object selects: `k8s::pod_selection`.** It handles a Service, a PDB (no
  selector is none, `{}` is all), a NetworkPolicy and workloads. An operator it doesn't know
  selects nothing.
- **Condition polarity: `status::true_is_bad` / `true_is_good`.** One list for every page,
  table and check.
- **Durations from kubectl columns: `k8s::age_seconds`.**
- **Deletes are pinned to the object picked:** pass its uid to `k8s::delete` /
  `delete_with`. A re-created object with the same name is left alone.
- **Loading config fails closed.** settings.json keeps every field that reads, and a context
  whose protection is unknown is protected. An unreadable agents.json is kept aside and agent
  access starts off. A rule without an `effect` denies. New config files should do the same:
  never let a read error turn into "allowed" or "not protected".

## Tests

- When a fix's logic can be tested without a cluster, add a test that fails without the fix.
- View behaviour over time (late results, reloads) can be tested with `#[gpui_kit::test]` and
  a `TestAppContext` (see `src/latest.rs`). Those tests need the `dev` feature:
  `#[cfg(all(test, feature = "dev"))]`.
- The write guards are tested against a real cluster in `src/e2e.rs` (write mode, an agent's
  rules through the MCP server, the kill switch during a drain); CI's kind job runs them on
  every push to `main`. Extend them when you add a write path. Locally, against a kind cluster:
  `RECOUVRANCE_E2E_CONTEXT=kind-x XDG_CONFIG_HOME=$(mktemp -d) cargo test --features dev -- --ignored --test-threads 1 e2e::`.
- Rules that must hold for every input get a `proptest!`. The subsystems that broke again and
  again have them; extend them when you change those, and add a case before fixing a bug there:
  - the agent rule engine (`recouvrance-rules`, `policy::properties`; its strategies are
    `policy::strategies`) and rules.yaml (`rules_file::properties`: round trips, unknown keys,
    missing sections, edits on disk during an edit in the app);
  - the kubeconfig merge (`recouvrance-core`, `kubeconfig::name_properties`,
    `merge_properties`: files reordered, shrinking, empty, corrupt or deleted between reads);
  - settings.json loading (`recouvrance-core`, `settings::properties`: bad values, bad
    protection entries, a broken file).
- Mutation testing ([cargo-mutants](https://mutants.rs)) shows code the tests run without
  checking. `.cargo/mutants.toml` leaves out the views, dev-only code and the demo hooks, and
  uses the `ci` profile with the `dev` feature. Run it on one file you changed (the rules under
  Building apply; `--in-place` reuses the target dir instead of copying the tree):

  ```bash
  CARGO_BUILD_JOBS=$(( $(nproc) / 2 )) RUST_TEST_THREADS=$(( $(nproc) / 2 )) cargo mutants --in-place --workspace -f crates/recouvrance-core/src/podspec.rs
  ```

  The mutants no test caught are in `mutants.out/missed.txt`: add a test that fails on each
  one, or leave it when the change can't matter. `cargo mutants --list --workspace -f <file>` counts them
  without building. CI runs it on each PR's diff (*Mutants (PR)*, advisory: the missed ones
  are in its job summary) and over the whole tree every Saturday (*Mutants (weekly)*, in
  shards; the *Missed mutants* job lists them all).

## Bugs that keep coming back

Most fixed bugs were one of these. Check for them in new code.

- **Stale async results.** A task's result arrives after the user picked another chart, range,
  release or search. Keep the task handle so a new request replaces (and cancels) the old one,
  and check the result still matches the current choice before applying it. Don't reuse one
  `_task` slot for unrelated work: storing a new task drops, and cancels, the running one.
- **Several clusters.** Key objects by context, namespace and name, never by name alone. One
  cluster's error must not hide another's results (no `collect::<Result<Vec<_>>>()` across
  clusters), and a flag such as "forbidden" must not depend on which cluster answered last.
- **One failure taking everything down.** A down APIService, an add-on API group or one
  unreachable cluster should be skipped and reported, not fail discovery or the whole list.
  Don't hide errors with `unwrap_or_default()` either: say what failed.
- **API groups.** Check a kind with its real group (`networking.k8s.io` for NetworkPolicy, not
  `""`), and prefer the built-in kind when a CRD has the same short name.
- **Condition polarity.** For most conditions `True` is good, but for some (`ReplicaFailure`,
  `DisruptionTarget`, `MemoryPressure`...) `True` is bad. Don't color by `True`/`False` alone.
- **Rounding time.** `secs / 86400` rounds toward zero, so "expired 3 hours ago" reads as
  "0 days". Use `div_euclid`.
- **Streams of bytes.** Don't decode each read with `from_utf8_lossy`: a character can be split
  across two reads.
- **YAML documents.** Find document breaks with `yaml::doc_start` (it handles `--- # comment`),
  or `split_docs` in the Apply view, not a local check for an exact `---` line.
