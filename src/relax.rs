//! `plant relax`: sort a pull request's diff into changes that tighten a gate
//! and changes that relax one. A relaxation fails unless the PR body names an
//! owner decision id (`D-YYYYMMDD-...`). Owner decision D-20261217-relax-guard.
//!
//! What counts as a relaxation (each only on added or removed diff lines):
//! - `continue-on-error:` set to anything but `false`, added in a YAML file;
//! - `|| true`, `|| :` or `|| exit 0` added in a workflow, shell, make, just,
//!   YAML or TOML file (not in source code, where `|| true` is logic);
//! - a line removed from a required-contexts file;
//! - a line added to a ledger (allowlist, trust, assume, waiver, exemption);
//! - a floor lowered (min, floor, threshold, coverage, fail-under) or a ceiling
//!   raised (max warnings, failures, errors, findings, violations).
//!
//! The reverse of each is a tightening. The rules file (YAML, default
//! plant-relax.yaml) adds path globs and key words; the defaults always apply.
//!
//! Blind spots: a gate removed by deleting a whole workflow job, a check made
//! conditional with `if:`, a renamed key, and any relaxation in a file or form
//! not listed above.

use std::fmt::Write as _;

use regex::Regex;
use serde::Deserialize;

pub const RULES_FILE: &str = "plant-relax.yaml";

/// The rules file. Every list adds to the built-in defaults.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    /// Paths where an added line relaxes (allowlists, ledgers).
    #[serde(default)]
    pub ledgers: Vec<String>,
    /// Paths where a removed line relaxes (required-contexts lists).
    #[serde(default)]
    pub required: Vec<String>,
    /// Numeric keys where a lower value relaxes.
    #[serde(default)]
    pub floors: Vec<String>,
    /// Numeric keys where a higher value relaxes.
    #[serde(default)]
    pub ceilings: Vec<String>,
    /// Paths never examined.
    #[serde(default)]
    pub ignore: Vec<String>,
    /// Decision logs an id must appear in (default: DEFAULT_LOGS). They are
    /// read at the base ref, so an entry the PR itself adds does not count.
    #[serde(default)]
    pub decision_logs: Vec<String>,
}

/// Decision logs read when the rules file names none.
pub const DEFAULT_LOGS: &[&str] = &["decisions.yaml", "DECISIONS.md", "docs/decisions.md"];

impl Rules {
    pub fn logs(&self) -> Vec<String> {
        if self.decision_logs.is_empty() {
            DEFAULT_LOGS.iter().map(|s| s.to_string()).collect()
        } else {
            self.decision_logs.clone()
        }
    }
}

impl Rules {
    pub fn parse(text: &str) -> Result<Rules, String> {
        if text.trim().is_empty() {
            return Ok(Rules::default());
        }
        rivet_yaml::from_str(text).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Relax,
    Tighten,
}

impl Direction {
    fn word(self) -> &'static str {
        match self {
            Direction::Relax => "relax",
            Direction::Tighten => "tighten",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub direction: Direction,
    pub kind: &'static str,
    pub file: String,
    /// Line in the new file for an added line, in the old file for a removed one.
    pub line: usize,
    pub text: String,
}

#[derive(Debug)]
pub struct Report {
    pub files: usize,
    pub findings: Vec<Finding>,
    /// The first id in the PR body that a decision log holds.
    pub decision: Option<String>,
    /// Every id the PR body names.
    pub cited: Vec<String>,
    /// The decision logs that were found and read.
    pub logs_read: Vec<String>,
}

impl Report {
    pub fn relaxations(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.direction == Direction::Relax)
            .count()
    }

    /// 0: nothing relaxed, or relaxed under a decision id a log holds; 1:
    /// relaxed without one, or an empty diff (nothing compared).
    pub fn exit_code(&self) -> u8 {
        if self.files == 0 || (self.relaxations() > 0 && self.decision.is_none()) {
            1
        } else {
            0
        }
    }
}

/// Every owner decision id in the PR body, in order.
pub fn decision_ids(body: &str) -> Vec<String> {
    let re =
        Regex::new(r"\bD-\d{8}-[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?").expect("static regex");
    let mut out: Vec<String> = Vec::new();
    for m in re.find_iter(body) {
        if !out.iter().any(|x| x == m.as_str()) {
            out.push(m.as_str().to_string());
        }
    }
    out
}

/// Whether a log holds the id as a whole token, not as part of a longer id.
pub fn log_holds(log: &str, id: &str) -> bool {
    let re = Regex::new(&format!(
        r"(?:^|[^A-Za-z0-9._-]){}(?:$|[^A-Za-z0-9_.-]|\.(?:$|[^A-Za-z0-9_-]))",
        regex::escape(id)
    ))
    .expect("escaped id");
    log.lines().any(|l| re.is_match(l))
}

/// One changed line of the diff.
struct Change<'a> {
    file: &'a str,
    added: bool,
    line: usize,
    text: &'a str,
}

