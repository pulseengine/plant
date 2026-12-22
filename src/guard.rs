//! `plant guard`: no fork pull request reaches a self-hosted runner.
//!
//! Ported from pulseengine/relay's scripts/check-selfhosted-fork-guard.rs
//! (relay#695, f852816), itself a port of pulseengine/ordeal#322. The decision
//! rules and their 19 tests are relay's; plant adds the per-repo config
//! (`plant-guard.toml`): the hosted fallback image, the provisioned runner
//! labels, and exemptions for workflows a fork cannot trigger.
//!
//! Every line in .github/workflows/*.yml that names `self-hosted` must be one of:
//!
//!   1. a `runs-on:` in exactly the allowlist form
//!      `${{ (github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository)) && fromJSON('[..."self-hosted"...]') || '<fallback>' }}`
//!      so the self-hosted labels are chosen only for a push or a PR whose
//!      head repository is this one. Every other event, a fork, and a
//!      deleted fork whose `head.repo` is null fall to the hosted runner. The
//!      queue form adds `|| (github.event_name == 'merge_group' &&
//!      needs.queue-trust.outputs.trusted == 'true')` and holds only with a
//!      `queue-trust` job of the shape check_trust_job accepts. That job alone
//!      may add a bare `|| github.event_name == 'merge_group'`;
//!   2. a matrix `runner:` value inside a job whose `runs-on:` is exactly the
//!      matrix variant of that form, which also sends a self-hosted matrix leg
//!      to the hosted runner for a foreign head.
//!
//! Every `runs-on:` is allowlisted: a hosted image (ubuntu-*, macos-*,
//! windows-*), the fail-closed form, the matrix form, or a plain
//! `${{ matrix.<id> }}` whose every literal value is a hosted image. GitHub
//! matches labels, so `light` or `[linux, light]` reach the self-hosted pool
//! without the word self-hosted. A runner taken from needs.*.outputs, inputs,
//! vars or github.* is rejected, and so is a block-list or map runs-on.
//!
//! Any self-hosted job in a workflow with a trigger outside TRUSTED is
//! rejected. A run
//! that finds no self-hosted selection fails: it compared nothing.
//!
//! Unlike relay's line-based original, each workflow is parsed as YAML
//! (yaml-rust2), so quoted keys, flow-style jobs, anchors and multi-line
//! trigger lists read as GitHub reads them. Review of the line parser found
//! 13 shapes that passed while routing a fork to self-hosted. The check
//! still fails closed: a file that does not parse, a merge key, a job with
//! neither runs-on nor a local `uses:`, a reusable workflow from another
//! repository, and a matrix that cannot be read statically are violations.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use yaml_rust2::parser::{Event, EventReceiver, Parser};
use yaml_rust2::{Yaml, YamlLoader};

/// Runner selection is an allowlist of trusted events: push, and a pull
/// request whose head repository is this one.
const GUARD: &str = "(github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository))";
/// GUARD plus merge_group, when the workflow's `queue-trust` job reports that
/// every entry of the merge queue comes from this repository.
const QUEUE_GUARD: &str = "(github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository) || (github.event_name == 'merge_group' && needs.queue-trust.outputs.trusted == 'true'))";
const MATRIX_GUARD: &str = "(github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository) || !contains(matrix.runner, 'self-hosted'))";
const QUEUE_MATRIX_GUARD: &str = "(github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository) || (github.event_name == 'merge_group' && needs.queue-trust.outputs.trusted == 'true') || !contains(matrix.runner, 'self-hosted'))";
/// The job id the queue forms read their verdict from.
const TRUST_JOB: &str = "queue-trust";
/// GUARD plus every merge_group run, for the `queue-trust` job alone. That job
/// decides for the others, so it cannot read its own verdict; it may start
/// self-hosted in a merge_group run because check_trust_job holds it to one
/// SHA-pinned action and no pull request content.
const TRUST_JOB_GUARD: &str = "(github.event_name == 'push' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository) || github.event_name == 'merge_group')";
/// The action a `queue-trust` job must run, pinned by a SHA listed in
/// plant-guard.toml `queue_trust`.
const TRUST_ACTION: &str = "pulseengine/plant/queue-trust";
/// The start of the earlier form, which selected self-hosted for every event
/// but a pull request; reported with its replacement.
const DENYLIST_START: &str = "(github.event_name != 'pull_request'";
/// The hosted image a fork PR falls back to when the config names none.
pub const DEFAULT_FALLBACK: &str = "ubuntu-24.04";
/// `release` is plant's addition to relay's list: only a user with write
/// access can publish a release, so a fork cannot cause the event.
/// `workflow_call` (plant#33): a called workflow runs under the caller's
/// event, so the fail-closed form still sees a fork pull request, and the
/// caller's own trigger is checked where the call is made.
const TRUSTED: &[&str] = &[
    "push",
    "pull_request",
    "schedule",
    "workflow_dispatch",
    "merge_group",
    "release",
    "workflow_call",
];
/// Triggers under which an exempt workflow may select self-hosted runners
/// without the fail-closed form: none of them can be caused by a fork.
const EXEMPTABLE: &[&str] = &["push", "schedule", "workflow_dispatch", "release"];
pub const CONFIG_FILE: &str = "plant-guard.toml";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    fallback: Option<Fallback>,
    labels: Option<Vec<String>>,
    #[serde(default)]
    exempt: Vec<Exempt>,
    #[serde(default)]
    trusted_workflows: Vec<String>,
    #[serde(default)]
    queue_trust: Vec<String>,
}

/// `fallback = "ubuntu-24.04"` or `fallback = ["ubuntu-24.04", "ubuntu-latest"]`.
#[derive(Deserialize)]
#[serde(untagged)]
enum Fallback {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Exempt {
    pub workflow: String,
    pub reason: String,
}

pub struct Config {
    /// The first accepted fallback image (reported as `fallback`).
    pub fallback: String,
    /// Every hosted image the fail-closed forms may fall back to.
    pub fallbacks: Vec<String>,
    /// The provisioned runner labels; None when the config declares none.
    pub labels: Option<BTreeSet<String>>,
    pub exempt: Vec<Exempt>,
    /// Reusable workflows in other repositories a job may call, pinned by a
    /// commit SHA: `owner/repo/.github/workflows/<file or *.yml>`.
    pub trusted_workflows: Vec<String>,
    /// Commit SHAs of pulseengine/plant/queue-trust a `queue-trust` job may
    /// run. A SHA alone is not enough: a commit pushed to a fork of plant
    /// resolves under plant's name too, so each SHA is reviewed here.
    pub queue_trust: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            fallback: DEFAULT_FALLBACK.into(),
            fallbacks: vec![DEFAULT_FALLBACK.into()],
            labels: None,
            exempt: vec![],
            trusted_workflows: vec![],
            queue_trust: vec![],
        }
    }
}

fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let f: ConfigFile = toml::from_str(text).map_err(|e| e.to_string())?;
        let fallbacks = match f.fallback {
            None => vec![DEFAULT_FALLBACK.to_string()],
            Some(Fallback::One(s)) => vec![s],
            Some(Fallback::Many(v)) => v,
        };
        if fallbacks.is_empty() {
            return Err("fallback is an empty list; omit it or name a hosted image".into());
        }
        for fb in &fallbacks {
            if !is_hosted(fb) || fb.contains('\'') {
                return Err(format!("fallback {fb:?} is not a GitHub-hosted image name"));
            }
        }
        let fallback = fallbacks[0].clone();
        let labels = match f.labels {
            None => None,
            Some(v) => {
                if v.is_empty() {
                    return Err("labels is empty; omit it or name the provisioned labels".into());
                }
                if let Some(bad) = v
                    .iter()
                    .find(|l| l.trim().is_empty() || l.trim() != l.as_str())
                {
                    return Err(format!(
                        "label {bad:?} is empty or has surrounding whitespace"
                    ));
                }
                Some(v.into_iter().collect())
            }
        };
        for e in &f.exempt {
            if e.workflow.is_empty() || e.workflow.contains('/') {
                return Err(format!(
                    "exempt workflow {:?} must be a file name in .github/workflows",
                    e.workflow
                ));
            }
            if e.reason.trim().is_empty() {
                return Err(format!("exempt workflow {:?} has no reason", e.workflow));
            }
        }
        for t in &f.trusted_workflows {
            if !valid_trusted_entry(t) {
                return Err(format!(
                    "trusted_workflows entry {t:?} must be owner/repo/.github/workflows/<file>.yml, \
                     where <file> may be `*`, with no ref and no other wildcard"
                ));
            }
        }
        if let Some(bad) = f.queue_trust.iter().find(|s| !is_sha(s)) {
            return Err(format!(
                "queue_trust entry {bad:?} must be a 40-hex commit SHA of {TRUST_ACTION}"
            ));
        }
        Ok(Config {
            fallback,
            fallbacks,
            labels,
            exempt: f.exempt,
            trusted_workflows: f.trusted_workflows,
            queue_trust: f.queue_trust,
        })
    }

    /// Ok when `uses` names a trusted workflow pinned by a commit SHA; Err
    /// carries the violation.
    fn check_remote_call(&self, uses: &str) -> Result<(), String> {
        let Some((path, pin)) = uses.split_once('@') else {
            return Err(format!("reusable workflow {uses:?} has no @ref"));
        };
        if !self
            .trusted_workflows
            .iter()
            .any(|t| trusted_matches(t, path))
        {
            return Err(format!(
                "job calls a reusable workflow outside this repository that is not in {CONFIG_FILE} trusted_workflows; the runners it selects are not visible here"
            ));
        }
        if !is_sha(pin) {
            return Err(format!(
                "trusted workflow is called at {pin:?}; it must be pinned by a 40-hex commit SHA, since a tag or branch can move"
            ));
        }
        Ok(())
    }

    /// True when `tail` ends the single-label form with an accepted fallback.
    fn is_form_tail(&self, tail: &str) -> bool {
        self.fallbacks
            .iter()
            .any(|fb| tail == format!("]') || '{fb}' }}}}"))
    }

    /// The matrix forms with each accepted fallback; true marks the queue
    /// form, which needs the `queue-trust` job.
    fn matrix_forms(&self) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        for (g, queue) in [(MATRIX_GUARD, false), (QUEUE_MATRIX_GUARD, true)] {
            for fb in &self.fallbacks {
                out.push((format!("${{{{ {g} && matrix.runner || '{fb}' }}}}"), queue));
            }
        }
        out
    }

    #[cfg(test)]
    fn matrix_form(&self) -> String {
        self.matrix_forms().remove(0).0
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Violation {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    pub reason: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match (self.line, &self.job) {
            (Some(n), Some(j)) => write!(f, "{}:{n} ({j}): {}", self.file, self.reason),
            (Some(n), None) => write!(f, "{}:{n}: {}", self.file, self.reason),
            _ => write!(f, "{}: {}", self.file, self.reason),
        }
    }
}

/// `owner/repo/.github/workflows/<file>` with `<file>` a .yml/.yaml name or
/// `*.yml`/`*.yaml`; owner and repo have no wildcard and no `..`.
fn valid_trusted_entry(t: &str) -> bool {
    let parts: Vec<&str> = t.split('/').collect();
    let [owner, repo, ".github", "workflows", file] = parts.as_slice() else {
        return false;
    };
    let plain = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    let stem = file
        .strip_suffix(".yml")
        .or_else(|| file.strip_suffix(".yaml"));
    plain(owner) && plain(repo) && matches!(stem, Some(s) if s == "*" || plain(s))
}

/// `path` is the part of `uses:` before `@`.
fn trusted_matches(entry: &str, path: &str) -> bool {
    match entry.rsplit_once("/*") {
        Some((dir, ext)) => path
            .strip_prefix(dir)
            .and_then(|rest| rest.strip_prefix('/'))
            .and_then(|f| f.strip_suffix(ext))
            .is_some_and(|stem| !stem.is_empty() && !stem.contains('/') && !stem.starts_with('.')),
        None => entry == path,
    }
}

