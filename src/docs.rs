//! Embedded documentation: `plant docs [TOPIC]`.

pub const TOPICS: &[(&str, &str, &str)] = &[
    ("manifest", "The ci-controls.toml format", MANIFEST),
    ("verdicts", "When a control passes or fails", VERDICTS),
    ("exit-codes", "What plant's exit code means", EXIT_CODES),
    ("mechanics", "Scratch copies, plants, timeouts", MECHANICS),
    (
        "guard",
        "plant guard: no fork PR reaches a self-hosted runner",
        GUARD,
    ),
    (
        "census",
        "plant census: which required checks a plant turned red",
        CENSUS,
    ),
];

pub fn list() -> String {
    let mut s = String::from("Topics (plant docs <topic>):\n");
    for (name, about, _) in TOPICS {
        s.push_str(&format!("  {name:<12} {about}\n"));
    }
    s
}

pub fn topic(name: &str) -> Option<&'static str> {
    TOPICS.iter().find(|t| t.0 == name).map(|t| t.2)
}

pub const EXIT_CODES: &str = "\
Exit codes:
  0  every control passed
  1  a control failed, or the manifest has no controls (nothing was compared)
  2  could not run: bad manifest, unknown --only id, git missing, no commit
";

const MANIFEST: &str = r#"ci-controls.toml lives at the repository root: an array of [[control]] tables.

  [[control]]
  id      = "empty-artifact-list"                # unique
  check   = "Verification gate"                  # the CI check it protects (reporting)
  run     = "python3 tools/run_verification.py"  # shell command, run from the scratch root
  plant   = "ci-controls/empty-artifact-list"    # directory overlaid onto the scratch copy
  expect  = "fail"                               # optional; the only accepted value
  stderr_or_stdout_matches = "nothing ran"       # optional regex over the planted output
  timeout  = 300                                 # optional, seconds per run
  baseline = true                                # optional; false skips the green half
  shallow_git = false                            # optional; true gives the copy a depth-1 .git
  [control.env]                                  # optional extra environment, both runs
  KEY = "value"

Unknown keys, duplicate ids, wrong types, a bad regex or expect other than
"fail" make the manifest invalid (exit 2). The regex uses Rust regex syntax
(no lookaround or backreferences).
"#;

const VERDICTS: &str = "\
A control PASSES only when the baseline (unplanted) run exits 0 and the
planted run exits non-zero for a real reason. It FAILS when:
  - the planted run exits 0 (fail-open);
  - the baseline is red;
  - either run times out (a hang is not a red);
  - the command cannot start (exit 126/127 is not a red);
  - its command was killed from outside: exit 129, 130, 137, 142, 143 or 152,
    which is 128 + the signal;
  - it exits 124, 125, 128 or any other code above 128 and the control sets no
    stderr_or_stdout_matches: timeout, git, ssh and crashes end that way;
  - the planted output has one of a fixed list of texts for a program that
    could not run, such as \"Resource temporarily unavailable\", \"No space left
    on device\", \"(never executed)\" or \"signal: 9, SIGKILL\", in upper or lower
    case. When a match of stderr_or_stdout_matches begins or ends on a line with
    such a text, that text is no obstacle anywhere in the output, nor is a text
    that the green baseline prints too;
  - stderr_or_stdout_matches is given and the planted output does not match;
  - the plant directory is missing, or has no files and no deletes;
  - a plant or delete path escapes the root, goes through a symlink, or a
    delete names a path not in the scratch copy.
A planted run killed by a signal is not a red either: an OOM or runner kill
says nothing about the input. A baseline killed by a signal is red. When run is
a single command, the shell may replace itself with it, and then a crash counts
as such a kill; write `./prog; exit $?` to get the crash as an exit code.
baseline = false is reported as skipped, never as checked.
A control without stderr_or_stdout_matches gets a warning on stderr: any
ordinary non-zero exit counts as its red. plant cannot see everything that way:
a check that ran an old build, or no test at all, or that failed to start a
program and says so in words that are not on the list, is caught only when the
expected output names the reason, not just the test's name.
";

const MECHANICS: &str = "\
- HEAD is exported once with `git archive` into a temp dir; each run gets its
  own copy. The working tree is never written.
- The baseline runs in one copy; the plant is applied to a fresh copy, because
  a check may write caches or reports.
- The plant is read from the working tree, not HEAD, so a new control can be
  tried before it is committed. Files overlay at the same relative path. A
  file named `delete` at the top of the plant lists paths to remove, one per
  line, `#` comments allowed.
- When tracked files are dirty, plant says so: the copy is HEAD, so those
  edits are not under test.
- Each run is `/bin/sh -c <run>` in its own process group. On timeout, and
  when the run ends, the whole group is killed, so children die too.
- The scratch copy has no .git directory, and is what `git archive` gives:
  export-ignore files are missing, export-subst files are expanded, and
  submodules are absent.
