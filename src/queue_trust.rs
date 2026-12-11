//! `plant queue-trust`: may this merge_group run use self-hosted runners?
//!
//! Run by the `pulseengine/plant/queue-trust` action as the only step of a
//! workflow's `queue-trust` job; `plant guard` accepts the queue form of
//! runs-on only with that job. It writes `trusted=true` to $GITHUB_OUTPUT
//! only when all of these hold:
//!
//!   1. the event is merge_group;
//!   2. the branch's merge queue has an entry whose head commit is this run's
//!      `merge_group.head_sha`. When an entry ahead is removed, GitHub builds
//!      the entries behind it again, so a run for a group that held a removed
//!      pull request finds no entry with its head commit;
//!   3. no entry's pull request comes from another repository. All entries
//!      are checked, not only this run's: a group carries the entries ahead;
//!   4. every entry fits in the one page read (100).
//!
//! Anything else, an API error included, writes `trusted=false`, which sends
//! the queue form to the hosted fallback. A false verdict exits 0: it is a
//! runner choice, not a failure.

use std::fs;
use std::io::Write;
use std::process::Command;

use serde_json::{json, Value};

const PAGE: u64 = 100;
const QUERY: &str = "query($owner: String!, $name: String!, $branch: String!) { repository(owner: $owner, name: $name) { mergeQueue(branch: $branch) { entries(first: 100) { totalCount nodes { headCommit { oid } pullRequest { number isCrossRepository } } } } } }";

#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub trusted: bool,
    pub reason: String,
}

fn no(reason: impl Into<String>) -> Verdict {
    Verdict {
        trusted: false,
        reason: reason.into(),
    }
}

/// The verdict for a merge_group run with head commit `head_sha`, from the
/// GraphQL response for its branch's merge queue.
pub fn verdict(head_sha: &str, resp: &Value) -> Verdict {
    if resp.get("errors").is_some() {
        return no("the merge queue query returned errors");
    }
    let queue = &resp["data"]["repository"]["mergeQueue"];
    if queue.is_null() {
        return no("the branch has no merge queue, or it cannot be read");
    }
    let entries = &queue["entries"];
    let (Some(total), Some(nodes)) = (entries["totalCount"].as_u64(), entries["nodes"].as_array())
    else {
        return no("the merge queue response has no entries list");
    };
    if total > PAGE || total != nodes.len() as u64 {
        return no(format!(
            "the merge queue holds {total} entries, more than the {} read",
            nodes.len()
        ));
    }
    if !nodes
        .iter()
        .any(|n| n["headCommit"]["oid"].as_str() == Some(head_sha))
    {
        return no(format!(
            "no merge queue entry has head commit {head_sha}; the group was rebuilt or left the queue"
        ));
    }
    let foreign: Vec<String> = nodes
        .iter()
        .filter(|n| n["pullRequest"]["isCrossRepository"].as_bool() != Some(false))
        .map(|n| match n["pullRequest"]["number"].as_u64() {
            Some(k) => format!("#{k}"),
            None => "an entry without a readable pull request".into(),
        })
        .collect();
    if !foreign.is_empty() {
        return no(format!(
            "merge queue entries from another repository: {}",
            foreign.join(", ")
        ));
    }
    Verdict {
        trusted: true,
        reason: format!("all {total} merge queue entries come from this repository"),
    }
}

/// Reads the run's context from the environment GitHub Actions sets, asks
/// the GraphQL API, and decides. Never errors: a failure is a false verdict.
fn decide() -> Verdict {
    let event_name = std::env::var("GITHUB_EVENT_NAME").unwrap_or_default();
    if event_name != "merge_group" {
        return no(format!("event {event_name:?} is not merge_group"));
    }
    let event: Value = match std::env::var("GITHUB_EVENT_PATH")
        .ok()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
    {
        Some(v) => v,
        None => return no("cannot read the event payload ($GITHUB_EVENT_PATH)"),
    };
    let head_sha = event["merge_group"]["head_sha"].as_str().unwrap_or("");
    let branch = event["merge_group"]["base_ref"]
        .as_str()
        .and_then(|r| r.strip_prefix("refs/heads/"))
        .unwrap_or("");
    let repo = std::env::var("GITHUB_REPOSITORY").unwrap_or_default();
    let Some((owner, name)) = repo.split_once('/') else {
        return no("$GITHUB_REPOSITORY is not owner/name");
    };
    if head_sha.is_empty() || branch.is_empty() {
        return no("the event payload has no merge_group head_sha or base_ref");
    }
    let token = match std::env::var("GITHUB_TOKEN") {
        Ok(t) if !t.is_empty() => t,
        _ => return no("$GITHUB_TOKEN is not set"),
    };
    let url = std::env::var("GITHUB_GRAPHQL_URL")
        .unwrap_or_else(|_| "https://api.github.com/graphql".into());
    match query(&url, &token, owner, name, branch) {
        Ok(resp) => verdict(head_sha, &resp),
        Err(e) => no(format!("the merge queue query failed: {e}")),
    }
}

