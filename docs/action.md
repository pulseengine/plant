# The plant GitHub Action


```yaml
jobs:
  ci-controls:
    # plant runs the manifest's commands: keep fork pull requests off
    # self-hosted runners.
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
      - uses: pulseengine/plant@<commit-sha>
        with:
          manifest: ci-controls.toml   # default
          only: ""                      # space-separated ids, default all
          format: text                  # or json
          version: ""                   # e.g. 0.5.0: install that release
          artifact: ""                  # e.g. plant-report: upload the report
```

With `version` set, the action installs that plant release and verifies it
before running it. The sums must be signed by plant's own release workflow for
exactly that tag (cosign), the archive must match its signed sha256, and the
binary must report the version; it needs curl and tar. Without `version` it
builds plant from its own source, which needs Rust. Either way it needs git and
bash, refuses to run under `pull_request_target`, and fails the step with
plant's exit code. With `format: json`, the report carries a `run` block
(branch, date, `plant_verified`) that `plant census` reads. The report is
uploaded as the CI artifact named by `artifact`, also when plant fails; give
each plant step in a workflow its own name. The upload is off by default: the
report holds the tail of each control's command output, and GitHub masks
secrets in the log but not in artifacts. Turn it on only when no control's
command can print a secret.

`scripts/census-collect.sh DIR OWNER/REPO...` fetches what `plant census DIR
--month YYYY-MM` reads: each repository's required checks (branch protection
and rulesets), workflows, manifest, and newest `plant-report` artifact from
the default branch. It uses your own gh login and stores no token; reading
classic branch protection needs admin read, and a repository whose protection
cannot be read stops the run. It needs gh, jq and unzip. Pin the action by commit SHA.