- With shallow_git = true the copy is instead a depth-1 git checkout of HEAD
  (real commit id, no remote, no tags), and the plant is left uncommitted, so
  a check can compare the tree with its base commit (`git diff HEAD`), for
  example a ledger that may only shrink. export-ignore and export-subst do
  not apply to it. It costs a fetch per run.
- A plant file named `<name>.planted` is written as `<name>`: store a planted
  manifest or lockfile (Cargo.lock, package.json, go.sum, ...) as
  `Cargo.lock.planted`. Dependabot and Renovate read those names anywhere in
  the tree, so a deliberately vulnerable planted lock raises an alert and a
  PR that would \"fix\" it, and merging that PR would weaken the control. plant
  warns on stderr about a plant file stored under such a name. A plant that
  holds both `x` and `x.planted` is an error.
- Symlinks in a plant must point inside the scratch copy.
- On SIGINT or SIGTERM plant kills the running check's process group,
  removes its temp dir and exits 2.
- A process that leaves the check's process group (setsid, setpgrp) is not
  killed by plant.
";

const GUARD: &str = r#"plant guard [DIR] [--config FILE] [--format text|json]

Reads DIR/.github/workflows/*.yml and *.yaml and fails unless no fork pull
request can reach a self-hosted runner. Ported from pulseengine/relay's
check-selfhosted-fork-guard.rs (relay#695), itself from ordeal#322.

Runner selection is an allowlist of trusted events. Accepted runs-on values:
  - a hosted image: ubuntu-*, macos-*, windows-*;
  - the allowlist form, with the configured fallback image (self-hosted for
    push and for a pull request from this repository, hosted otherwise):
      ${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository)) && fromJSON('["self-hosted","linux","x64","light"]') || 'ubuntu-24.04' }}
  - the queue form, which adds merge_group when the workflow's queue-trust
    job reports that every merge queue entry is from this repository:
      ${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository) || (github.event_name == 'merge_group' && needs.queue-trust.outputs.trusted == 'true')) && fromJSON('[...]') || 'ubuntu-24.04' }}
  - the matrix variant of either, `(<allowlist or queue> ... ||
    !contains(matrix.runner, 'self-hosted')) && matrix.runner || '<fallback>'`,
    with matrix.runner values that are hosted images or label lists
    containing "self-hosted";
  - ${{ matrix.<key> }} whose every literal value is a hosted image.
Hosted images are exact names (ubuntu-24.04, ubuntu-24.04-arm, macos-15,
windows-2022, the -latest aliases, ...); `ubuntu-gpu` is a label, not an image.
Everything else fails: the earlier `github.event_name != 'pull_request' ||`
form (reported with its replacement), plain label lists, bare labels, the fail-open
`head.repo.fork && ... ||` form, swapped branches, runners from needs, inputs,
vars or github.*, block-list or map runs-on, a matrix or include computed at
run time, a self-hosted matrix runner outside the matrix form, a job with no
runs-on, a merge key, a YAML tag other than !!str, a control character or Unicode
line separator (YAML readers disagree on them), a matrix key that differs only
by case from the one runs-on reads, an expression in a key, a reusable workflow from another repository (`uses:`
not starting with ./) unless trusted (below), and a file that does not parse
as YAML. A self-hosted job under a trigger other than push, pull_request, schedule,
workflow_dispatch, merge_group, release or workflow_call fails. A called
workflow runs under its caller's event, so the fail-closed form still sees a
fork pull request; the caller's trigger is checked where the call is made, for local `./`
calls as for trusted remote ones. A run that finds no
self-hosted selection and no trusted workflow call fails: it compared
nothing.

Anchors and aliases are resolved before judging: a guard stated once as
`runs-on: &guard ...` and reused as `runs-on: *guard` is judged at every
alias, so an aliased fail-open guard fails on each job that uses it.

The queue form holds only with a job named `queue-trust` in the same
workflow, listed in each queue-form job's `needs`, of this shape:
  queue-trust:
    runs-on: <a hosted image, the allowlist form or the trust-job form>
    permissions:
      pull-requests: read
    outputs:
      trusted: ${{ steps.trust.outputs.trusted }}
    steps:
      - id: trust
        uses: pulseengine/plant/queue-trust@<sha listed in queue_trust>
The trust-job form starts the job self-hosted in every merge_group run, so the
jobs waiting on it do not queue for a hosted runner first:
      ${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository) || github.event_name == 'merge_group') && fromJSON('[...]') || 'ubuntu-24.04' }}
Only the job named `queue-trust` may use it, and its shape is then checked
even when no job reads its verdict. Such a run may be for a merge commit that
carries a fork's code; the job runs none of it (no checkout, one SHA-pinned
action). That holds only where plant guard is a required check; otherwise
keep the job on a hosted image.
Make `queue-trust` itself a required check, and look at that setting by hand
before using either form: when the job fails, GitHub skips the jobs that need
it, and a skipped required check counts as passed. plant does not check it.
The permissions must be the job's own: the workflow's block or none does not
do, nor do read-all and write-all. The job's shape is checked when a job of
the workflow uses the queue or the trust-job form. Forms and expressions are
compared exactly, spaces and case included. `contents: read` may stand beside
`pull-requests: read`; any other permission or value fails. The step may have
another id, which the output then names.
It may also carry name and timeout-minutes; any other key (if, env, needs,
container, ...), a second step, `with:` on the step, or an output other than
the step's own fails. A workflow using either form may not have a
workflow-level `env:`, which would reach the trust job's steps; set env on
the jobs that need it. The job runs on every event: outside merge_group the
action answers false at once. In a merge_group run it installs the plant
release of its commit, verified, and runs `plant queue-trust`, which answers
true only when a merge queue entry has this run's head commit and no entry
is from another repository; any error answers false, which selects the
hosted fallback.

Config, DIR/plant-guard.toml (or --config):
  fallback = "ubuntu-24.04"            # the hosted image a fork falls back to;
                                       # or a list: ["ubuntu-24.04", "ubuntu-latest"]
  labels = ["self-hosted", "linux", "x64", "light"]   # provisioned labels
  trusted_workflows = ["pulseengine/jig/.github/workflows/*.yml"]
                                       # reusable workflows a job may call
  queue_trust = ["<40-hex sha>"]       # reviewed commits of
                                       # pulseengine/plant/queue-trust
  [[exempt]]                           # may select labels without the form
  workflow = "nightly.yml"
  reason = "schedule only"
Every label in a self-hosted selection must be in `labels`; with self-hosted
lines and no `labels`, the run fails. An exemption holds only when every
trigger of that workflow is push, schedule, workflow_dispatch or release, and
an exemption naming a missing workflow fails. Unknown keys are an error.

A trusted_workflows entry is owner/repo/.github/workflows/<file>.yml (or
.yaml), where <file> may be `*`; no other wildcard and no ref. A job calling
another repository's workflow passes only when the path matches an entry,
the ref is a 40-hex commit SHA (a tag or branch can move), the job has no
runs-on, and every trigger of the calling workflow is in the list above.
The runners the called workflow selects are not visible here: run plant
guard in the repository that owns it.

A queue_trust entry is a 40-hex commit SHA. It is listed here, not only
pinned in the workflow, because a commit pushed to a fork of plant also
resolves as pulseengine/plant@<sha>.

Exit: 0 all fail-closed, 1 a violation or nothing compared, 2 could not read
the workflows or the config. --format json prints schema plant.guard.v1.

As a WASI component (work in progress): `cargo build --target wasm32-wasip2`
builds plant without the controls runner; run it with
`wasmtime run -S cli-exit-with-code=y --dir .::. plant.wasm guard .`. Exit
codes 0, 1 and 2 survive (std::process::exit, built with Rust 1.100). CI holds
its output and exit code equal to the native guard's (scripts/guard-wasi.sh).
"#;

const CENSUS: &str = r#"plant census DIR --month YYYY-MM [--format text|json]

Counts, per repository, the required checks that a planted input turned red.
It is a pure function of files; it fetches nothing.
scripts/census-collect.sh DIR OWNER/REPO... fills DIR from GitHub with the
caller's own gh login (classic branch protection needs admin read). DIR holds
one OWNER/REPO directory per repository:

  repo.toml              default_branch = "main"
                         required = ["Test", "Lint"]   # the required contexts
  .github/workflows/     the workflows; a job's name (or id) is its context
  ci-controls.toml       the repository's manifest (optional)
  report.json            plant --format json output (schema plant.report.v1),
                         plus a "run" block (optional):
                         {"branch": "main", "date": "2026-11-20",
                          "plant_verified": true}
                         The GitHub Action adds the run block, and with
                         artifact: plant-report uploads the report.

Each required context gets one class:
  covered             a control whose check names the context meets all five:
                      1 bound: its run is a whole command line of a run step
                        in the job that produces the context;
                      2 red: it has stderr_or_stdout_matches, and the report
                        says PASS with a non-zero planted exit;
                      3 green baseline: baseline is on and the report says
                        green;
                      4 fresh: the report is from the default branch and
                        dated in --month;
                      5 verified: the report says the plant binary was a
                        release checked by cosign and sha256.
  declared-not-bound  a control names it, but none meets all five; the
                      reasons list every condition that failed
  aggregate           its job only reads the results of the jobs it needs,
                      so no plant can be bound to it
  uncovered           no control names it

pulseengine/plant is listed as excluded: it runs plant built from the commit
under test. Output schema: plant.census.v1. Exit 0 when the census was
computed, 1 when DIR holds no repository, 2 on unreadable or invalid input.

Not claimed: that a covered check is a good check, or that an uncovered one
is fail-open. A job name built from an expression (a matrix) is not resolved,
so its contexts show as uncovered.
"#;
