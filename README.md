# plant

Prove your CI checks can fail. plant runs each check against an input it must
reject, and fails your build when the check stays green.

A green check means "nothing I looked at was wrong". It does not say whether
the check looked. A linter pointed at the wrong directory, a test step that
exits 0 when it finds no tests, or a verifier that skips a missing file is still
green. plant finds these by planting a known-bad input and requiring red.

## Vision

The goal is that a required CI check counts as evidence only after a planted
bad input has turned it red, and that this is re-proved on every run rather
than assumed once. plant is the small, boring tool that does the proving.

## Why use it

- **It holds itself to the same rule.** plant's own CI plants a fail-open
  check, a red baseline, a missing plant, a hang and an empty manifest, and
  each must be caught ([`ci-controls.toml`](ci-controls.toml), job
  `plant self-controls` in [`ci.yml`](.github/workflows/ci.yml)).
- **The GitHub Action installs a verified release.** With `version:` set, it
  runs plant only if `SHA256SUMS.txt` is cosign-signed by plant's release
  workflow for exactly that tag and the archive matches
  ([`action/install.sh`](action/install.sh)).
- **Ready-made control packs** for evidence bundles, lockfiles, proof gates,
  sieve and sigil, each with a stand-in that must come out fail-open
  ([`examples/`](examples)).

## Quick start

Install a release (Linux x86_64 shown; aarch64 Linux and Apple silicon
archives are on the [releases page](https://github.com/pulseengine/plant/releases)):

```sh
curl -fsSLO https://github.com/pulseengine/plant/releases/download/v0.6.0/plant-v0.6.0-x86_64-unknown-linux-musl.tar.gz
tar -xzf plant-v0.6.0-x86_64-unknown-linux-musl.tar.gz
```

Say your CI runs `sh check.sh`, which must fail when a `TODO` is left in
`src/`. Plant a file with a TODO in `ci-controls/todo-left/src/main.rs`, and
list the control in `ci-controls.toml` at the repository root:

```toml
[[control]]
id    = "todo-left"
check = "no TODOs"                    # the CI check this control protects
run   = "sh check.sh"                 # the check's command
plant = "ci-controls/todo-left"       # files overlaid on a scratch copy of HEAD
stderr_or_stdout_matches = "TODO"     # the red must be for this reason
```

Commit, then run `plant`:

```text
PASS  todo-left  [no TODOs]: planted run exited 1, output matched
1 control(s): 1 passed, 0 failed
```

If `check.sh` stops noticing, the same run reports
`FAIL  todo-left  [no TODOs]: FAIL-OPEN: planted run exited 0, the check did not notice the plant`
and exits 1. plant never touches your working tree; each control runs in a
scratch copy of `HEAD`, first unplanted (it must be green), then planted (it
must be red).

In GitHub Actions, pin the action by commit SHA:

```yaml
- uses: actions/checkout@v4
- uses: pulseengine/plant@<commit-sha>   # v0.6.0
  with:
    version: 0.6.0
```

## Status

Work in progress, pre-1.0; releases are GitHub pre-releases.

| part | state |
|---|---|
| `plant` controls runner, verdicts, exit codes 0/1/2 | works |
| GitHub Action (verified install, report artifact) | works |
| `plant guard` (no fork PR reaches a self-hosted runner) | works |
| `plant census` (which required checks a plant has turned red) | prototype |
| `plant guard` as a WASI component | prototype: CI runs it under wasmtime; kiln waits for kiln v0.9.1 |

## Where to find more

- `plant docs` lists the embedded docs: manifest, verdicts, exit codes,
  mechanics, guard.
- [docs/action.md](docs/action.md): every Action input, the report artifact,
  census collection.
- [docs/guard.md](docs/guard.md): `plant guard`, its config and the WASI build.
- [docs/DESIGN.md](docs/DESIGN.md): the design and its verdict rules.
- [artifacts/](artifacts): requirements and hazard analysis, checked by rivet.

## Contributing and licence

Issues and pull requests are welcome. Apache-2.0.
