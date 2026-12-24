//! plant's own controls (ci-controls.toml) plant broken copies of source files.
//! Each plant is its source file with exactly one replacement applied. This
//! test keeps the three in step, both ways:
//!   - every plant file equals its source with the one replacement applied;
//!   - the plant directories, the table below and ci-controls.toml name the
//!     same set of ids.
//!
//! After changing a planted source file, regenerate the plants with
//! `PLANT_REGEN=1 cargo test --test plants`.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// (control id, source file, text replaced, replacement)
const PLANTS: &[(&str, &str, &str, &str)] = &[
    (
        "queue-workflow-env",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "name: CI\non:\n",
        "name: CI\nenv:\n  BASH_ENV: x\non:\n",
    ),
    (
        "queue-denylist-form",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "    runs-on: ${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository) || (github.event_name == 'merge_group' && needs.queue-trust.outputs.trusted == 'true'))",
        "    runs-on: ${{ (github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository)",
    ),
    (
        "queue-no-trust-job",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "  queue-trust:\n",
        "  queue-check:\n",
    ),
    (
        "queue-unlisted-action",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "queue-trust@1111111111111111111111111111111111111111",
        "queue-trust@2222222222222222222222222222222222222222",
    ),
    (
        "queue-hardcoded-output",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "      trusted: ${{ steps.trust.outputs.trusted }}\n",
        "      trusted: 'true'\n",
    ),
    (
        "queue-permission-write",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "    permissions:\n      pull-requests: read\n",
        "    permissions:\n      pull-requests: read\n      contents: write\n",
    ),
    (
        "queue-permission-extra",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "    permissions:\n      pull-requests: read\n",
        "    permissions:\n      pull-requests: read\n      id-token: write\n",
    ),
    (
        "queue-permissions-missing",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "    permissions:\n      pull-requests: read\n",
        "",
    ),
    (
        "queue-permissions-on-workflow",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "jobs:\n  queue-trust:\n    runs-on: ${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository)) && fromJSON('[\"self-hosted\",\"linux\",\"x64\",\"light\"]') || 'ubuntu-24.04' }}\n    permissions:\n      pull-requests: read\n",
        "permissions:\n  pull-requests: read\njobs:\n  queue-trust:\n    runs-on: ${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository)) && fromJSON('[\"self-hosted\",\"linux\",\"x64\",\"light\"]') || 'ubuntu-24.04' }}\n",
    ),
    (
        "queue-permissions-write-all",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "    permissions:\n      pull-requests: read\n",
        "    permissions: write-all\n",
    ),
    (
        "queue-permissions-read-all",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "    permissions:\n      pull-requests: read\n",
        "    permissions: read-all\n",
    ),
    (
        "queue-workflow-env-case",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "name: CI\non:\n",
        "name: CI\nEnv:\n  BASH_ENV: x\non:\n",
    ),
    (
        "workflow-line-separator",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "  test:\n    needs: queue-trust\n",
        "  # x\u{2028}  x: {runs-on: [self-hosted, linux], steps: [{run: 'true'}]}\n  test:\n    needs: queue-trust\n",
    ),
    (
        "workflow-yaml-tag",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "  test:\n    needs: queue-trust\n",
        "  !!null x: {runs-on: [self-hosted, linux], steps: [{run: 'true'}]}\n  test:\n    needs: queue-trust\n",
    ),
    (
        "matrix-key-case",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "  test:\n    needs: queue-trust\n",
        "  x:\n    strategy:\n      matrix: {os: [ubuntu-24.04], include: [{OS: [self-hosted, linux]}]}\n    runs-on: ${{ matrix.os }}\n    steps: [{run: 'true'}]\n  test:\n    needs: queue-trust\n",
    ),
    (
        "matrix-key-expression",
        "tests/fixtures/guard-queue/.github/workflows/ci.yml",
        "  test:\n    needs: queue-trust\n",
        "  x:\n    strategy:\n      matrix: {os: [ubuntu-24.04], include: [{\"${{ 'os' }}\": [self-hosted, linux]}]}\n    runs-on: ${{ matrix.os }}\n    steps: [{run: 'true'}]\n  test:\n    needs: queue-trust\n",
    ),
    (
        "trust-form-other-job",
        "tests/fixtures/guard-trust-job/.github/workflows/ci.yml",
        " || (github.event_name == 'merge_group' && needs.queue-trust.outputs.trusted == 'true'))",
        " || github.event_name == 'merge_group')",
    ),
    (
        "trust-form-extra-step",
        "tests/fixtures/guard-trust-job/.github/workflows/ci.yml",
        "        uses: pulseengine/plant/queue-trust@1111111111111111111111111111111111111111\n",
        "        uses: pulseengine/plant/queue-trust@1111111111111111111111111111111111111111\n      - run: true\n",
    ),
    (
        "trust-form-with-input",
        "tests/fixtures/guard-trust-job/.github/workflows/ci.yml",
        "        uses: pulseengine/plant/queue-trust@1111111111111111111111111111111111111111\n",
        "        uses: pulseengine/plant/queue-trust@1111111111111111111111111111111111111111\n        with:\n          ref: x\n",
    ),
    (
        "bundle-verify-drift",
        "examples/bundle/fixture/bundle/verify.sh",
        "    || fail \"signature verifier exited non-zero (verifier: $VERIFIER)\"",
        "    || true",
    ),
    (
        "bundle-stale-manifest",
        "examples/bundle/fixture/bundle/TOOLING.txt",
        "sigil (wsc): v0.12.1",
        "sigil (wsc): v0.12.2",
    ),
    (
        "collect-oldest-report",
        "scripts/census-collect.sh",
        "sort_by(.created_at) | last | .id",
        "sort_by(.created_at) | first | .id",
    ),
    (
        "collect-unreadable-as-empty",
        "scripts/census-collect.sh",
        "  elif grep -q 'HTTP 404' \"$work/err\"; then",
        "  elif true; then",
    ),
    (
        "action-uploads-other-file",
        "action.yml",
        "        path: ${{ runner.temp }}/plant-report\n",
        "        path: ${{ runner.temp }}/plant-report.txt\n",
    ),
    (
        "action-name-taken",
        "action.yml",
        "name: plant ci-controls\n",
        "name: plant\n",
    ),
    (
        "action-upload-skipped-on-red",
        "action.yml",
        "      if: always() && inputs.artifact != ''",
        "      if: inputs.artifact != ''",
    ),
    (
        "install-runs-before-checks",
        "action/install.sh",
        "if ! cosign verify-blob \\\n",
        "tar -xzf \"$work/$archive\" -C \"$work\" && \"$work/plant\" --version >/dev/null\nif ! cosign verify-blob \\\n",
    ),
    (
        "install-copies-before-checks",
        "action/install.sh",
        "if ! cosign verify-blob \\\n",
        "mkdir -p \"$dest/bin\" && tar -xzf \"$work/$archive\" -C \"$dest/bin\"\nif ! cosign verify-blob \\\n",
    ),
    (
        "install-wrong-identity",
        "action/install.sh",
        "identity=\"https://github.com/pulseengine/plant/.github/workflows/release.yml@refs/tags/$tag\"",
        "identity=\"https://github.com/pulseengine/sieve/.github/workflows/release.yml@refs/tags/$tag\"",
    ),
    (
        "install-wrong-checksum",
        "action/install.sh",
        "'$2 == a || $2 == b { print $1 }'",
        "'$2 != a && $2 != b && /tar\\.gz$/ { print $1; exit }'",
    ),
    (
        "census-exit0-counted",
        "tests/fixtures/census/acme/alpha/report.json",
        "\"Test\", \"status\": \"PASS\", \"baseline\": \"green\", \"planted_exit\": 101}",
        "\"Test\", \"status\": \"PASS\", \"baseline\": \"green\", \"planted_exit\": 0}",
    ),
    (
        "census-run-not-in-job",
        "tests/fixtures/census/acme/alpha/ci-controls.toml",
        "check = \"Test\"
run = \"cargo test --locked\"",
        "check = \"Test\"
run = \"cargo test\"",
    ),
    (
        "census-baseline-false",
        "tests/fixtures/census/acme/alpha/ci-controls.toml",
        "stderr_or_stdout_matches = 'attempt to add with overflow'
",
        "stderr_or_stdout_matches = 'attempt to add with overflow'
baseline = false
",
    ),
    (
        "census-stale-report",
        "tests/fixtures/census/acme/alpha/report.json",
        "\"date\": \"2026-11-20\"",
        "\"date\": \"2026-10-31\"",
    ),
    (
        "census-unverified-runner",
        "tests/fixtures/census/acme/alpha/report.json",
        "\"plant_verified\": true",
        "\"plant_verified\": false",
    ),
    (
        "census-aggregate-counted",
        "tests/fixtures/census/acme/alpha/.github/workflows/ci.yml",
        "    name: Test
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
      - run: |
          cargo build --locked
          cargo test --locked
",
        "    name: Test
    needs: [lint]
    runs-on: ubuntu-24.04
    steps:
      - run: test \"${{ needs.lint.result }}\" = success
",
    ),
    (
        "fail-open",
        "src/verdict.rs",
        "        Outcome::Exited(0) => {
            return Err(
                \"FAIL-OPEN: planted run exited 0, the check did not notice the plant\".into(),
            )
        }
",
        "",
    ),
    (
        "killed-as-red",
        "src/verdict.rs",
        "        Outcome::Exited(c @ 129..=192) => {
            return Err(format!(
                \"planted run exited {c}: its command was killed by signal {}, which is not a red\",
                c - 128
            ))
        }