/// POSTs the query with curl. The token goes in a 0600 header file, never on
/// the command line.
fn query(url: &str, token: &str, owner: &str, name: &str, branch: &str) -> Result<Value, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = std::env::temp_dir().join(format!("plant-queue-trust-{}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let headers = dir.join("headers");
    let body = dir.join("body.json");
    let result = (|| {
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&headers)
            .and_then(|mut f| {
                writeln!(f, "Authorization: Bearer {token}")?;
                writeln!(f, "Content-Type: application/json")?;
                writeln!(f, "User-Agent: plant-queue-trust")
            })
            .map_err(|e| e.to_string())?;
        let q =
            json!({"query": QUERY, "variables": {"owner": owner, "name": name, "branch": branch}});
        fs::write(&body, q.to_string()).map_err(|e| e.to_string())?;
        let out = Command::new("curl")
            .args(["-fsS", "--retry", "2", "--max-time", "30", "-X", "POST"])
            .arg("-H")
            .arg(format!("@{}", headers.display()))
            .arg("--data-binary")
            .arg(format!("@{}", body.display()))
            .arg(url)
            .output()
            .map_err(|e| format!("cannot run curl: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        serde_json::from_slice(&out.stdout).map_err(|e| format!("response is not JSON: {e}"))
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

/// Decides, prints the verdict and appends `trusted=` to $GITHUB_OUTPUT.
/// Exit 0 with a verdict written; 2 when $GITHUB_OUTPUT is set but cannot
/// be written.
pub fn run() -> u8 {
    let v = decide();
    println!("queue-trust: trusted={} ({})", v.trusted, v.reason);
    if let Ok(path) = std::env::var("GITHUB_OUTPUT") {
        let w = fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| writeln!(f, "trusted={}", v.trusted));
        if let Err(e) = w {
            eprintln!("plant queue-trust: cannot write $GITHUB_OUTPUT: {e}");
            return 2;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "f1e27debe12a81b67353eb285c31f3c5306e5f72";

    fn resp(entries: &[(&str, u64, Value)]) -> Value {
        let nodes: Vec<Value> = entries
            .iter()
            .map(|(oid, n, cross)| {
                json!({"headCommit": {"oid": oid}, "pullRequest": {"number": n, "isCrossRepository": cross}})
            })
            .collect();
        json!({"data": {"repository": {"mergeQueue": {"entries": {"totalCount": nodes.len(), "nodes": nodes}}}}})
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-036
    #[test]
    fn same_repo_queue_with_this_head_is_trusted() {
        let r = resp(&[("aaaa", 1, json!(false)), (HEAD, 2, json!(false))]);
        assert!(verdict(HEAD, &r).trusted);
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-036
    #[test]
    fn a_fork_entry_anywhere_in_the_queue_is_not_trusted() {
        // ahead of this run's entry: its code is in this group
        let r = resp(&[("aaaa", 7, json!(true)), (HEAD, 8, json!(false))]);
        let v = verdict(HEAD, &r);
        assert!(!v.trusted && v.reason.contains("#7"), "{v:?}");
        // behind it as well: checked all the same
        let r = resp(&[(HEAD, 8, json!(false)), ("bbbb", 9, json!(true))]);
        assert!(!verdict(HEAD, &r).trusted);
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-036
    #[test]
    fn a_run_whose_head_left_the_queue_is_not_trusted() {
        let r = resp(&[("cccc", 2, json!(false))]);
        let v = verdict(HEAD, &r);
        assert!(!v.trusted && v.reason.contains("rebuilt"), "{v:?}");
    }

    // rivet: verifies REQ-011
    // rivet: verifies REQ-036
    #[test]
    fn unreadable_or_partial_answers_are_not_trusted() {
        assert!(!verdict(HEAD, &json!({"errors": [{"message": "x"}]})).trusted);
        assert!(!verdict(HEAD, &json!({"data": {"repository": {"mergeQueue": null}}})).trusted);
        let missing = resp(&[(HEAD, 2, json!(null))]);
        assert!(!verdict(HEAD, &missing).trusted);
        let mut partial = resp(&[(HEAD, 2, json!(false))]);
        partial["data"]["repository"]["mergeQueue"]["entries"]["totalCount"] = json!(101);
        assert!(!verdict(HEAD, &partial).trusted);
    }
}