/// Changed lines of a unified diff, in order. Header lines are read only
/// between `diff --git` and the file's first `@@`.
fn changes(diff: &str) -> (usize, Vec<Change<'_>>, Vec<(&str, &str)>) {
    let mut out = Vec::new();
    let mut renames = Vec::new();
    let mut rename_from = "";
    let mut files = 0;
    let (mut old_path, mut new_path): (&str, &str) = ("", "");
    let mut in_hunk = false;
    let (mut old_line, mut new_line) = (0usize, 0usize);
    for l in diff.lines() {
        if l.starts_with("diff --git ") {
            in_hunk = false;
            old_path = "";
            new_path = "";
            files += 1;
            continue;
        }
        if !in_hunk {
            if let Some(p) = l.strip_prefix("rename from ") {
                rename_from = p;
                continue;
            }
            if let Some(p) = l.strip_prefix("rename to ") {
                renames.push((rename_from, p));
                continue;
            }
            if let Some(p) = l.strip_prefix("--- ") {
                old_path = p.strip_prefix("a/").unwrap_or(p);
                if files == 0 {
                    files = 1;
                }
                continue;
            }
            if let Some(p) = l.strip_prefix("+++ ") {
                new_path = p.strip_prefix("b/").unwrap_or(p);
                continue;
            }
        }
        if let Some(rest) = l.strip_prefix("@@ ") {
            in_hunk = true;
            let mut parts = rest.split_whitespace();
            old_line = start(parts.next(), '-');
            new_line = start(parts.next(), '+');
            continue;
        }
        if !in_hunk {
            continue;
        }
        let file = if new_path.is_empty() || new_path == "/dev/null" {
            old_path
        } else {
            new_path
        };
        if let Some(t) = l.strip_prefix('+') {
            out.push(Change {
                file,
                added: true,
                line: new_line,
                text: t,
            });
            new_line += 1;
        } else if let Some(t) = l.strip_prefix('-') {
            out.push(Change {
                file,
                added: false,
                line: old_line,
                text: t,
            });
            old_line += 1;
        } else if l.starts_with(' ') || l.is_empty() {
            old_line += 1;
            new_line += 1;
        }
    }
    (files, out, renames)
}