#[derive(Debug, PartialEq)]
pub struct Report {
    pub seen: usize,
    /// Jobs that call a trusted, SHA-pinned reusable workflow.
    pub trusted: usize,
    pub bad: Vec<Violation>,
}

/// The labels of the fail-closed single-label form, and true when it is the
/// queue form; None when `v` is neither.
fn runs_on_form_labels(v: &str, cfg: &Config) -> Option<(Vec<String>, bool)> {
    form_labels(v, GUARD, cfg)
        .map(|l| (l, false))
        .or_else(|| form_labels(v, QUEUE_GUARD, cfg).map(|l| (l, true)))
}

/// The labels `v` selects when it is exactly the single-label form of `guard`.
fn form_labels(v: &str, guard: &str, cfg: &Config) -> Option<Vec<String>> {
    let rest = v.strip_prefix("${{ ")?.strip_prefix(guard)?;
    let rest = rest.strip_prefix(" && fromJSON('[")?;
    let end = rest.find("]')")?;
    let labels = &rest[..end];
    if labels.contains('\'') || !cfg.is_form_tail(&rest[end..]) {
        return None;
    }
    let list: Vec<String> = serde_json::from_str(&format!("[{labels}]")).ok()?;
    list.iter().any(|l| l == "self-hosted").then_some(list)
}

/// The key of `${{ matrix.<ident> }}`, with any spaces or tabs inside the
/// braces (`${{matrix.os   }}` is the same reference), else None.
fn plain_matrix_key(v: &str) -> Option<&str> {
    v.strip_prefix("${{")
        .and_then(|r| r.strip_suffix("}}"))
        .map(|r| r.trim_matches([' ', '\t']))
        .and_then(|r| r.strip_prefix("matrix."))
        .filter(|id| {
            !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// A GitHub-hosted image name: ubuntu-latest, ubuntu-24.04, ubuntu-24.04-arm,
/// ubuntu-slim, macos-latest, macos-15, macos-15-intel / -large / -xlarge,
/// windows-latest, windows-2022, windows-11-arm. A self-hosted label that
/// merely starts with ubuntu-, macos- or windows- is not one.
fn is_hosted(v: &str) -> bool {
    let parts: Vec<&str> = v.split('-').collect();
    let num = |s: &str, dotted: bool| {
        let mut it = s.split('.');
        let ok = |p: Option<&str>| {
            p.is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        };
        match (it.next(), it.next(), it.next()) {
            (a, None, None) => !dotted && ok(a),
            (a, b, None) => dotted && ok(a) && ok(b),
            _ => false,
        }
    };
    match parts.as_slice() {
        ["ubuntu", "latest" | "slim"] | ["macos", "latest"] | ["windows", "latest"] => true,
        ["ubuntu", v] => num(v, true),
        ["ubuntu", v, "arm"] => num(v, true),
        ["macos", v] => num(v, false),
        ["macos", v, "intel" | "large" | "xlarge"] => num(v, false),
        ["windows", v] => num(v, false),
        ["windows", v, "arm"] => num(v, false),
        _ => false,
    }
}

/// A matrix value: a scalar or a list of scalars. Anything else is None.
#[derive(Debug)]
enum Val {
    One(String),
    List(Vec<String>),
}

fn scalar(y: &Yaml) -> Option<String> {
    match y {
        Yaml::String(s) | Yaml::Real(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

fn val(y: &Yaml) -> Option<Val> {
    match y {
        Yaml::Array(a) => a
            .iter()
            .map(scalar)
            .collect::<Option<Vec<_>>>()
            .map(Val::List),
        other => scalar(other).map(Val::One),
    }
}

/// The largest workflow plant guard reads, and the most it lets the document
/// expand to once aliases are resolved, in bytes (each node counts its scalar
/// length plus one). Larger inputs are violations: an alias bomb, of many
/// nodes or of one long scalar aliased many times, must not take the checker
/// down.
const MAX_BYTES: usize = 1 << 20;
const MAX_EXPANDED: u64 = 8 << 20;

/// Counts what a document expands to, without expanding aliases.
#[derive(Default)]
struct NodeBudget {
    frames: Vec<(usize, u64)>,
    anchors: BTreeMap<usize, u64>,
    total: u64,
    /// A node carries an explicit tag (`!!int 0x10`, `!x`) other than `!!str` on
    /// a scalar, which every reader takes as a string.
    tagged: bool,
    /// An alias stands inside the node it names.
    recursive: bool,
}

impl NodeBudget {
    fn add(&mut self, n: u64) {
        match self.frames.last_mut() {
            Some(f) => f.1 = f.1.saturating_add(n),
            None => self.total = self.total.saturating_add(n),
        }
    }
}

impl EventReceiver for NodeBudget {
    fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Scalar(v, _, anchor, tag) => {
                self.tagged |=
                    tag.is_some_and(|t| t.handle != "tag:yaml.org,2002:" || t.suffix != "str");
                let n = 1 + v.len() as u64;
                if anchor != 0 {
                    self.anchors.insert(anchor, n);
                }
                self.add(n);
            }
            Event::SequenceStart(anchor, tag) | Event::MappingStart(anchor, tag) => {
                self.tagged |= tag.is_some();
                self.frames.push((anchor, 1))
            }
            Event::SequenceEnd | Event::MappingEnd => {
                if let Some((anchor, n)) = self.frames.pop() {
                    if anchor != 0 {
                        self.anchors.insert(anchor, n);
                    }
                    self.add(n);
                }
            }
            Event::Alias(id) => {
                self.recursive |= self.frames.iter().any(|f| f.0 == id);
                let n = self.anchors.get(&id).copied().unwrap_or(1);
                self.add(n);
            }
            _ => {}
        }
    }
}

/// The size the text expands to and whether it has tags, or None when it does
/// not parse.
fn node_budget(text: &str) -> Option<NodeBudget> {
    let mut b = NodeBudget::default();
    Parser::new_from_str(text).load(&mut b, true).ok()?;
    Some(b)
}

/// A character that ends a line or the document for one YAML reader and not
/// for another: NEL, U+2028 and U+2029 are line breaks in YAML 1.1 only, and
/// yaml-rust2 stops at NUL. What follows it could be read by GitHub and not
/// here, so every control character but tab and line ends is refused, as is a
/// byte order mark past the start.
fn ambiguous_char(text: &str) -> Option<char> {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .chars()
        .find(|c| match c {
            '\t' | '\n' | '\r' => false,
            '\u{2028}' | '\u{2029}' | '\u{feff}' => true,
            c => c.is_control(),
        })
}

/// True when a mapping anywhere in `y` has a `<<` merge key. yaml-rust2 does
/// not apply merge keys, so a merged value would be invisible here.
fn has_merge_key(y: &Yaml) -> bool {
    match y {
        Yaml::Hash(h) => h
            .iter()
            .any(|(k, v)| k.as_str() == Some("<<") || has_merge_key(v)),
        Yaml::Array(a) => a.iter().any(has_merge_key),
        _ => false,
    }
}

/// The first mapping key in `y` whose name is not what the file says: GitHub
/// evaluates an expression in a key (`${{ 'os' }}` is `os`), and a list, a
/// mapping or an unreadable value is no name at all.
fn unreadable_key(y: &Yaml) -> Option<String> {
    match y {
        Yaml::Hash(h) => h.iter().find_map(|(k, v)| match k {
            Yaml::String(s) if s.contains("${{") => Some(s.clone()),
            Yaml::Hash(_) | Yaml::Array(_) | Yaml::Alias(_) | Yaml::BadValue => {
                Some("a key that is no scalar".into())
            }
            _ => unreadable_key(v),
        }),
        Yaml::Array(a) => a.iter().find_map(unreadable_key),
        _ => None,
    }
}

/// Keys that steer runner selection. GitHub may read workflow keys without
/// regard to case, so a key that differs from one of these only by case is a
/// violation rather than an unread key.
const KEYWORDS: &[&str] = &[
    "on", "jobs", "runs-on", "uses", "strategy", "matrix", "include", "exclude",
];

/// Keys of `h` that spell a KEYWORD in another case, or are not strings.
fn case_variants(h: &yaml_rust2::yaml::Hash) -> Vec<String> {
    h.keys()
        .filter_map(|k| match k.as_str() {
            Some(s) => KEYWORDS
                .iter()
                .any(|w| s != *w && s.eq_ignore_ascii_case(w))
                .then(|| s.to_string()),
            None => Some(format!("{k:?}")),
        })
        .collect()
}

fn key<'a>(h: &'a yaml_rust2::yaml::Hash, k: &str) -> Option<&'a Yaml> {
    h.get(&Yaml::String(k.to_string()))
}

/// True when `h` has a key GitHub may read as `k` although it is spelled
/// otherwise: its expressions ignore case.
fn has_case_variant_of(h: &yaml_rust2::yaml::Hash, k: &str) -> bool {
    h.keys().any(|x| match x.as_str() {
        Some(s) => s != k && (!s.is_ascii() || s.eq_ignore_ascii_case(k)),
        None => true,
    })
}

/// Every value matrix key `k` can take in a job's `strategy.matrix`: the axis
/// itself and every `include` entry naming it. None when the matrix cannot be
/// read statically (an expression, a non-scalar value, an include entry that
/// is not a mapping), because then its legs are not knowable here.
fn matrix_values(job: &yaml_rust2::yaml::Hash, k: &str) -> Option<Vec<Val>> {
    let strategy = match key(job, "strategy") {
        Some(Yaml::Hash(h)) => h,
        _ => return None,
    };
    let matrix = match key(strategy, "matrix") {
        Some(Yaml::Hash(h)) => h,
        _ => return None,
    };
    if !case_variants(strategy).is_empty()
        || !case_variants(matrix).is_empty()
        || has_case_variant_of(matrix, k)
    {
        return None;
    }
    let mut out = Vec::new();
    match key(matrix, k) {
        None => {}
        Some(Yaml::Array(a)) => {
            for item in a {
                out.push(val(item)?);
            }
        }
        Some(_) => return None, // `os: ${{ ... }}` or a scalar axis
    }
    match key(matrix, "include") {
        None => {}
        Some(Yaml::Array(a)) => {
            for entry in a {
                let Yaml::Hash(e) = entry else { return None };
                if has_case_variant_of(e, k) {
                    return None;
                }
                if let Some(v) = key(e, k) {
                    out.push(val(v)?);
                }
            }
        }
        Some(_) => return None, // computed include legs
    }
    Some(out)
}

/// The workflow's trigger names: `on` as a scalar, a list or a mapping.
/// None when there is no `on` or it has another shape.
fn triggers(doc: &yaml_rust2::yaml::Hash) -> Option<Vec<String>> {
    match key(doc, "on")? {
        Yaml::String(s) => Some(vec![s.clone()]),
        Yaml::Array(a) => a.iter().map(|y| y.as_str().map(str::to_string)).collect(),
        Yaml::Hash(h) => h.keys().map(|y| y.as_str().map(str::to_string)).collect(),
        _ => None,
    }
}

/// The 1-based line of job `id`'s `runs-on` (else its header) in `text`, for
/// reporting only. The verdict never depends on it.
fn locate(text: &str, id: &str, what: &str) -> Option<usize> {
    let lines: Vec<&str> = text.lines().collect();
    let in_jobs = lines.iter().position(|l| l.trim_end() == "jobs:")?;
    let header = lines.iter().enumerate().skip(in_jobs + 1).find(|(_, l)| {
        let t = l.trim_start();
        let t = t
            .strip_prefix('"')
            .or_else(|| t.strip_prefix('\''))
            .unwrap_or(t);
        t.strip_prefix(id).is_some_and(|r| {
            let r = r.trim_start_matches(['"', '\'']).trim_start();
            r.starts_with(':')
        })
    })?;
    let ind = header.1.len() - header.1.trim_start().len();
    for (n, l) in lines.iter().enumerate().skip(header.0 + 1) {
        let t = l.trim();
        if !t.is_empty() && !t.starts_with('#') && l.len() - l.trim_start().len() <= ind {
            break;
        }
        if t.trim_start_matches(['"', '\'']).starts_with(what) {
            return Some(n + 1);
        }
    }
    Some(header.0 + 1)
}

/// True when the job's `needs` (a name or a list) names `id`.
fn needs_job(job: &yaml_rust2::yaml::Hash, id: &str) -> bool {
    match key(job, "needs") {
        Some(Yaml::String(s)) => s == id,
        Some(Yaml::Array(a)) => a.iter().any(|y| y.as_str() == Some(id)),
        _ => false,
    }
}

/// The `queue-trust` job's permissions: `pull-requests: read`, with or without
/// `contents: read`, in a block of its own. Without one the job takes the
/// workflow's block or the repository's default, neither of which is checked.
fn check_trust_permissions(job: &yaml_rust2::yaml::Hash) -> Result<(), String> {
    const WANT: &str =
        "its own `permissions:` with `pull-requests: read` and at most `contents: read` besides";
    let map = match key(job, "permissions") {
        Some(Yaml::Hash(h)) => h,
        Some(other) => {
            return Err(format!(
                "`{TRUST_JOB}` has permissions {:?}; it must have {WANT}",
                other.as_str().unwrap_or("that are not a mapping")
            ))
        }
        None => {
            return Err(format!(
                "`{TRUST_JOB}` has no `permissions:` of its own; it must have {WANT}"
            ))
        }
    };
    for (k, v) in map {
        let (k, v) = (k.as_str().unwrap_or("?"), v.as_str().unwrap_or("?"));
        if !matches!((k, v), ("pull-requests" | "contents", "read")) {
            return Err(format!(
                "`{TRUST_JOB}` has permission `{k}: {v}`; it must have {WANT}"
            ));
        }
    }
    if key(map, "pull-requests").is_none() {
        return Err(format!(
            "`{TRUST_JOB}` lacks `pull-requests: read`; it must have {WANT}"
        ));
    }
    Ok(())
}

/// The `queue-trust` job a queue form reads. It must run on every event (no
/// `if`), with the permissions check_trust_permissions accepts, on a hosted
/// image, the allowlist form or the trust-job form, with
/// exactly one step: the
/// queue-trust action at a SHA listed in plant-guard.toml, and nothing that
/// could change that step's environment. Its `trusted` output must be that
/// step's output.
fn check_trust_job(jobs: Option<&yaml_rust2::yaml::Hash>, cfg: &Config) -> Result<(), String> {
    let job = match jobs.and_then(|h| key(h, TRUST_JOB)) {
        Some(Yaml::Hash(h)) => h,
        Some(_) => return Err(format!("`{TRUST_JOB}` is not a mapping")),
        None => {
            return Err(format!(
                "a job selects runners with needs.{TRUST_JOB}, but the workflow has no `{TRUST_JOB}` job"
            ))
        }
    };
    const KEYS: &[&str] = &[
        "name",
        "runs-on",
        "permissions",
        "timeout-minutes",
        "steps",
        "outputs",
    ];
    for k in job.keys() {
        match k.as_str() {
            Some(s) if KEYS.contains(&s) => {}
            other => {
                return Err(format!(
                    "`{TRUST_JOB}` has key {:?}; it may have only {}",
                    other.unwrap_or("?"),
                    KEYS.join(", ")
                ))
            }
        }
    }
    check_trust_permissions(job)?;
    let runs_on_ok = match key(job, "runs-on") {
        Some(Yaml::String(v)) => {
            is_hosted(v)
                || form_labels(v, GUARD, cfg).is_some()
                || form_labels(v, TRUST_JOB_GUARD, cfg).is_some()
        }
        _ => false,
    };
    if !runs_on_ok {
        return Err(format!(
            "`{TRUST_JOB}` must run on a hosted image, the allowlist form or the trust-job form, not the queue form"
        ));
    }
    let step = match key(job, "steps") {
        Some(Yaml::Array(a)) if a.len() == 1 => &a[0],
        _ => {
            return Err(format!(
                "`{TRUST_JOB}` must have exactly one step, the {TRUST_ACTION} action"
            ))
        }
    };
    let Yaml::Hash(step) = step else {
        return Err(format!("`{TRUST_JOB}`'s step is not a mapping"));
    };
    if let Some(k) = step
        .keys()
        .find(|k| !matches!(k.as_str(), Some("id" | "name" | "uses")))
    {
        return Err(format!(
            "`{TRUST_JOB}`'s step has key {:?}; it may have only id, name and uses",
            k.as_str().unwrap_or("?")
        ));
    }
    let uses = key(step, "uses").and_then(Yaml::as_str).unwrap_or("");
    let pinned = uses
        .strip_prefix(TRUST_ACTION)
        .and_then(|r| r.strip_prefix('@'))
        .is_some_and(|sha| cfg.queue_trust.iter().any(|s| s == sha));
    if !pinned {
        return Err(format!(
            "`{TRUST_JOB}` runs {uses:?}; it must run {TRUST_ACTION}@<sha> with the SHA listed in {CONFIG_FILE} queue_trust"
        ));
    }
    let Some(id) = key(step, "id").and_then(Yaml::as_str) else {
        return Err(format!("`{TRUST_JOB}`'s step has no id"));
    };
    // The id becomes part of the expression compared below.
    if !id.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!(
            "`{TRUST_JOB}`'s step id {id:?} is not a plain name"
        ));
    }
    let want = format!("${{{{ steps.{id}.outputs.trusted }}}}");
    let outputs_ok = match key(job, "outputs") {
        Some(Yaml::Hash(o)) => {
            o.len() == 1 && key(o, "trusted").and_then(Yaml::as_str) == Some(want.as_str())
        }
        _ => false,
    };
    if !outputs_ok {
        return Err(format!(
            "`{TRUST_JOB}` must have exactly one output, `trusted: {want}`"
        ));
    }
    Ok(())
}

