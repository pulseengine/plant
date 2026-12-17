# plant relax

`plant relax` checks a pull request's diff for changes that relax a CI gate.
It fails when a gate is relaxed and the PR body names no owner decision id
(`D-YYYYMMDD-...`, for example `D-20261217-relax-guard`) that a committed
decision log holds. Tightening a gate never needs an id.

```sh
plant relax                                    # git diff origin/main...HEAD, body from $PLANT_PR_BODY
plant relax --base origin/release --body-file body.txt
git diff origin/main...HEAD | plant relax --diff - --format json
```

## What counts

Each kind applies to an added or removed line in the diff:

| Kind | Relaxes when | Files |
|---|---|---|
| continue-on-error | `continue-on-error:` with any value but `false` is added | YAML |
| error swallowed | `\|\| true`, `\|\| :` or `\|\| exit 0` is added | workflows, `*.sh`, Makefile, justfile, YAML, TOML |
| required context | an entry is removed | `required-contexts.txt`, `required-checks.txt`, rules `required` |
| ledger entry | an entry is added | data files whose name holds allowlist, trust, assume, waiver or exemption; rules `ledgers` |
| floor | the number goes down | keys with a min, minimum, floor, threshold or coverage token, or fail-under; rules `floors` |
| ceiling | the number goes up | max plus warnings, failures, errors, findings or violations; rules `ceilings` |

A rename that moves a required list away, or moves a file onto a ledger path,
also relaxes. plant's own `git diff` runs with `--no-renames`, so such a move
shows as a deletion plus an addition. Diffs piped in with renames are
handled too.

The reverse of each is reported as a tightening. Comment lines and blank
lines in lists are not entries. `|| true` in source code is logic, so it is
not counted there.

## Decision logs

A well-formed id is not enough. The id must appear, as a whole token, in a
decision log: `decisions.yaml`, `DECISIONS.md` or `docs/decisions.md` by
default, or the files listed under `decision_logs` in the rules file. Rivet
design-decision files can be listed there too.

In the default mode, plant reads each log as committed at the base ref
(`git show BASE:path`). An entry the pull request adds to the log therefore
does not count. The log only grows through a merged, reviewed change.

With `--diff`, the logs are read from the working tree. Use `--diff` for
local runs and planted controls, not for the CI gate.

## Rules file

`plant-relax.yaml` (YAML 1.2, read by rivet-yaml) adds to the defaults.
Unknown keys are refused.

```yaml
ledgers: ["proofs/accepted-gaps.md"]   # an added line relaxes
required: ["ci/gates.md"]              # a removed line relaxes
floors: [harnesses]                    # a lower number relaxes
ceilings: [allowed_regressions]        # a higher number relaxes
ignore: ["vendor/**"]                  # never examined
decision_logs: ["decisions.yaml"]      # replaces the default logs
```

`*` matches within one path segment, and `**/` matches any number of
leading segments.

## In a workflow

plant reads the PR body only from `--body-file` or the `PLANT_PR_BODY`
variable. It never runs it or passes it to a shell. PR text is data, so pass
it through `env:` and never interpolate it into a `run:` line:

```yaml
- run: plant relax --base "origin/${{ github.base_ref }}"
  env:
    PLANT_PR_BODY: ${{ github.event.pull_request.body }}
```

The checkout needs the base ref (`fetch-depth: 0`).

## Exit codes

- 0: nothing relaxed, or relaxed under a decision id
- 1: a gate is relaxed without a decision id, or the diff is empty (nothing compared)
- 2: could not run (git failed, a file is unreadable, the rules file is invalid)

`--format json` prints schema `plant.relax.v1`.

## Blind spots

The check does not see:
- a gate removed by deleting a whole job;
- a check made conditional with `if:`;
- a renamed key;
- a relaxation in a form or file not listed above.

plant cannot see who wrote a decision log entry. The base-ref read only
ensures the entry was merged before this pull request. The pilot measures the share of false positives. Above about
30%, the check is dropped or redesigned (owner decision D-20261217-relax-guard).