fn start(range: Option<&str>, sign: char) -> usize {
    range
        .and_then(|r| r.strip_prefix(sign))
        .and_then(|r| r.split(',').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// `*` matches within one path segment, `**/` any number of leading segments.
pub fn glob(pattern: &str, path: &str) -> bool {
    let mut re = String::from("^");
    let mut rest = pattern;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("**/") {
            re.push_str("(?:.*/)?");
            rest = r;
        } else if let Some(r) = rest.strip_prefix("**") {
            re.push_str(".*");
            rest = r;
        } else if let Some(r) = rest.strip_prefix('*') {
            re.push_str("[^/]*");
            rest = r;
        } else {
            let c = rest.chars().next().expect("non-empty");
            re.push_str(&regex::escape(&c.to_string()));
            rest = &rest[c.len_utf8()..];
        }
    }
    re.push('$');
    Regex::new(&re).map(|r| r.is_match(path)).unwrap_or(false)
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn ext(path: &str) -> &str {
    let b = base_name(path);
    match b.rfind('.') {
        Some(i) if i > 0 => &b[i + 1..],
        _ => "",
    }
}

const DATA_EXT: &[&str] = &["", "txt", "toml", "yaml", "yml", "json", "list"];
const LEDGER_WORDS: &[&str] = &[
    "allowlist",
    "allow-list",
    "allow_list",
    "trust",
    "assume",
    "waiver",
    "exemption",
];
const REQUIRED_NAMES: &[&str] = &[
    "required-contexts.txt",
    "required_contexts.txt",
    "required-checks.txt",
];
const FLOOR_TOKENS: &[&str] = &["min", "minimum", "floor", "threshold", "coverage"];
const CEILING_SUBJECTS: &[&str] = &["warnings", "failures", "errors", "findings", "violations"];

fn is_ledger(path: &str, rules: &Rules) -> bool {
    let b = base_name(path).to_ascii_lowercase();
    (DATA_EXT.contains(&ext(path)) && LEDGER_WORDS.iter().any(|w| b.contains(w)))
        || rules.ledgers.iter().any(|g| glob(g, path))
}

fn is_required(path: &str, rules: &Rules) -> bool {
    REQUIRED_NAMES.contains(&base_name(path)) || rules.required.iter().any(|g| glob(g, path))
}

fn is_yaml(path: &str) -> bool {
    matches!(ext(path), "yml" | "yaml")
}

fn is_shellish(path: &str) -> bool {
    let b = base_name(path);
    path.starts_with(".github/workflows/")
        || matches!(ext(path), "sh" | "bash" | "yml" | "yaml" | "toml" | "mk")
        || matches!(
            b,
            "Makefile" | "makefile" | "GNUmakefile" | "justfile" | "Justfile"
        )
}

/// An entry line in a ledger or list: not blank, not a comment.
fn is_entry(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty() && !t.starts_with('#') && !t.starts_with("//")
}

fn tokens(key: &str) -> Vec<String> {
    key.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Floor (true) or ceiling (false) for a numeric key, or neither.
fn bound_kind(key: &str, rules: &Rules) -> Option<bool> {
    let k = key.to_ascii_lowercase();
    if rules.floors.iter().any(|f| f.eq_ignore_ascii_case(&k)) {
        return Some(true);
    }
    if rules.ceilings.iter().any(|f| f.eq_ignore_ascii_case(&k)) {
        return Some(false);
    }
    let t = tokens(&k);
    let has = |w: &str| t.iter().any(|x| x == w);
    if FLOOR_TOKENS.iter().any(|w| has(w)) || (has("fail") && has("under")) {
        return Some(true);
    }
    if has("max") && CEILING_SUBJECTS.iter().any(|w| has(w)) {
        return Some(false);
    }
    None
}

/// `key: N`, `key = N`, `--key=N` or `--key N` on one line.
fn numeric_setting(text: &str) -> Option<(String, f64)> {
    let re = Regex::new(
        r#"^\s*(?:-\s+)?(?:--)?["']?([A-Za-z][A-Za-z0-9_.-]*)["']?\s*(?::|=|\s)\s*["']?(-?\d+(?:\.\d+)?)%?["']?\s*(?:#.*)?$"#,
    )
    .expect("static regex");
    let c = re.captures(text)?;
    Some((c[1].to_string(), c[2].parse().ok()?))
}

/// Sort the diff's changed lines. `files` is the number of files in the diff.
pub fn classify(diff: &str, rules: &Rules) -> (usize, Vec<Finding>) {
    let (files, changes, renames) = changes(diff);
    let or_true = Regex::new(r"\|\|\s*(?:true\b|:(?:\s|$|;)|exit\s+0\b)").expect("static regex");
    let coe = Regex::new(r"^\s*(?:-\s+)?continue-on-error\s*:\s*(.+?)\s*(?:#.*)?$")
        .expect("static regex");
    let mut out = Vec::new();
    let push = |out: &mut Vec<Finding>, c: &Change, relax_if_added: bool, kind: &'static str| {
        let direction = if c.added == relax_if_added {
            Direction::Relax
        } else {
            Direction::Tighten
        };
        out.push(Finding {
            direction,
            kind,
            file: c.file.to_string(),
            line: c.line,
            text: c.text.trim().to_string(),
        });
    };
    for c in &changes {
        if rules.ignore.iter().any(|g| glob(g, c.file)) {
            continue;
        }
        if is_yaml(c.file) {
            if let Some(m) = coe.captures(c.text) {
                if m[1].trim() != "false" {
                    push(&mut out, c, true, "continue-on-error");
                }
            }
        }
        if is_shellish(c.file) && or_true.is_match(c.text) {
            push(&mut out, c, true, "error swallowed");
        }
        if is_required(c.file, rules) && is_entry(c.text) {
            push(&mut out, c, false, "required context");
        }
        if is_ledger(c.file, rules) && is_entry(c.text) {
            push(&mut out, c, true, "ledger entry");
        }
    }
    // Bounds: pair a removed and an added setting of the same key in one file.
    let mut removed: Vec<(&Change, String, f64)> = Vec::new();
    for c in &changes {
        if c.added || rules.ignore.iter().any(|g| glob(g, c.file)) {
            continue;
        }
        if let Some((k, v)) = numeric_setting(c.text) {
            removed.push((c, k, v));
        }
    }
    for c in changes.iter().filter(|c| c.added) {
        let Some((k, new)) = numeric_setting(c.text) else {
            continue;
        };
        let Some(floor) = bound_kind(&k, rules) else {
            continue;
        };
        let Some(i) = removed
            .iter()
            .position(|(r, rk, _)| r.file == c.file && rk.eq_ignore_ascii_case(&k))
        else {
            continue;
        };
        let (_, _, old) = removed.remove(i);
        if old == new {
            continue;
        }
        let relaxed = if floor { new < old } else { new > old };
        out.push(Finding {
            direction: if relaxed {
                Direction::Relax
            } else {
                Direction::Tighten
            },
            kind: if floor { "floor" } else { "ceiling" },
            file: c.file.to_string(),
            line: c.line,
            text: format!("{k}: {old} -> {new}"),
        });
    }
    // A rename shows no content lines. Moving a required list away drops its
    // entries; moving a file onto a ledger path adds its entries.
    for (from, to) in renames {
        let moved = |kind| Finding {
            direction: Direction::Relax,
            kind,
            file: from.to_string(),
            line: 0,
            text: format!("renamed to {to}"),
        };
        if is_required(from, rules) && !is_required(to, rules) {
            out.push(moved("required list moved"));
        }
        if is_ledger(to, rules) && !is_ledger(from, rules) {
            out.push(moved("ledger moved in"));
        }
    }
    (files, out)
}

/// `logs` holds (path, content) of each decision log found at the base.
pub fn check(diff: &str, body: &str, rules: &Rules, logs: &[(String, String)]) -> Report {
    let (files, findings) = classify(diff, rules);
    let cited = decision_ids(body);
    let decision = cited
        .iter()
        .find(|id| logs.iter().any(|(_, c)| log_holds(c, id)))
        .cloned();
    Report {
        files,
        findings,
        decision,
        cited,
        logs_read: logs.iter().map(|(p, _)| p.clone()).collect(),
    }
}

pub fn text(r: &Report) -> String {
    let mut s = String::new();
    for f in &r.findings {
        let _ = writeln!(
            s,
            "{}: {}:{}  {}  `{}`",
            f.direction.word(),
            f.file,
            f.line,
            f.kind,
            f.text
        );
    }
    let relax = r.relaxations();
    let tighten = r.findings.len() - relax;
    let verdict = if r.files == 0 {
        "the diff is empty; nothing compared".to_string()
    } else if relax == 0 {
        "OK".to_string()
    } else if let Some(d) = &r.decision {
        format!("OK under owner decision {d}")
    } else if r.cited.is_empty() {
        "FAIL: a gate is relaxed and the PR body names no owner decision id (D-YYYYMMDD-...)"
            .to_string()
    } else {
        let logs = if r.logs_read.is_empty() {
            "no decision log was found at the base".to_string()
        } else {
            format!("not in {}", r.logs_read.join(", "))
        };
        format!(
            "FAIL: a gate is relaxed and the PR body's decision id {} does not resolve: {logs}",
            r.cited.join(", ")
        )
    };
    let _ = write!(
        s,
        "gate relaxation: {relax} relax, {tighten} tighten in {} file(s); {verdict}",
        r.files
    );
    s
}

pub fn json(r: &Report) -> String {
    let findings: Vec<_> = r
        .findings
        .iter()
        .map(|f| {
            serde_json::json!({
                "direction": f.direction.word(),
                "kind": f.kind,
                "file": f.file,
                "line": f.line,
                "text": f.text,
            })
        })
        .collect();
    serde_json::json!({
        "schema": "plant.relax.v1",
        "files": r.files,
        "relax": r.relaxations(),
        "tighten": r.findings.len() - r.relaxations(),
        "decision": r.decision,
        "cited": r.cited,
        "logs_read": r.logs_read,
        "findings": findings,
        "exit": r.exit_code(),
    })
    .to_string()
}

/// A diff as text. A changed file may hold bytes that are not UTF-8; each
/// becomes U+FFFD, and the rules, which compare ASCII words, still read the
/// rest of the line and every other line.
pub fn diff_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The diff from `git diff BASE...HEAD`, run in the current directory.
#[cfg(not(target_os = "wasi"))]
pub fn git_diff(base: &str) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .args([
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--unified=0",
            "--no-renames",
            &format!("{base}...HEAD"),
        ])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git diff {base}...HEAD failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(diff_text(&out.stdout))
}

/// A file as committed at `rev`; None when it does not exist there.
#[cfg(not(target_os = "wasi"))]
pub fn git_show(rev: &str, path: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["show", &format!("{rev}:{path}")])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Rules {
        Rules::default()
    }

    fn diff(file: &str, hunk: &str) -> String {
        format!("diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n@@ -1,3 +1,3 @@\n{hunk}")
    }

    fn kinds(d: &str) -> Vec<(Direction, &'static str)> {
        classify(d, &rules())
            .1
            .into_iter()
            .map(|f| (f.direction, f.kind))
            .collect()
    }

    // rivet: verifies REQ-037
    #[test]
    fn continue_on_error_added_relaxes_and_removed_tightens() {
        let f = ".github/workflows/ci.yml";
        assert_eq!(
            kinds(&diff(f, "+    continue-on-error: true\n")),
            vec![(Direction::Relax, "continue-on-error")]
        );
        assert_eq!(
            kinds(&diff(f, "-    continue-on-error: ${{ matrix.x }}\n")),
            vec![(Direction::Tighten, "continue-on-error")]
        );
        assert!(kinds(&diff(f, "+    continue-on-error: false\n")).is_empty());
    }

    // rivet: verifies REQ-037
    #[test]
    fn or_true_counts_in_scripts_not_in_source() {
        assert_eq!(
            kinds(&diff("scripts/gate.sh", "+cargo kani || true\n")),
            vec![(Direction::Relax, "error swallowed")]
        );
        assert_eq!(
            kinds(&diff(
                ".github/workflows/ci.yml",
                "+  run: make test || exit 0\n"
            )),
            vec![(Direction::Relax, "error swallowed")]
        );
        assert_eq!(
            kinds(&diff("Makefile", "-\tverus src || :\n")),
            vec![(Direction::Tighten, "error swallowed")]
        );
        assert!(kinds(&diff("src/lib.rs", "+    let ok = a || true;\n")).is_empty());
    }

    // rivet: verifies REQ-037
    #[test]
    fn required_context_removed_relaxes() {
        let f = ".github/required-contexts.txt";
        assert_eq!(
            kinds(&diff(f, "-Kani\n")),
            vec![(Direction::Relax, "required context")]
        );
        assert_eq!(
            kinds(&diff(f, "+Kani\n")),
            vec![(Direction::Tighten, "required context")]
        );
        assert!(kinds(&diff(f, "+# a comment\n")).is_empty());
    }

    // rivet: verifies REQ-037
    #[test]
    fn ledger_entry_added_relaxes_only_in_data_files() {
        assert_eq!(
            kinds(&diff("verification/assume-ledger.toml", "+[[assume]]\n")),
            vec![(Direction::Relax, "ledger entry")]
        );
        assert_eq!(
            kinds(&diff("allowlist.txt", "-crate-x\n")),
            vec![(Direction::Tighten, "ledger entry")]
        );
        assert!(kinds(&diff("src/queue_trust.rs", "+fn x() {}\n")).is_empty());
    }

    // rivet: verifies REQ-037
    #[test]
    fn floors_and_ceilings_compare_old_and_new() {
        let f = "ci/coverage.toml";
        assert_eq!(
            kinds(&diff(f, "-coverage_floor = 80\n+coverage_floor = 75\n")),
            vec![(Direction::Relax, "floor")]
        );
        assert_eq!(
            kinds(&diff(f, "-fail-under: 80\n+fail-under: 85\n")),
            vec![(Direction::Tighten, "floor")]
        );
        assert_eq!(
            kinds(&diff(f, "-max_warnings = 0\n+max_warnings = 3\n")),
            vec![(Direction::Relax, "ceiling")]
        );
        // timeout-minutes is no floor: "min" must be a whole token
        assert!(kinds(&diff(f, "-timeout-minutes: 30\n+timeout-minutes: 10\n")).is_empty());
        // max-parallel has no ceiling subject
        assert!(kinds(&diff(f, "-max-parallel: 2\n+max-parallel: 8\n")).is_empty());
    }

    // rivet: verifies REQ-037
    // rivet: verifies REQ-SEAM-RELAX
    #[test]
    fn rules_file_adds_paths_and_keys() {
        let r = Rules::parse(
            "ledgers: [\"proofs/accepted-gaps.md\"]\nrequired: [\"ci/gates.md\"]\nfloors: [harnesses]\nignore: [\"vendor/**\"]\n",
        )
        .unwrap();
        let c = |d: &str| {
            classify(d, &r)
                .1
                .into_iter()
                .map(|f| (f.direction, f.kind))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            c(&diff("proofs/accepted-gaps.md", "+- gap 7\n")),
            vec![(Direction::Relax, "ledger entry")]
        );
        assert_eq!(
            c(&diff("ci/gates.md", "-kani\n")),
            vec![(Direction::Relax, "required context")]
        );
        assert_eq!(
            c(&diff("k.toml", "-harnesses = 40\n+harnesses = 39\n")),
            vec![(Direction::Relax, "floor")]
        );
        assert!(c(&diff("vendor/x/ci.sh", "+make || true\n")).is_empty());
        assert!(
            Rules::parse("ledger: [x]\n").is_err(),
            "unknown keys are refused"
        );
    }

    fn log(content: &str) -> Vec<(String, String)> {
        vec![("decisions.yaml".to_string(), content.to_string())]
    }

    // rivet: verifies REQ-037
    #[test]
    fn a_relaxation_passes_only_under_a_decision_id_the_log_holds() {
        let d = diff(".github/workflows/ci.yml", "+    continue-on-error: true\n");
        let l = log("- id: D-20261217-relax-guard\n  by: owner\n");
        assert_eq!(check(&d, "no id here", &rules(), &l).exit_code(), 1);
        assert_eq!(
            check(&d, "D-2026-12-17-x is malformed", &rules(), &l).exit_code(),
            1
        );
        let ok = check(
            &d,
            "Per owner decision D-20261217-relax-guard.",
            &rules(),
            &l,
        );
        assert_eq!(ok.decision.as_deref(), Some("D-20261217-relax-guard"));
        assert_eq!(ok.exit_code(), 0);
        // a well-formed id the log does not hold is fabricated
        let made_up = check(&d, "Per D-20261218-made-up.", &rules(), &l);
        assert_eq!(made_up.exit_code(), 1);
        assert!(text(&made_up).contains("does not resolve"));
        // no log at all: nothing resolves
        assert_eq!(
            check(&d, "D-20261217-relax-guard", &rules(), &[]).exit_code(),
            1
        );
    }

    // rivet: verifies REQ-037
    #[test]
    fn a_log_holds_whole_ids_only() {
        let id = "D-20261217-relax-guard";
        assert!(log_holds("id: D-20261217-relax-guard\n", id));
        assert!(log_holds("see D-20261217-relax-guard.\n", id));
        assert!(!log_holds("id: D-20261217-relax-guard-2\n", id));
        assert!(!log_holds("id: D-20261217-relax\n", id));
        assert!(!log_holds("id: XD-20261217-relax-guard\n", id));
    }

    // rivet: verifies REQ-037
    #[test]
    fn a_rename_that_moves_a_list_away_relaxes() {
        let d = "diff --git a/.github/required-contexts.txt b/old/contexts.txt\nsimilarity index 100%\nrename from .github/required-contexts.txt\nrename to old/contexts.txt\n";
        assert_eq!(kinds(d), vec![(Direction::Relax, "required list moved")]);
        let d = "diff --git a/notes.txt b/allowlist.txt\nsimilarity index 100%\nrename from notes.txt\nrename to allowlist.txt\n";
        assert_eq!(kinds(d), vec![(Direction::Relax, "ledger moved in")]);
    }

    // rivet: verifies REQ-037
    #[test]
    fn an_empty_diff_compares_nothing() {
        let r = check("", "", &rules(), &[]);
        assert_eq!(r.exit_code(), 1);
        assert!(text(&r).contains("nothing compared"));
    }

    #[test]
    fn line_numbers_follow_the_hunk() {
        let d = "diff --git a/s.sh b/s.sh\n--- a/s.sh\n+++ b/s.sh\n@@ -10,2 +10,3 @@\n a\n-b\n+b || true\n";
        let (_, f) = classify(d, &rules());
        assert_eq!(f[0].line, 11);
    }

    #[test]
    fn a_deleted_required_file_counts_under_its_old_path() {
        let d = "diff --git a/required-contexts.txt b/required-contexts.txt\ndeleted file mode 100644\n--- a/required-contexts.txt\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-Test\n-Kani\n";
        let (_, f) = classify(d, &rules());
        assert_eq!(f.len(), 2);
        assert!(f.iter().all(|x| x.direction == Direction::Relax));
    }
}