",
        "",
    ),
    (
        "rare-exit-as-red",
        "src/verdict.rs",
        "(124 | 125 | 128 | 193..)), None) = (outcome, regex)",
        "(124 | 125 | 128 | 193..)), None) = (&Outcome::TimedOut, regex)",
    ),
    (
        "not-started-as-red",
        "src/verdict.rs",
        "    if let Some(line) = could_not_run(regex, output, baseline) {",
        "    if let Some(line) = could_not_run(regex, \"\", baseline) {",
    ),
    (
        "vague-control-silent",
        "src/control.rs",
        "        .filter(|c| c.regex.is_none())",
        "        .filter(|_| false)",
    ),
    (
        "red-baseline",
        "src/verdict.rs",
        "        Outcome::Exited(c) => Err(format!(
            \"baseline is red (exit {c}) before anything is planted\"
        )),
",
        "        Outcome::Exited(_) => Ok(()),
",
    ),
    (
        "missing-plant",
        "src/verdict.rs",
        "        PlantState::Missing => Err(format!(
            \"plant dir {plant} is missing, so nothing was planted\"
        )),
",
        "        PlantState::Missing => Ok(()),
",
    ),
    (
        "timeout",
        "src/verdict.rs",
        "        Outcome::TimedOut => {
            return Err(format!(
                \"planted run timed out after {timeout}s (a hang is not a red)\"
            ))
        }