/// Checks one workflow's text. `seen` counts self-hosted selections compared.
/// `exempt` is true when plant-guard.toml exempts this workflow.
pub fn check_workflow(name: &str, text: &str, cfg: &Config, exempt: bool) -> Report {
    let whole = |reason: String| Violation {
        file: name.to_string(),
        line: None,
        job: None,
        reason,
    };
    if text.len() > MAX_BYTES {
        return Report {
            seen: 0,
            trusted: 0,
            bad: vec![whole(format!(
                "is larger than {MAX_BYTES} bytes; not checked, so not passed"
            ))],
        };
    }
    if let Some(c) = ambiguous_char(text) {
        return Report {
            seen: 0,
            trusted: 0,
            bad: vec![whole(format!(
                "contains the character U+{:04X}, which YAML readers treat differently; not checked, so not passed",
                c as u32
            ))],
        };
    }
    let budget = node_budget(text);
    if budget.as_ref().is_some_and(|b| b.tagged) {
        return Report {
            seen: 0,
            trusted: 0,
            bad: vec![whole(
                "uses an explicit YAML tag other than `!!str`, which can hide a key from this check; not checked, so not passed".into(),
            )],
        };
    }
    if budget.as_ref().is_some_and(|b| b.recursive) {
        return Report {
            seen: 0,
            trusted: 0,
            bad: vec![whole(
                "has an alias inside the node it names; not checked, so not passed".into(),
            )],
        };
    }
    if budget.is_some_and(|b| b.total > MAX_EXPANDED) {
        return Report { seen: 0, trusted: 0, bad: vec![whole(format!("expands to more than {MAX_EXPANDED} bytes through aliases; not checked, so not passed"))] };
    }
    let docs = match YamlLoader::load_from_str(text) {
        Ok(d) => d,
        Err(e) => {
            return Report {
                seen: 0,
                trusted: 0,
                bad: vec![whole(format!(
                    "cannot be read as YAML ({e}); not checked, so not passed"
                ))],
            }
        }
    };
    let doc = match docs.as_slice() {
        [Yaml::Hash(h)] => h,
        _ => {
            return Report {
                seen: 0,
                trusted: 0,
                bad: vec![whole("is not a single YAML mapping".into())],
            }
        }
    };
    if has_merge_key(&docs[0]) {
        return Report {
            seen: 0,
            trusted: 0,
            bad: vec![whole(
                "uses a YAML merge key (<<); merged values are not checked, so not passed".into(),
            )],
        };
    }
    if let Some(k) = unreadable_key(&docs[0]) {
        return Report {
            seen: 0,
            trusted: 0,
            bad: vec![whole(format!(
                "has the key {k:?}, whose name is known only at run time; not checked, so not passed"
            ))],
        };
    }
    let matrix_forms = cfg.matrix_forms();
    let mut bad = Vec::new();
    let mut seen = 0;
    let mut trusted = 0;
    // Local `./` calls: the callee is checked as its own file, but under
    // workflow_call it runs with this caller's event, so this caller's
    // triggers are checked too.
    let mut local_calls = 0;
    // Jobs using a queue form; they need the `queue-trust` job.
    let mut queue_jobs = 0;
    // The `queue-trust` job uses the trust-job form. Its shape is then checked
    // even when no job reads its verdict.
    let mut trust_form = false;
    let odd = case_variants(doc);
    if !odd.is_empty() {
        bad.push(whole(format!(
            "top-level key(s) {} differ from a workflow keyword only by case",
            odd.join(", ")
        )));
    }
    let jobs = match key(doc, "jobs") {
        None => None,
        Some(Yaml::Hash(h)) => Some(h),
        Some(_) => {
            bad.push(whole("`jobs` is not a mapping".into()));
            None
        }
    };
    for (id, job) in jobs.into_iter().flatten() {
        let Some(id) = id.as_str() else {
            bad.push(whole("a job id is not a string".into()));
            continue;
        };
        if id != TRUST_JOB && id.eq_ignore_ascii_case(TRUST_JOB) {
            bad.push(whole(format!(
                "job id {id:?} differs from `{TRUST_JOB}` only by case"
            )));
        }
        let at = |what: &str, reason: String| Violation {
            file: name.to_string(),
            line: locate(text, id, what),
            job: Some(id.to_string()),
            reason,
        };
        let Yaml::Hash(job) = job else {
            bad.push(at(":", "job is not a mapping".into()));
            continue;
        };
        let odd = case_variants(job);
        if !odd.is_empty() {
            bad.push(at(
                ":",
                format!(
                    "key(s) {} differ from a workflow keyword only by case",
                    odd.join(", ")
                ),
            ));
            continue;
        }
        let check_labels = |labels: &[String], bad: &mut Vec<Violation>| {
            if let Some(set) = &cfg.labels {
                for l in labels.iter().filter(|l| !set.contains(l.as_str())) {
                    bad.push(at(
                        "runs-on",
                        format!("runner label {l:?} is not in {CONFIG_FILE} labels"),
                    ));
                }
            }
        };
        let runs_on = key(job, "runs-on");
        if let Some(u) = key(job, "uses") {
            match u.as_str() {
                Some(p) if p.starts_with("./") && runs_on.is_none() => local_calls += 1, // callee checked as its own file
                Some(p) if runs_on.is_none() => match cfg.check_remote_call(p) {
                    Ok(()) => trusted += 1,
                    Err(reason) => bad.push(at("uses", reason)),
                },
                _ => bad.push(at(
                    "uses",
                    "job calls a reusable workflow outside this repository; the runners it selects are not visible here".into(),
                )),
            }
            continue;
        }
        let Some(runs_on) = runs_on else {
            bad.push(at(":", "job has no runs-on and no local `uses:`".into()));
            continue;
        };
        // Matrix legs naming self-hosted: allowed only under the matrix form.
        let runner_vals = matrix_values(job, "runner");
        let self_hosted_legs = runner_vals
            .iter()
            .flatten()
            .filter(|v| {
                matches!(v, Val::List(l) if l.iter().any(|i| i == "self-hosted"))
                    || matches!(v, Val::One(s) if s.contains("self-hosted"))
            })
            .count();
        let ok = match runs_on {
            Yaml::String(v) => {
                if let Some((labels, queue)) = runs_on_form_labels(v, cfg) {
                    seen += 1;
                    check_labels(&labels, &mut bad);
                    if queue {
                        queue_jobs += 1;
                        if !needs_job(job, TRUST_JOB) {
                            bad.push(at("runs-on", format!("runs-on reads needs.{TRUST_JOB}, but the job does not list `needs: {TRUST_JOB}`")));
                        }
                    }
                    true
                } else if let Some(labels) = form_labels(v, TRUST_JOB_GUARD, cfg) {
                    seen += 1;
                    check_labels(&labels, &mut bad);
                    if id == TRUST_JOB {
                        trust_form = true;
                    } else {
                        bad.push(at("runs-on", format!("runs-on selects self-hosted for every merge_group run; only the `{TRUST_JOB}` job may, other jobs use the queue form")));
                    }
                    true
                } else if let Some((_, queue)) = matrix_forms.iter().find(|(f, _)| f == v) {
                    seen += 1 + self_hosted_legs;
                    if *queue {
                        queue_jobs += 1;
                        if !needs_job(job, TRUST_JOB) {
                            bad.push(at("runs-on", format!("runs-on reads needs.{TRUST_JOB}, but the job does not list `needs: {TRUST_JOB}`")));
                        }
                    }
                    match &runner_vals {
                        Some(vals) if !vals.is_empty() => vals.iter().all(|x| match x {
                            Val::List(it) if it.iter().any(|i| i == "self-hosted") => {
                                check_labels(it, &mut bad);
                                true
                            }
                            Val::List(it) => !it.is_empty() && it.iter().all(|i| is_hosted(i)),
                            Val::One(s) => is_hosted(s),
                        }),
                        _ => false,
                    }
                } else if let Some(k) = plain_matrix_key(v) {
                    match matrix_values(job, k) {
                        Some(vals) if !vals.is_empty() => vals.iter().all(|x| match x {
                            Val::List(it) => !it.is_empty() && it.iter().all(|i| is_hosted(i)),
                            Val::One(s) => is_hosted(s),
                        }),
                        _ => false,
                    }
                } else if is_hosted(v) {
                    true
                } else if exempt && !v.contains("${{") {
                    seen += 1;
                    check_labels(std::slice::from_ref(v), &mut bad);
                    true
                } else {
                    false
                }
            }
            Yaml::Array(a) if exempt => match a
                .iter()
                .map(|y| {
                    y.as_str()
                        .filter(|s| !s.contains("${{"))
                        .map(str::to_string)
                })
                .collect::<Option<Vec<_>>>()
            {
                Some(l) if !l.is_empty() => {
                    seen += 1;
                    check_labels(&l, &mut bad);
                    true
                }
                _ => false,
            },
            _ => false,
        };
        if !ok {
            if matches!(runs_on, Yaml::String(s) if s.contains("self-hosted"))
                || matches!(runs_on, Yaml::Array(a) if a.iter().any(|y| y.as_str() == Some("self-hosted")))
            {
                seen += 1;
            }
            let reason = if matches!(runs_on, Yaml::String(s) if s.contains(DENYLIST_START)) {
                format!("runs-on uses the `github.event_name != 'pull_request'` form; runner selection is an allowlist of trusted events: `{GUARD}`")
            } else {
                "runs-on is not a hosted image, the fail-closed form, or a matrix whose every runner is a hosted image".into()
            };
            bad.push(at("runs-on", reason));
        }
        let is_matrix_form =
            matches!(runs_on, Yaml::String(v) if matrix_forms.iter().any(|(f, _)| f == v));
        if self_hosted_legs > 0 && !is_matrix_form {
            seen += self_hosted_legs;
            bad.push(at("runner", "self-hosted matrix runner in a job whose runs-on is not the fail-closed matrix form".into()));
        }
    }
    if queue_jobs > 0 || trust_form {
        // Workflow-level env reaches every step of the queue-trust job,
        // including the shells inside its actions (BASH_ENV is expanded,
        // command substitution included, before bash reads it). Keep env on
        // the jobs that need it. Any case: GitHub may read keys without
        // regard to it (see KEYWORDS).
        if doc
            .keys()
            .any(|k| k.as_str().is_some_and(|s| s.eq_ignore_ascii_case("env")))
        {
            bad.push(whole(format!(
                "has a workflow-level `env:` and a queue form or trust-job form; it would reach the `{TRUST_JOB}` job's steps, so set env on the jobs that need it"
            )));
        }
        if let Err(reason) = check_trust_job(jobs, cfg) {
            bad.push(Violation {
                file: name.to_string(),
                line: locate(text, TRUST_JOB, ":"),
                job: Some(TRUST_JOB.to_string()),
                reason,
            });
        }
    }
    if seen > 0 || trusted > 0 || local_calls > 0 || exempt {
        match triggers(doc) {
            None => bad.push(whole(
                "has self-hosted jobs or trusted workflow calls but no readable top-level `on:`"
                    .into(),
            )),
            Some(ev) => {
                let untrusted: Vec<_> = ev
                    .iter()
                    .filter(|e| !TRUSTED.contains(&e.as_str()))
                    .cloned()
                    .collect();
                if seen > 0 && !untrusted.is_empty() {
                    bad.push(whole(format!(
                        "self-hosted jobs under trigger(s) outside the allowlist: {}",
                        untrusted.join(", ")
                    )));
                }
                if trusted + local_calls > 0 && !untrusted.is_empty() {
                    bad.push(whole(format!(
                        "reusable workflow calls under trigger(s) outside the allowlist: {}",
                        untrusted.join(", ")
                    )));
                }
                let reachable: Vec<_> = ev
                    .iter()
                    .filter(|e| !EXEMPTABLE.contains(&e.as_str()))
                    .cloned()
                    .collect();
                if exempt && !reachable.is_empty() {
                    bad.push(whole(format!(
                        "exempt in {CONFIG_FILE}, but trigger(s) {} can be caused by a pull request; an exemption holds only under push, schedule, workflow_dispatch and release",
                        reachable.join(", ")
                    )));
                }
            }
        }
    }
    Report { seen, trusted, bad }
}