",
        "        Outcome::TimedOut => \"timed out\".to_string(),
",
    ),
    (
        "empty-manifest",
        "src/verdict.rs",
        "    if passed + failed == 0 || failed > 0 {",
        "    if failed > 0 {",
    ),
    (
        "action-allows-prt",
        "action/run.sh",
        "if [ \"${GITHUB_EVENT_NAME:-}\" = \"pull_request_target\" ]; then",
        "if false; then",
    ),
    (
        "release-tag-mismatch",
        "scripts/release-check.sh",
        "  [ \"$tag\" = \"v$v\" ] || die \"tag $tag does not name Cargo.toml's version $v\"",
        "  true",
    ),
    (
        "release-wrong-version",
        "scripts/release-check.sh",
        "  [ \"$got\" = \"plant ${tag#v}\" ] || die \"binary reports '$got', tag is $tag\"",
        "  true",
    ),
    (
        "release-branch-ref",
        "scripts/release-check.sh",
        "    || die \"ref $ref is not a release tag; nothing is built or signed from it\"",
        "    || true",
    ),
    (
        "kill-shell-only",
        "src/runner.rs",
        "libc::kill(-pgid, libc::SIGKILL);",
        "libc::kill(pgid, libc::SIGKILL);",
    ),
    (
        "guard-unguarded-site",
        ".github/workflows/ci.yml",
        "    name: plant self-controls\n    # Fork PRs never reach self-hosted runners (fail-closed same-repo guard).\n    runs-on: ${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository)) && fromJSON('[\"self-hosted\",\"linux\",\"x64\",\"light\"]') || 'ubuntu-24.04' }}",
        "    name: plant self-controls\n    runs-on: [self-hosted, linux, x64, light]",
    ),
    (
        "guard-bad-label",
        ".github/workflows/ci.yml",
        "    name: plant self-controls\n    # Fork PRs never reach self-hosted runners (fail-closed same-repo guard).\n    runs-on: ${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository)) && fromJSON('[\"self-hosted\",\"linux\",\"x64\",\"light\"]') || 'ubuntu-24.04' }}",
        "    name: plant self-controls\n    # Fork PRs never reach self-hosted runners (fail-closed same-repo guard).\n    runs-on: ${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository)) && fromJSON('[\"self-hosted\",\"linux\",\"x64\",\"}.$l.q{\"]') || 'ubuntu-24.04' }}",
    ),
];

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