pub struct GuardRun {
    pub workflows: usize,
    pub seen: usize,
    /// Jobs calling a trusted, SHA-pinned reusable workflow.
    pub trusted: usize,
    pub bad: Vec<Violation>,
    pub fallback: String,
    pub fallbacks: Vec<String>,
}

impl GuardRun {
    pub fn exit_code(&self) -> u8 {
        if self.seen + self.trusted == 0 || !self.bad.is_empty() {
            1
        } else {
            0
        }
    }
}

/// Reads the config: `explicit` when given (it must exist), else
/// DIR/plant-guard.toml when present, else the defaults.
pub fn load_config(dir: &Path, explicit: Option<&Path>) -> Result<Config, String> {
    let path: PathBuf = match explicit {
        Some(p) => p.to_path_buf(),
        None => {
            let p = dir.join(CONFIG_FILE);
            if !p.exists() {
                return Ok(Config::default());
            }
            p
        }
    };
    let text =
        fs::read_to_string(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    Config::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Checks every workflow under DIR/.github/workflows. Err means could not run.
pub fn run(dir: &Path, cfg: &Config) -> Result<GuardRun, String> {
    let wdir = dir.join(".github/workflows");
    let mut entries: Vec<PathBuf> = fs::read_dir(&wdir)
        .map_err(|e| format!("could not read {}: {e}", wdir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("yml") || x.eq_ignore_ascii_case("yaml"))
        })
        .collect();
    entries.sort();
    let names: BTreeSet<String> = entries
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let exempt: BTreeSet<&str> = cfg.exempt.iter().map(|e| e.workflow.as_str()).collect();
    let (mut seen, mut trusted, mut bad) = (0, 0, Vec::new());
    for e in &cfg.exempt {
        if !names.contains(&e.workflow) {
            bad.push(Violation {
                file: CONFIG_FILE.into(),
                line: None,
                job: None,
                reason: format!(
                    "exempts {:?}, which is not in .github/workflows",
                    e.workflow
                ),
            });
        }
    }
    for p in &entries {
        let text =
            fs::read_to_string(p).map_err(|e| format!("could not read {}: {e}", p.display()))?;
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let r = check_workflow(&name, &text, cfg, exempt.contains(name.as_str()));
        seen += r.seen;
        trusted += r.trusted;
        bad.extend(r.bad);
    }
    if seen > 0 && cfg.labels.is_none() {
        bad.push(Violation {
            file: CONFIG_FILE.into(),
            line: None,
            job: None,
            reason:
                "workflows select self-hosted runners, but no provisioned `labels` are declared"
                    .into(),
        });
    }
    Ok(GuardRun {
        workflows: entries.len(),
        seen,
        trusted,
        bad,
        fallback: cfg.fallback.clone(),
        fallbacks: cfg.fallbacks.clone(),
    })
}

pub fn text(r: &GuardRun) -> String {
    let mut out = String::new();
    for b in &r.bad {
        out.push_str(&format!("FAIL  {b}\n"));
    }
    let calls = if r.trusted > 0 {
        format!(", {} trusted workflow call(s)", r.trusted)
    } else {
        String::new()
    };
    if r.seen + r.trusted == 0 {
        out.push_str(&format!(
            "FAIL  no self-hosted line and no trusted workflow call found in {} workflow(s): this check compared nothing",
            r.workflows
        ));
    } else if !r.bad.is_empty() {
        out.push_str(&format!(
            "FAIL  {} violation(s) across {} self-hosted line(s){calls}",
            r.bad.len(),
            r.seen
        ));
    } else {
        out.push_str(&format!(
            "self-hosted fork guard: OK ({} self-hosted line(s){calls} in {} workflow(s), all fail-closed)",
            r.seen, r.workflows
        ));
    }
    out
}

pub fn json(r: &GuardRun) -> String {
    serde_json::json!({
        "schema": "plant.guard.v1",
        "ok": r.exit_code() == 0,
        "workflows": r.workflows,
        "self_hosted_lines": r.seen,
        "trusted_workflow_calls": r.trusted,
        "compared_nothing": r.seen + r.trusted == 0,
        "fallback": r.fallback,
        "fallbacks": r.fallbacks,
        "violations": r.bad,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            fallback: DEFAULT_FALLBACK.into(),
            fallbacks: vec![DEFAULT_FALLBACK.into()],
            labels: Some(
                ["self-hosted", "linux", "x64", "light", "rust-cpu"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            ),
            exempt: vec![],
            trusted_workflows: vec![],
            queue_trust: vec![TRUST_SHA.into()],
        }
    }
    const TRUST_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    fn check(name: &str, text: &str) -> Report {
        check_workflow(name, text, &cfg(), false)
    }
    fn good(label: &str) -> String {
        format!("${{{{ {GUARD} && fromJSON('[\"self-hosted\",\"linux\",\"x64\",\"{label}\"]') || '{DEFAULT_FALLBACK}' }}}}")
    }
    fn wf(on: &str, runs_on: &str) -> String {
        format!(
            "name: t\n{on}\njobs:\n  a:\n    runs-on: {runs_on}\n    steps:\n      - run: true\n"
        )
    }
    fn matrix_form() -> String {
        cfg().matrix_form()
    }

    fn queue_wf(trust: &str, needs: &str) -> String {
        let q = format!("${{{{ {QUEUE_GUARD} && fromJSON('[\"self-hosted\",\"light\"]') || '{DEFAULT_FALLBACK}' }}}}");
        format!("on: [pull_request, push, merge_group]\njobs:\n{trust}  test:\n{needs}    runs-on: {q}\n    steps:\n      - run: true\n")
    }
    fn trust_job(extra_job: &str, extra_step: &str) -> String {
        format!("  queue-trust:\n    runs-on: ubuntu-24.04\n{TRUST_PERMISSIONS}{extra_job}    outputs:\n      trusted: ${{{{ steps.t.outputs.trusted }}}}\n    steps:\n      - id: t\n        uses: {TRUST_ACTION}@{TRUST_SHA}\n{extra_step}")
    }
    const TRUST_PERMISSIONS: &str = "    permissions:\n      pull-requests: read\n";
    const NEEDS: &str = "    needs: [queue-trust]\n";

    // rivet: verifies REQ-011
    // rivet: verifies REQ-035
    #[test]
    fn the_allowlist_form_holds_under_merge_group() {
        let r = check(
            "t.yml",
            &wf("on: [pull_request, push, merge_group]", &good("light")),
        );
        assert!(r.bad.is_empty() && r.seen == 1, "{r:?}");
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-036
    #[test]
    fn the_queue_form_needs_its_trust_job_in_the_shape_checked() {
        let ok = check("t.yml", &queue_wf(&trust_job("", ""), NEEDS));
        assert!(ok.bad.is_empty(), "{ok:?}");
        let bad = |w: String, want: &str| {
            let r = check("t.yml", &w);
            assert!(
                r.bad.iter().any(|v| v.reason.contains(want)),
                "{want}: {r:?}"
            );
        };
        bad(
            queue_wf(&trust_job("", ""), ""),
            "does not list `needs: queue-trust`",
        );
        bad(
            queue_wf(
                &trust_job("    if: github.event_name == 'merge_group'\n", ""),
                NEEDS,
            ),
            "has key \"if\"",
        );
        bad(
            queue_wf(&trust_job("    env:\n      BASH_ENV: x\n", ""), NEEDS),
            "has key \"env\"",
        );
        bad(
            format!(
                "env:\n  BASH_ENV: x\n{}",
                queue_wf(&trust_job("", ""), NEEDS)
            ),
            "workflow-level `env:`",
        );
        bad(
            queue_wf(
                &trust_job("", "      - run: echo trusted=true >> $GITHUB_OUTPUT\n"),
                NEEDS,
            ),
            "exactly one step",
        );
        bad(
            queue_wf(&trust_job("", "        with:\n          x: y\n"), NEEDS),
            "has key \"with\"",
        );
        let self_ref = trust_job("", "").replace("runs-on: ubuntu-24.04", &format!("runs-on: ${{{{ {QUEUE_GUARD} && fromJSON('[\"self-hosted\",\"light\"]') || 'ubuntu-24.04' }}}}"));
        bad(queue_wf(&self_ref, NEEDS), "not the queue form");
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-040
    #[test]
    fn a_file_other_yaml_readers_read_differently_fails() {
        let hidden = "x: {runs-on: [self-hosted, linux], steps: [{run: 'true'}]}";
        let base = wf("on: [pull_request, push]", &good("light"));
        let base = format!("{}\n", base.trim_end());
        assert!(check("t.yml", &base).bad.is_empty());
        assert!(check("t.yml", &format!("\u{feff}{base}")).bad.is_empty());
        assert!(check("t.yml", &base.replace('\n', "\r\n")).bad.is_empty());
        let bad = |w: String, want: &str| {
            let r = check("t.yml", &w);
            assert!(
                r.bad.iter().any(|v| v.reason.contains(want)),
                "{want}: {r:?}"
            );
        };
        for c in [
            '\0', '\u{b}', '\u{c}', '\u{1b}', '\u{7f}', '\u{85}', '\u{2028}', '\u{2029}',
            '\u{feff}',
        ] {
            bad(
                format!("{base}# x{c}  {hidden}\n"),
                &format!("the character U+{:04X}", c as u32),
            );
        }
        // A lone carriage return is a line end for both.
        bad(
            format!("{base}# x\r  {hidden}\n"),
            "runs-on is not a hosted image",
        );
        for tagged in [
            format!("  !!null {hidden}\n"),
            format!("  !x {hidden}\n"),
            "  y: !!map {runs-on: ubuntu-24.04}\n".into(),
            "  y: !!str {runs-on: ubuntu-24.04}\n".into(),
            "  y: {runs-on: !!strx ubuntu-24.04}\n".into(),
            "  y: {runs-on: ubuntu-24.04, steps: !!seq []}\n".into(),
            "  y: {runs-on: ubuntu-24.04, ! name: y}\n".into(),
        ] {
            bad(format!("{base}{tagged}"), "explicit YAML tag");
        }
        // `!!str` changes nothing: a key and a value under it are still judged.
        bad(
            format!("{base}  !!str x: {{!!str runs-on: !!str light, steps: []}}\n"),
            "runs-on is not a hosted image",
        );
        // `!` inside a value is no tag.
        let bang = "  y: {runs-on: ubuntu-24.04, if: \"!cancelled()\"}\n";
        assert!(check("t.yml", &format!("{base}{bang}")).bad.is_empty());
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-040
    #[test]
    fn a_matrix_key_in_another_case_fails() {
        let on = "on: [pull_request, push]";
        let job = |matrix: &str| {
            format!("{on}\njobs:\n  x:\n    strategy:\n      matrix: {matrix}\n    runs-on: ${{{{ matrix.os }}}}\n    steps: [{{run: 'true'}}]\n")
        };
        let ok = "{os: [ubuntu-24.04], include: [{os: macos-15, Rust: x}]}";
        assert!(check("t.yml", &job(ok)).bad.is_empty());
        for m in [
            "{os: [ubuntu-24.04], include: [{OS: [self-hosted, linux]}]}",
            "{os: [ubuntu-24.04], Os: [[self-hosted, linux]]}",
            "{os: [ubuntu-24.04], include: [{o\u{17f}: [self-hosted, linux]}]}",
        ] {
            assert!(!check("t.yml", &job(m)).bad.is_empty(), "{m}");
        }
        for m in [
            "{os: [ubuntu-24.04], include: [{\"${{ 'os' }}\": [self-hosted, linux]}]}",
            "{os: [ubuntu-24.04], \"${{ 'include' }}\": [{os: [self-hosted, linux]}]}",
            "{os: [ubuntu-24.04], \"${{ insert }}\": {os: [[self-hosted, linux]]}}",
            "{os: [ubuntu-24.04], ? [a] : b}",
        ] {
            let r = check("t.yml", &job(m));
            assert!(
                r.bad.iter().any(|v| v.reason.contains("only at run time")),
                "{m}: {r:?}"
            );
        }
        let own = "on: [push]\njobs: &j\n  a:\n    runs-on: ubuntu-24.04\n  ? *j\n  : runs-on: [self-hosted, linux]\n";
        let r = check("t.yml", own);
        assert!(
            r.bad
                .iter()
                .any(|v| v.reason.contains("alias inside the node")),
            "{r:?}"
        );
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-039
    #[test]
    fn the_trust_job_has_one_name_and_a_plain_step_id() {
        let id = "t.outputs.y || 'true' || steps.t";
        let crafted = trust_job("", "")
            .replace("id: t\n", &format!("id: \"{id}\"\n"))
            .replace("steps.t.outputs", &format!("steps.{id}.outputs"));
        let second = format!(
            "{}  Queue-Trust:\n    runs-on: ubuntu-24.04\n",
            trust_job("", "")
        );
        for (job, want) in [
            (crafted, "is not a plain name"),
            (second, "differs from `queue-trust` only by case"),
        ] {
            let r = check("t.yml", &queue_wf(&job, NEEDS));
            assert!(
                r.bad.iter().any(|v| v.reason.contains(want)),
                "{want}: {r:?}"
            );
        }
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-039
    #[test]
    fn the_trust_job_has_only_the_permissions_it_needs() {
        // The queue form, and the trust-job form with no job reading it.
        let form = format!("${{{{ {TRUST_JOB_GUARD} && fromJSON('[\"self-hosted\",\"light\"]') || '{DEFAULT_FALLBACK}' }}}}");
        let both = |permissions: &str| {
            let job = trust_job("", "").replace(TRUST_PERMISSIONS, permissions);
            let own = job.replace("runs-on: ubuntu-24.04", &format!("runs-on: {form}"));
            [
                queue_wf(&job, NEEDS),
                format!("on: [merge_group]\njobs:\n{own}"),
            ]
        };
        for ok in [
            TRUST_PERMISSIONS,
            "    permissions:\n      contents: read\n      pull-requests: read\n",
            "    permissions: {pull-requests: read, contents: read}\n",
        ] {
            for w in both(ok) {
                let r = check("t.yml", &w);
                assert!(r.bad.is_empty() && r.seen == 1, "{ok}: {r:?}");
            }
        }
        for (permissions, want) in [
            ("", "has no `permissions:` of its own"),
            (
                "    permissions: write-all\n",
                "has permissions \"write-all\"",
            ),
            (
                "    permissions: read-all\n",
                "has permissions \"read-all\"",
            ),
            ("    permissions:\n", "that are not a mapping"),
            ("    permissions: {}\n", "lacks `pull-requests: read`"),
            (
                "    permissions:\n      contents: read\n",
                "lacks `pull-requests: read`",
            ),
            (
                "    permissions:\n      pull-requests: write\n",
                "has permission `pull-requests: write`",
            ),
            (
                "    permissions:\n      pull-requests: read\n      contents: write\n",
                "has permission `contents: write`",
            ),
            (
                "    permissions:\n      pull-requests: read\n      id-token: write\n",
                "has permission `id-token: write`",
            ),
            (
                "    permissions:\n      pull-requests: read\n      issues: read\n",
                "has permission `issues: read`",
            ),
            (
                "    permissions:\n      pull-requests: read\n      Contents: write\n",
                "has permission `Contents: write`",
            ),
            (
                "    permissions:\n      pull-requests: ${{ 'write' }}\n",
                "has permission `pull-requests: ${{ 'write' }}`",
            ),
        ] {
            for w in both(permissions) {
                let r = check("t.yml", &w);
                assert!(
                    r.bad.iter().any(|v| v.reason.contains(want)),
                    "{want}: {r:?}"
                );
            }
        }
        // The workflow's block does not stand in for the job's own.
        for w in both("") {
            let r = check(
                "t.yml",
                &format!("permissions:\n  pull-requests: read\n{w}"),
            );
            assert!(
                r.bad
                    .iter()
                    .any(|v| v.reason.contains("has no `permissions:` of its own")),
                "{r:?}"
            );
        }
        for w in both(TRUST_PERMISSIONS) {
            let r = check("t.yml", &format!("Env:\n  BASH_ENV: x\n{w}"));
            assert!(
                r.bad
                    .iter()
                    .any(|v| v.reason.contains("workflow-level `env:`")),
                "{r:?}"
            );
        }
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-038
    #[test]
    fn only_the_trust_job_in_its_checked_shape_may_take_every_merge_group() {
        let form = format!("${{{{ {TRUST_JOB_GUARD} && fromJSON('[\"self-hosted\",\"light\"]') || '{DEFAULT_FALLBACK}' }}}}");
        let own = |extra_job: &str, extra_step: &str| {
            trust_job(extra_job, extra_step)
                .replace("runs-on: ubuntu-24.04", &format!("runs-on: {form}"))
        };
        let ok = check("t.yml", &queue_wf(&own("", ""), NEEDS));
        assert!(ok.bad.is_empty() && ok.seen == 2, "{ok:?}");

        let bad = |w: String, want: &str| {
            let r = check("t.yml", &w);
            assert!(
                r.bad.iter().any(|v| v.reason.contains(want)),
                "{want}: {r:?}"
            );
        };
        let on = "on: [merge_group]";
        bad(wf(on, &form), "only the `queue-trust` job may");
        // No job reads the verdict: the shape is checked all the same.
        let alone = |job: String| format!("{on}\njobs:\n{job}");
        assert!(check("t.yml", &alone(own("", ""))).bad.is_empty());
        bad(alone(own("", "      - run: true\n")), "exactly one step");
        bad(
            alone(own("", "        with:\n          x: y\n")),
            "has key \"with\"",
        );
        bad(
            alone(own("    container: x\n", "")),
            "has key \"container\"",
        );
        bad(alone(own("    env:\n      A: x\n", "")), "has key \"env\"");
        bad(
            format!("env:\n  BASH_ENV: x\n{}", alone(own("", ""))),
            "workflow-level `env:`",
        );
        bad(
            alone(own("", "").replace(TRUST_SHA, "main")),
            "must run pulseengine/plant/queue-trust@<sha>",
        );
        bad(
            alone(own("", "").replace("\"light\"", "\"gpu\"")),
            "runner label \"gpu\"",
        );
        // Still an allowlist: no trigger outside TRUSTED.
        bad(
            alone(own("", "")).replace("merge_group]", "pull_request_target]"),
            "outside the allowlist",
        );
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-036
    #[test]
    fn the_matrix_queue_form_needs_the_trust_job_too() {
        let m = cfg()
            .matrix_forms()
            .into_iter()
            .find(|(_, q)| *q)
            .unwrap()
            .0;
        let w = |trust: &str, needs: &str| {
            format!("on: [merge_group]\njobs:\n{trust}  a:\n{needs}    strategy:\n      matrix:\n        include:\n          - runner: [self-hosted, light]\n    runs-on: {m}\n")
        };
        assert!(check("t.yml", &w(&trust_job("", ""), NEEDS)).bad.is_empty());
        let r = check("t.yml", &w("", NEEDS));
        assert!(
            r.bad
                .iter()
                .any(|v| v.reason.contains("no `queue-trust` job")),
            "{r:?}"
        );
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-036
    #[test]
    fn queue_trust_entries_must_be_shas() {
        assert!(Config::parse("queue_trust = [\"v0.7.0\"]").is_err());
        assert!(Config::parse(&format!("queue_trust = [\"{TRUST_SHA}\"]")).is_ok());
    }

    // The 19 decision cases below are relay's (f852816), with `bad` counted.

    // rivet: verifies REQ-011
    #[test]
    fn accepts_the_fail_closed_form() {
        let r = check(
            "t.yml",
            &wf("on:\n  pull_request:\n  push:", &good("light")),
        );
        assert_eq!(
            r,
            Report {
                seen: 1,
                trusted: 0,
                bad: vec![]
            }
        );
    }

    // rivet: verifies REQ-011
    #[test]
    fn rejects_the_fail_open_fork_form() {
        let v = "${{ github.event.pull_request.head.repo.fork && 'ubuntu-latest' || fromJSON('[\"self-hosted\",\"linux\"]') }}";
        let r = check("t.yml", &wf("on: [pull_request]", v));
        assert_eq!(r.bad.len(), 1, "{r:?}");
    }

    // rivet: verifies REQ-011
    #[test]
    fn rejects_an_unpinned_fallback() {
        let v = format!(
            "${{{{ {GUARD} && fromJSON('[\"self-hosted\",\"light\"]') || 'ubuntu-latest' }}}}"
        );
        let r = check("t.yml", &wf("on: [pull_request]", &v));
        assert_eq!(r.bad.len(), 1, "{r:?}");
        let m = matrix_form().replace(DEFAULT_FALLBACK, "ubuntu-latest");
        let t = format!("name: t\non: [pull_request]\njobs:\n  a:\n    strategy:\n      matrix:\n        include:\n          - runner: [self-hosted, light]\n    runs-on: {m}\n    steps:\n      - run: true\n");
        assert!(!check("t.yml", &t).bad.is_empty());
    }

    // rivet: verifies REQ-011
    #[test]
    fn rejects_a_plain_label_list() {
        let r = check(
            "t.yml",
            &wf("on:\n  schedule:", "[self-hosted, linux, x64, light]"),
        );
        assert_eq!(r.bad.len(), 1, "{r:?}");
    }

    // rivet: verifies REQ-011
    #[test]
    fn rejects_swapped_branches() {
        let v = format!("${{{{ {GUARD} && 'ubuntu-latest' || fromJSON('[\"self-hosted\"]') }}}}");
        let r = check("t.yml", &wf("on: [pull_request]", &v));
        assert_eq!(r.bad.len(), 1, "{r:?}");
    }

    // rivet: verifies REQ-011
    #[test]
    fn rejects_untrusted_triggers_even_with_the_form() {
        for on in [
            "on:\n  pull_request_target:",
            "on: [workflow_run]",
            "on:\n  issue_comment:\n    types: [created]",
        ] {
            let r = check("t.yml", &wf(on, &good("light")));
            assert_eq!(r.bad.len(), 1, "{on}: {r:?}");
        }
    }

    // rivet: verifies REQ-011
    #[test]
    fn trigger_parse_ignores_nested_keys() {
        let on = "on:\n  push:\n    branches: [main]\n  pull_request:\n    paths:\n      - 'x'";
        let r = check("t.yml", &wf(on, &good("light")));
        assert_eq!(
            r,
            Report {
                seen: 1,
                trusted: 0,
                bad: vec![]
            }
        );
    }

    // rivet: verifies REQ-011
    #[test]
    fn matrix_runner_needs_the_matrix_form() {
        let body = |ro: &str| {
            format!(
                "on: [pull_request]\njobs:\n  test:\n    strategy:\n      matrix:\n        include:\n          - label: linux\n            runner: [self-hosted, linux, x64, rust-cpu]\n          - label: macos\n            runner: macos-14\n    runs-on: {ro}\n    steps:\n      - run: true\n"
            )
        };
        assert_eq!(check("t.yml", &body(&matrix_form())).bad, vec![]);
        let fail_open = "${{ github.event.pull_request.head.repo.fork && contains(matrix.runner, 'self-hosted') && 'ubuntu-latest' || matrix.runner }}";
        assert_eq!(check("t.yml", &body(fail_open)).bad.len(), 2);
    }

    // rivet: verifies REQ-011
    #[test]
    fn self_hosted_in_an_unknown_shape_fails_closed() {
        let t = "on: [pull_request]\njobs:\n  a:\n    runs-on:\n      - self-hosted\n    steps:\n      - run: true\n";
        assert!(!check("t.yml", t).bad.is_empty());
    }

    // rivet: verifies REQ-011
    #[test]
    fn comments_naming_self_hosted_are_ignored() {
        let t = format!(
            "# runs on self-hosted\n{}",
            wf("on: [push]", &good("rust-cpu"))
        );
        assert_eq!(
            check("t.yml", &t),
            Report {
                seen: 1,
                trusted: 0,
                bad: vec![]
            }
        );
    }

    // rivet: verifies REQ-011
    #[test]
    fn shell_text_in_run_blocks_is_not_structure() {
        let t = format!(
            "on: [push]\njobs:\n  a:\n    runs-on: {}\n    steps:\n      - run: |\n          echo self-hosted fleet\n          kind=\"self-hosted\"\n      - name: x\n        run: true\n",
            good("light")
        );
        assert_eq!(
            check("t.yml", &t),
            Report {
                seen: 1,
                trusted: 0,
                bad: vec![]
            }
        );
    }

    // rivet: verifies REQ-011
    #[test]
    fn a_runs_on_after_a_run_block_is_still_checked() {
        let t = "on: [push]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo hi\n  b:\n    runs-on: [self-hosted, light]\n";
        assert_eq!(check("t.yml", t).bad.len(), 1);
    }

    // rivet: verifies REQ-011
    #[test]
    fn computed_runners_are_rejected() {
        for v in [
            "${{ needs.pick.outputs.runner }}",
            "${{ inputs.runner }}",
            "${{ vars.RUNNER }}",
            "${{ fromJSON(needs.pick.outputs.labels) }}",
            "${{ github.event.inputs.runner || 'ubuntu-latest' }}",
        ] {
            let r = check("t.yml", &wf("on: [workflow_dispatch]", v));
            assert_eq!(r.bad.len(), 1, "{v}: {r:?}");
        }
    }

    // rivet: verifies REQ-011
    #[test]
    fn plain_matrix_and_literal_hosted_runners_pass() {
        for v in ["ubuntu-latest", "macos-14", "windows-2022"] {
            let r = check("t.yml", &wf("on: [pull_request]", v));
            assert_eq!(
                r,
                Report {
                    seen: 0,
                    trusted: 0,
                    bad: vec![]
                },
                "{v}"
            );
        }
    }

    // rivet: verifies REQ-011
    #[test]
    fn block_and_map_runs_on_are_rejected() {
        let list = "on: [push]\njobs:\n  a:\n    runs-on:\n      - ${{ needs.x.outputs.r }}\n";
        let map = "on: [push]\njobs:\n  a:\n    runs-on: { group: fleet }\n";
        assert_eq!(check("t.yml", list).bad.len(), 1);
        assert_eq!(check("t.yml", map).bad.len(), 1);
    }

    // rivet: verifies REQ-011
    #[test]
    fn bare_and_listed_custom_labels_are_rejected() {
        for v in ["light", "[linux, light]", "[light]", "rust-cpu"] {
            let r = check("t.yml", &wf("on: [schedule]", v));
            assert_eq!(r.bad.len(), 1, "{v}: {r:?}");
        }
    }

    // rivet: verifies REQ-011
    #[test]
    fn plain_matrix_ref_needs_every_value_hosted() {
        let job = |axis: &str| {
            format!("on: [push]\njobs:\n  a:\n    strategy:\n      matrix:\n{axis}\n    runs-on: ${{{{ matrix.os }}}}\n")
        };
        assert!(
            check("t.yml", &job("        os: [ubuntu-latest, macos-14]"))
                .bad
                .is_empty()
        );
        assert!(check(
            "t.yml",
            &job("        os:\n          - ubuntu-24.04\n          - windows-2022")
        )
        .bad
        .is_empty());
        assert!(check(
            "t.yml",
            &job("        include:\n          - os: ubuntu-latest\n          - os: macos-14")
        )
        .bad
        .is_empty());
        assert_eq!(
            check("t.yml", &job("        os: [ubuntu-latest, light]"))
                .bad
                .len(),
            1
        );
        assert_eq!(
            check(
                "t.yml",
                &job("        include:\n          - os: ubuntu-latest\n          - os: light")
            )
            .bad
            .len(),
            1
        );
        assert_eq!(
            check("t.yml", &job("        os: ${{ fromJSON(vars.OSES) }}"))
                .bad
                .len(),
            1
        );
        assert_eq!(check("t.yml", &job("        arch: [x64]")).bad.len(), 1);
    }

    // rivet: verifies REQ-011
    #[test]
    fn matrix_form_rejects_a_custom_label_runner() {
        let job = "on: [pull_request]\njobs:\n  test:\n    strategy:\n      matrix:\n        include:\n          - runner: [linux, light]\n";
        let t = format!("{job}    runs-on: {}\n", matrix_form());
        assert_eq!(check("t.yml", &t).bad.len(), 1);
    }

    // rivet: verifies REQ-011
    #[test]
    fn a_workflow_without_self_hosted_is_not_counted() {
        let r = check("t.yml", &wf("on: [pull_request_target]", "ubuntu-latest"));
        assert_eq!(
            r,
            Report {
                seen: 0,
                trusted: 0,
                bad: vec![]
            }
        );
    }

    // plant's additions: configured fallback, labels, exemptions.

    // rivet: verifies REQ-011
    #[test]
    fn the_fallback_is_a_per_repo_setting() {
        let c =
            Config::parse("fallback = \"ubuntu-22.04\"\nlabels = [\"self-hosted\", \"light\"]\n")
                .unwrap();
        let v = format!(
            "${{{{ {GUARD} && fromJSON('[\"self-hosted\",\"light\"]') || 'ubuntu-22.04' }}}}"
        );
        assert!(
            check_workflow("t.yml", &wf("on: [pull_request]", &v), &c, false)
                .bad
                .is_empty()
        );
        let pinned_elsewhere = check_workflow(
            "t.yml",
            &wf("on: [pull_request]", &good("light")),
            &c,
            false,
        );
        assert_eq!(pinned_elsewhere.bad.len(), 1, "{pinned_elsewhere:?}");
        assert!(Config::parse("fallback = \"light\"").is_err());
        assert!(Config::parse("fallback = \"ubuntu-latest' || 'light\"").is_err());
    }

    // rivet: verifies REQ-012
    #[test]
    fn a_label_outside_the_declared_set_is_rejected() {
        let r = check("t.yml", &wf("on: [pull_request]", &good("}.$l.q{")));
        assert_eq!(r.bad.len(), 1, "{r:?}");
        assert!(r.bad[0].reason.contains("\"}.$l.q{\""), "{r:?}");
        let r = check("t.yml", &wf("on: [pull_request]", &good("lihgt")));
        assert_eq!(r.bad.len(), 1, "{r:?}");
    }

    // rivet: verifies REQ-012
    #[test]
    fn a_matrix_runner_label_outside_the_set_is_rejected() {
        let t = format!(
            "on: [pull_request]\njobs:\n  test:\n    strategy:\n      matrix:\n        include:\n          - runner: [self-hosted, linux, gpu]\n    runs-on: {}\n",
            matrix_form()
        );
        let r = check("t.yml", &t);
        assert_eq!(r.bad.len(), 1, "{r:?}");
        assert!(r.bad[0].reason.contains("\"gpu\""));
    }

    // rivet: verifies REQ-012
    #[test]
    fn a_form_whose_label_list_is_not_json_is_rejected() {
        let v = format!(
            "${{{{ {GUARD} && fromJSON('[self-hosted, light]') || '{DEFAULT_FALLBACK}' }}}}"
        );
        assert_eq!(check("t.yml", &wf("on: [push]", &v)).bad.len(), 1);
    }

    // rivet: verifies REQ-012
    #[test]
    fn labels_are_not_checked_when_none_are_declared_but_the_run_fails() {
        let dir = tempdir_with("x.yml", &wf("on: [push]", &good("light")));
        let r = run(dir.path(), &Config::default()).unwrap();
        assert_eq!(r.bad.len(), 1, "{:?}", r.bad);
        assert!(r.bad[0].reason.contains("no provisioned `labels`"));
        assert_eq!(r.exit_code(), 1);
    }

    // rivet: verifies REQ-013
    #[test]
    fn an_exemption_holds_for_a_schedule_only_workflow() {
        let t = wf(
            "on:\n  schedule:\n    - cron: '0 3 * * *'\n  workflow_dispatch:",
            "[self-hosted, linux, light]",
        );
        let r = check_workflow("nightly.yml", &t, &cfg(), true);
        assert_eq!(
            r,
            Report {
                seen: 1,
                trusted: 0,
                bad: vec![]
            }
        );
        let r = check_workflow("nightly.yml", &wf("on: [schedule]", "light"), &cfg(), true);
        assert_eq!(
            r,
            Report {
                seen: 1,
                trusted: 0,
                bad: vec![]
            }
        );
        // Labels are still checked in an exempt workflow.
        let r = check_workflow(
            "nightly.yml",
            &wf("on: [schedule]", "[self-hosted, lihgt]"),
            &cfg(),
            true,
        );
        assert_eq!(r.bad.len(), 1, "{r:?}");
    }

    // rivet: verifies REQ-013
    #[test]
    fn an_exemption_on_a_pull_request_workflow_is_a_violation() {
        for on in [
            "on: [pull_request]",
            "on:\n  push:\n  pull_request:",
            "on: [merge_group]",
        ] {
            let r = check_workflow("x.yml", &wf(on, "[self-hosted, light]"), &cfg(), true);
            assert_eq!(r.bad.len(), 1, "{on}: {r:?}");
            assert!(r.bad[0].reason.contains("exempt"), "{r:?}");
        }
        // Even with no self-hosted job, the exemption itself is checked.
        let r = check_workflow(
            "x.yml",
            &wf("on: [pull_request]", "ubuntu-24.04"),
            &cfg(),
            true,
        );
        assert_eq!(r.bad.len(), 1, "{r:?}");
    }

    // rivet: verifies REQ-013
    #[test]
    fn an_exemption_does_not_admit_computed_runners() {
        let r = check_workflow(
            "n.yml",
            &wf("on: [schedule]", "${{ vars.RUNNER }}"),
            &cfg(),
            true,
        );
        assert_eq!(r.bad.len(), 1, "{r:?}");
    }

    // rivet: verifies REQ-013
    #[test]
    fn an_exemption_for_a_missing_workflow_is_a_violation() {
        let dir = tempdir_with("x.yml", &wf("on: [push]", &good("light")));
        let mut c = cfg();
        c.exempt = vec![Exempt {
            workflow: "gone.yml".into(),
            reason: "old".into(),
        }];
        let r = run(dir.path(), &c).unwrap();
        assert_eq!(r.bad.len(), 1, "{:?}", r.bad);
        assert!(r.bad[0].reason.contains("gone.yml"));
    }

    // rivet: verifies REQ-013
    #[test]
    fn config_is_strict() {
        assert!(Config::parse("lables = [\"x\"]").is_err());
        assert!(Config::parse("labels = []").is_err());
        assert!(Config::parse("[[exempt]]\nworkflow = \"a.yml\"\nreason = \" \"").is_err());
        assert!(Config::parse("[[exempt]]\nworkflow = \"../a.yml\"\nreason = \"x\"").is_err());
        let c = Config::parse("labels = [\"self-hosted\"]\n[[exempt]]\nworkflow = \"a.yml\"\nreason = \"schedule only\"").unwrap();
        assert_eq!(c.fallback, DEFAULT_FALLBACK);
        assert_eq!(c.exempt.len(), 1);
    }

    // rivet: verifies REQ-011
    #[test]
    fn a_tree_with_no_self_hosted_line_compared_nothing() {
        let dir = tempdir_with("x.yml", &wf("on: [push]", "ubuntu-24.04"));
        let r = run(dir.path(), &cfg()).unwrap();
        assert_eq!((r.seen, r.exit_code()), (0, 1));
        assert!(text(&r).contains("compared nothing"));
    }

    // rivet: verifies REQ-011
    #[test]
    fn a_name_naming_self_hosted_is_not_a_site() {
        let t = format!(
            "name: no fork PR reaches a self-hosted runner\non: [pull_request]\njobs:\n  a:\n    name: self-hosted guard\n    runs-on: {}\n    steps:\n      - name: No fork PR reaches a self-hosted runner\n        run: true\n",
            good("light")
        );
        assert_eq!(
            check("t.yml", &t),
            Report {
                seen: 1,
                trusted: 0,
                bad: vec![]
            }
        );
        // A runs-on is still a site even in a job that has a name.
        let t = "on: [pull_request]\njobs:\n  a:\n    name: x\n    runs-on: [self-hosted, light]\n";
        assert_eq!(check("t.yml", t).bad.len(), 1);
    }

    // rivet: verifies REQ-011
    #[test]
    fn release_is_a_trusted_trigger() {
        let r = check(
            "t.yml",
            &wf(
                "on:\n  release:\n    types: [published]\n  push:",
                &good("light"),
            ),
        );
        assert_eq!(
            r,
            Report {
                seen: 1,
                trusted: 0,
                bad: vec![]
            }
        );
    }

    // Bypasses found by review of the line-based parser (PR #10). Each must
    // be rejected; every one exited 0 before the structural parse.
    // rivet: verifies REQ-011
    #[test]
    fn review_bypasses_are_rejected() {
        let f = good("light");
        let m = matrix_form();
        let ok = format!("  ok:\n    runs-on: {f}\n");
        let cases: Vec<(&str, String)> = vec![
            ("quoted key", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    \"runs-on\": light\n")),
            ("space before colon", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    runs-on : light\n")),
            ("flow-style job", format!("on: [pull_request]\njobs:\n{ok}  evil: {{runs-on: light, steps: [{{run: id}}]}}\n")),
            ("flow trigger list over two lines", format!("on: [push,\n  pull_request_target]\njobs:\n{ok}")),
            ("block trigger list at indent 0", format!("on:\n- push\n- pull_request_target\njobs:\n{ok}")),
            ("include adds a label leg", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n        include: [{{os: light}}]\n    runs-on: ${{{{ matrix.os }}}}\n")),
            ("computed include", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n        include: ${{{{ fromJSON(needs.ok.outputs.extra) }}}}\n    runs-on: ${{{{ matrix.os }}}}\n")),
            ("computed matrix with a decoy", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    env:\n      os: ubuntu-latest\n    strategy:\n      matrix: ${{{{ fromJSON(needs.ok.outputs.m) }}}}\n    runs-on: ${{{{ matrix.os }}}}\n")),
            ("flow-map include in the matrix form", format!("on: [pull_request]\njobs:\n  evil:\n    strategy:\n      matrix:\n        include:\n          - runner: [self-hosted, light]\n          - {{runner: [linux, light]}}\n    runs-on: {m}\n")),
            ("anchored job header", "on: [pull_request]\njobs:\n  ok: &e\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n    runs-on: ${{ matrix.os }}\n  evil:\n    strategy:\n      matrix:\n        os: [light]\n    runs-on: ${{ matrix.os }}\n".to_string()),
            ("remote reusable workflow", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    uses: some-org/other/.github/workflows/sh.yml@main\n")),
            ("self-hosted label with a hosted prefix", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    runs-on: ubuntu-gpu\n")),
            ("merge key", format!("on: [pull_request]\njobs:\n  base: &b\n    runs-on: {f}\n  evil:\n    <<: *b\n    runs-on: light\n")),
            ("job without runs-on", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    steps: []\n")),
            ("case variant of runs-on", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    Runs-On: light\n")),
            ("case variant of include", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n        Include: [{{os: light}}]\n    runs-on: ${{{{ matrix.os }}}}\n")),
            ("case variant of on", format!("On: [pull_request_target]\njobs:\n{ok}")),
            ("merge key in an include entry", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n        include:\n          - <<: {{os: light}}\n    runs-on: ${{{{ matrix.os }}}}\n")),
            ("merge key in strategy", format!("on: [pull_request]\njobs:\n{ok}  evil:\n    strategy: {{<<: {{matrix: {{os: [light]}}}}, matrix: {{os: [ubuntu-latest]}}}}\n    runs-on: ${{{{ matrix.os }}}}\n")),
            ("boolean top-level key", format!("true: [pull_request_target]\non: [push]\njobs:\n{ok}")),
            ("duplicate runs-on", "on: [pull_request]\njobs:\n  evil:\n    runs-on: ubuntu-24.04\n    runs-on: light\n".to_string()),
        ];
        for (what, t) in &cases {
            assert!(!check("t.yml", t).bad.is_empty(), "{what} passed:\n{t}");
        }
        for (what, on) in [
            ("two-line flow list", "on: [push,\n  pull_request]"),
            ("indent-0 list", "on:\n- push\n- pull_request"),
        ] {
            let t = format!("{on}\njobs:\n  a:\n    runs-on: [self-hosted, light]\n");
            assert!(
                !check_workflow("x.yml", &t, &cfg(), true).bad.is_empty(),
                "exempt {what} held"
            );
        }
    }

    // rivet: verifies REQ-011
    #[test]
    fn an_alias_bomb_is_a_violation_not_a_crash() {
        let mut t = String::from("on: [push]\na0: &a0 [x, x, x, x, x, x, x, x, x]\n");
        for i in 1..10 {
            let p = i - 1;
            t.push_str(&format!(
                "a{i}: &a{i} [*a{p}, *a{p}, *a{p}, *a{p}, *a{p}, *a{p}, *a{p}, *a{p}, *a{p}]\n"
            ));
        }
        t.push_str(&format!("jobs:\n  a:\n    runs-on: {}\n", good("light")));
        let r = check("t.yml", &t);
        assert_eq!(r.bad.len(), 1, "{r:?}");
        assert!(r.bad[0].reason.contains("expands to more than"), "{r:?}");
        // One long scalar aliased many times.
        let mut t = format!("on: [push]\ns: &s {}\nl: [", "x".repeat(100_000));
        t.push_str(&vec!["*s"; 100].join(", "));
        t.push_str(&format!("]\njobs:\n  a:\n    runs-on: {}\n", good("light")));
        let r = check("t.yml", &t);
        assert!(
            r.bad.len() == 1 && r.bad[0].reason.contains("expands to more than"),
            "{r:?}"
        );
        let big = format!("on: [push]\n#{}\n", "x".repeat(MAX_BYTES));
        assert!(check("t.yml", &big).bad[0].reason.contains("larger than"));
    }

    // rivet: verifies REQ-013
    #[test]
    fn review_false_positives_are_accepted() {
        let t = "on:\n  push:\n    branches: [main]\n  \"schedule\":\n    - cron: '0 3 * * *'\njobs:\n  a:\n    runs-on: [self-hosted, light]\n";
        assert_eq!(
            check_workflow("n.yml", t, &cfg(), true),
            Report {
                seen: 1,
                trusted: 0,
                bad: vec![]
            }
        );
        let t = format!(
            "on: [pull_request]\njobs:\n  a:\n    strategy:\n      matrix:\n        include:\n          - runner:\n              - self-hosted\n              - light\n    runs-on: {}\n    steps:\n      - run: !!str |\n          echo self-hosted\n",
            matrix_form()
        );
        assert!(
            check("t.yml", &t).bad.is_empty(),
            "{:?}",
            check("t.yml", &t)
        );
    }

    // sigil's equivalence corpus, shape s19: spacing inside the braces is the
    // same matrix reference. Values are still checked.
    // rivet: verifies REQ-011
    #[test]
    fn a_matrix_ref_with_odd_spacing_is_still_a_matrix_ref() {
        let job = |ro: &str, os: &str| {
            format!("on: [push]\njobs:\n  a:\n    strategy:\n      matrix:\n        os: [{os}]\n    runs-on: {ro}\n")
        };
        for ro in ["${{matrix.os   }}", "${{  matrix.os}}", "${{\tmatrix.os }}"] {
            assert!(
                check("t.yml", &job(ro, "ubuntu-latest")).bad.is_empty(),
                "{ro}"
            );
            assert_eq!(
                check("t.yml", &job(ro, "light")).bad.len(),
                1,
                "{ro} with a label"
            );
        }
        assert_eq!(plain_matrix_key("${{ matrix.os || 'x' }}"), None);
        assert_eq!(plain_matrix_key("${{ matrix. }}"), None);
    }

    // sigil's corpus, cases t00 and t01: a repo may accept several fallbacks.
    // rivet: verifies REQ-011
    #[test]
    fn fallback_may_be_a_list() {
        let c = Config::parse(
            "fallback = [\"ubuntu-24.04\", \"ubuntu-latest\"]\nlabels = [\"self-hosted\", \"light\"]\n",
        )
        .unwrap();
        assert_eq!(c.fallback, "ubuntu-24.04");
        let form = |fb: &str| {
            format!("${{{{ {GUARD} && fromJSON('[\"self-hosted\",\"light\"]') || '{fb}' }}}}")
        };
        for fb in ["ubuntu-24.04", "ubuntu-latest"] {
            let r = check_workflow("t.yml", &wf("on: [pull_request]", &form(fb)), &c, false);
            assert!(r.bad.is_empty(), "{fb}: {r:?}");
            let m = c
                .matrix_forms()
                .into_iter()
                .map(|(m, _)| m)
                .find(|m| m.ends_with(&format!("'{fb}' }}}}")))
                .unwrap();
            let t = format!("on: [pull_request]\njobs:\n  a:\n    strategy:\n      matrix:\n        include:\n          - runner: [self-hosted, light]\n    runs-on: {m}\n");
            assert!(
                check_workflow("t.yml", &t, &c, false).bad.is_empty(),
                "matrix {fb}"
            );
        }
        // A fallback outside the list is still rejected.
        let r = check_workflow(
            "t.yml",
            &wf("on: [pull_request]", &form("ubuntu-22.04")),
            &c,
            false,
        );
        assert_eq!(r.bad.len(), 1, "{r:?}");
        assert!(Config::parse("fallback = []").is_err());
        assert!(Config::parse("fallback = [\"ubuntu-24.04\", \"light\"]").is_err());
    }

    // rivet: verifies REQ-012
    #[test]
    fn hosted_image_names_are_exact() {
        for h in [
            "ubuntu-latest",
            "ubuntu-24.04",
            "ubuntu-24.04-arm",
            "ubuntu-slim",
            "macos-15",
            "macos-15-intel",
            "macos-14-large",
            "windows-2022",
            "windows-11-arm",
            "windows-latest",
        ] {
            assert!(is_hosted(h), "{h}");
        }
        for h in [
            "ubuntu-gpu",
            "ubuntu-24",
            "macos-15.1",
            "windows-x",
            "ubuntu-24.04-gpu",
            "ubuntu-",
            "light",
        ] {
            assert!(!is_hosted(h), "{h}");
        }
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn tempdir_with(name: &str, text: &str) -> TempDir {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!(
            "plant-guard-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(d.join(".github/workflows")).unwrap();
        fs::write(d.join(".github/workflows").join(name), text).unwrap();
        TempDir(d)
    }

    // plant#33: jig callers call one SHA-pinned reusable workflow.
    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    fn jig_cfg() -> Config {
        Config::parse("trusted_workflows = [\"pulseengine/jig/.github/workflows/*.yml\"]").unwrap()
    }
    fn caller(on: &str, uses: &str) -> String {
        format!("{on}\njobs:\n  baseline:\n    uses: {uses}\n    secrets: inherit\n")
    }

    // rivet: verifies REQ-032
    #[test]
    fn a_trusted_sha_pinned_call_passes_and_counts() {
        let t = caller(
            "on: [pull_request]",
            &format!("pulseengine/jig/.github/workflows/baseline.yml@{SHA}"),
        );
        let r = check_workflow("ci.yml", &t, &jig_cfg(), false);
        assert_eq!((r.seen, r.trusted, r.bad.len()), (0, 1, 0), "{r:?}");
        // A tree whose only line is a trusted call compared something.
        let dir = tempdir_with("ci.yml", &t);
        let run_ = run(dir.path(), &jig_cfg()).unwrap();
        assert_eq!(run_.exit_code(), 0);
        assert!(
            text(&run_).contains("1 trusted workflow call(s)"),
            "{}",
            text(&run_)
        );
    }

    // rivet: verifies REQ-032
    #[test]
    fn a_remote_call_fails_unless_listed_and_pinned_by_sha() {
        let bad = |uses: String, c: &Config| {
            let r = check_workflow("ci.yml", &caller("on: [pull_request]", &uses), c, false);
            assert_eq!((r.trusted, r.bad.len()), (0, 1), "{uses}: {r:?}");
            r.bad[0].reason.clone()
        };
        let jig = "pulseengine/jig/.github/workflows/baseline.yml";
        // Not listed: no config, another repo, a look-alike repo, a subdirectory.
        assert!(bad(format!("{jig}@{SHA}"), &cfg())
            .contains("not in plant-guard.toml trusted_workflows"));
        for p in [
            "pulseengine/other/.github/workflows/baseline.yml",
            "pulseengine/jig-evil/.github/workflows/baseline.yml",
            "pulseengine/jig/.github/workflows/sub/baseline.yml",
            "pulseengine/jig/.github/workflows/.yml",
            "pulseengine/jig/.github/workflows/baseline.yaml",
        ] {
            assert!(
                bad(format!("{p}@{SHA}"), &jig_cfg()).contains("not in"),
                "{p}"
            );
        }
        // Listed, but not pinned by a full lowercase SHA.
        for pin in [
            "main",
            "v1",
            &SHA[..39],
            &SHA.to_uppercase(),
            &format!("{SHA}0"),
        ] {
            assert!(
                bad(format!("{jig}@{pin}"), &jig_cfg()).contains("40-hex commit SHA"),
                "{pin}"
            );
        }
        assert!(bad(jig.to_string(), &jig_cfg()).contains("no @ref"));
        // A trusted call with its own runs-on is still not visible here.
        let t = format!(
            "on: [pull_request]\njobs:\n  b:\n    runs-on: ubuntu-24.04\n    uses: {jig}@{SHA}\n"
        );
        assert_eq!(check_workflow("ci.yml", &t, &jig_cfg(), false).bad.len(), 1);
    }

    // rivet: verifies REQ-032
    #[test]
    fn a_trusted_call_under_an_untrusted_trigger_fails() {
        let t = caller(
            "on: [pull_request_target]",
            &format!("pulseengine/jig/.github/workflows/baseline.yml@{SHA}"),
        );
        let r = check_workflow("ci.yml", &t, &jig_cfg(), false);
        assert_eq!(r.bad.len(), 1, "{r:?}");
        assert!(r.bad[0].reason.contains(
            "reusable workflow calls under trigger(s) outside the allowlist: pull_request_target"
        ));
    }

    // rivet: verifies REQ-032
    #[test]
    fn trusted_workflows_entries_are_validated() {
        for e in [
            "pulseengine/jig/.github/workflows/baseline.yml@main",
            "pulseengine/*/.github/workflows/baseline.yml",
            "pulseengine/jig/.github/workflows/*",
            "pulseengine/jig/.github/workflows/b*.yml",
            "pulseengine/jig/workflows/baseline.yml",
            "../jig/.github/workflows/baseline.yml",
            "pulseengine/jig/.github/workflows/sub/x.yml",
            "",
        ] {
            let c = format!("trusted_workflows = [{e:?}]");
            assert!(Config::parse(&c).is_err(), "{e:?} accepted");
        }
        let c = Config::parse(
            "trusted_workflows = [\"pulseengine/jig/.github/workflows/baseline.yml\"]",
        )
        .unwrap();
        assert!(c
            .check_remote_call(&format!(
                "pulseengine/jig/.github/workflows/baseline.yml@{SHA}"
            ))
            .is_ok());
        assert!(c
            .check_remote_call(&format!(
                "pulseengine/jig/.github/workflows/other.yml@{SHA}"
            ))
            .is_err());
    }

    // rivet: verifies REQ-032
    #[test]
    fn a_called_workflow_may_select_self_hosted_with_the_form() {
        let r = check("baseline.yml", &wf("on:\n  workflow_call:", &good("light")));
        assert_eq!((r.seen, r.bad.len()), (1, 0), "{r:?}");
        // workflow_call does not loosen the form, and is not exemptable.
        let r = check(
            "baseline.yml",
            &wf("on: [workflow_call]", "[self-hosted, light]"),
        );
        assert_eq!(r.bad.len(), 1, "{r:?}");
        let r = check_workflow(
            "baseline.yml",
            &wf("on: [workflow_call]", "[self-hosted, light]"),
            &cfg(),
            true,
        );
        assert!(r.bad.iter().any(|b| b.reason.contains("exempt")), "{r:?}");
    }

    // rivet: verifies REQ-032
    #[test]
    fn a_local_call_under_an_untrusted_trigger_fails() {
        // The callee would pass on its own (workflow_call, the fail-closed
        // form), but under pull_request_target the form selects self-hosted.
        let t =
            "on: [pull_request_target]\njobs:\n  c:\n    uses: ./.github/workflows/baseline.yml\n";
        let r = check("ci.yml", t);
        assert_eq!(r.bad.len(), 1, "{r:?}");
        assert!(r.bad[0].reason.contains(
            "reusable workflow calls under trigger(s) outside the allowlist: pull_request_target"
        ));
        let t = "on: [pull_request]\njobs:\n  c:\n    uses: ./.github/workflows/baseline.yml\n";
        assert!(check("ci.yml", t).bad.is_empty());
    }
}