// rivet: verifies REQ-007
#[test]
fn plants_match_their_source() {
    let regen = std::env::var_os("PLANT_REGEN").is_some();
    for (id, file, old, new) in PLANTS {
        let src = fs::read_to_string(root().join(file)).unwrap();
        assert_eq!(
            src.matches(old).count(),
            1,
            "plant {id}: the replaced text must occur exactly once in {file}"
        );
        let want = src.replacen(old, new, 1);
        let path = root().join("ci-controls").join(id).join(file);
        let mode = fs::metadata(root().join(file)).unwrap().permissions();
        if regen {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &want).unwrap();
            fs::set_permissions(&path, mode.clone()).unwrap();
        }
        let have = fs::read_to_string(&path).unwrap_or_default();
        assert!(
            have == want,
            "plant {id} is stale against {file}; run PLANT_REGEN=1 cargo test --test plants"
        );
        // A plant that loses the executable bit fails for the wrong reason.
        let have_mode = fs::metadata(&path).unwrap().permissions();
        assert_eq!(
            have_mode.mode() & 0o111,
            mode.mode() & 0o111,
            "plant {id}: executable bits differ from {file}"
        );
    }
}

fn files_under(dir: &Path, base: &Path, out: &mut Vec<String>) {
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            files_under(&p, base, out);
        } else {
            out.push(p.strip_prefix(base).unwrap().to_string_lossy().into_owned());
        }
    }
}

// rivet: verifies REQ-007
#[test]
fn plant_sets_agree() {
    let table: BTreeSet<&str> = PLANTS.iter().map(|p| p.0).collect();
    assert!(!table.is_empty(), "no plants: nothing would be compared");

    let dirs: BTreeSet<String> = fs::read_dir(root().join("ci-controls"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let dirs: BTreeSet<&str> = dirs.iter().map(String::as_str).collect();
    assert_eq!(table, dirs, "plant table vs ci-controls/ directories");

    for (id, file, _, _) in PLANTS {
        let base = root().join("ci-controls").join(id);
        let mut files = Vec::new();
        files_under(&base, &base, &mut files);
        assert_eq!(
            files,
            vec![file.to_string()],
            "plant {id} holds other files"
        );
    }

    // ci-controls.install.toml holds the controls that need network and
    // cosign; together the two manifests name every plant exactly once.
    let mut controls = Vec::new();
    for m in ["ci-controls.toml", "ci-controls.install.toml"] {
        let manifest: toml::Table = fs::read_to_string(root().join(m)).unwrap().parse().unwrap();
        controls.extend(manifest["control"].as_array().unwrap().iter().cloned());
    }
    let ids: BTreeSet<&str> = controls.iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), controls.len(), "a control id is used twice");
    assert_eq!(
        table, ids,
        "plant table vs ci-controls{{,.install}}.toml ids"
    );
    for c in &controls {
        let id = c["id"].as_str().unwrap();
        assert_eq!(
            c["plant"].as_str(),
            Some(format!("ci-controls/{id}").as_str())
        );
        assert!(
            c.get("stderr_or_stdout_matches").is_some(),
            "control {id} must say which test goes red"
        );
    }
}
