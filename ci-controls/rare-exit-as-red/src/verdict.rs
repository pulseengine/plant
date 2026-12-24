//! The verdict rules of docs/DESIGN.md, as pure functions.
//!
//! Kept in one small file on purpose: plant's own ci-controls.toml plants
//! broken copies of this file and expects the self-tests to go red.

use std::collections::BTreeSet;

use regex::Regex;

/// How one run of a control's command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Exited(i32),
    Signaled(i32),
    TimedOut,
    NotStarted(String),
}

/// What the plant directory holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlantState {
    Missing,
    Empty,
    Ready,
}

/// A plant must exist and change something.
pub fn check_plant(state: &PlantState, plant: &str) -> Result<(), String> {
    match state {
        PlantState::Missing => Err(format!(
            "plant dir {plant} is missing, so nothing was planted"
        )),
        PlantState::Empty => Err(format!(
            "plant dir {plant} holds no files and no deletes, so it plants nothing"
        )),
        PlantState::Ready => Ok(()),
    }
}

/// The unplanted run must be green, or the planted red proves nothing.
pub fn judge_baseline(outcome: &Outcome, timeout: f64) -> Result<(), String> {
    match outcome {
        Outcome::Exited(0) => Ok(()),
        Outcome::Exited(c @ (126 | 127)) => {
            Err(format!("baseline command could not start (exit {c})"))
        }
        Outcome::Exited(c) => Err(format!(
            "baseline is red (exit {c}) before anything is planted"
        )),
        Outcome::Signaled(s) => Err(format!(
            "baseline is red (killed by signal {s}) before anything is planted"
        )),
        Outcome::TimedOut => Err(format!("baseline timed out after {timeout}s")),
        Outcome::NotStarted(e) => Err(format!("baseline command could not start: {e}")),
    }
}

/// What programs print when a program could not start, was killed below the
/// shell, or the machine ran out of something. The check then went red without
/// judging the input, and a test runner still prints the test's name and FAILED.
/// Compared without regard to case: Go and Node print the system's texts in
/// lower case. Texts here are in lower case.
const COULD_NOT_RUN: &[&str] = &[
    "resource temporarily unavailable",
    " eagain", // Node: "spawn x EAGAIN"
    "cannot allocate memory",
    "too many open files",
    "no space left on device",
    "text file busy",
    "(never executed)",
    "exec format error",
    "bad cpu type in executable",
    "error while loading shared libraries",
    "library not loaded",
    // cargo, Go, Python's subprocess, make and the shells, each for KILL and TERM.
    "signal: 9, sigkill",
    "signal: 15, sigterm",
    "signal: killed",
    "signal: terminated",
    "signals.sigkill",
    "signals.sigterm",
    "error 137",
    "error 143",
    "killed: 9",
    "terminated: 15",
];

/// The first output line that says a program could not run. Not counted: a text
/// the green baseline prints too (noise), and a text the expected output is
/// about: one of its matches, blanks at its ends aside, begins or ends on a line
/// with that text. A match that only runs across such a line does not count.
fn could_not_run<'a>(regex: Option<&Regex>, output: &'a str, baseline: &str) -> Option<&'a str> {
    // ASCII case only, so that byte positions stay those of `output`.
    let (lower, baseline) = (output.to_ascii_lowercase(), baseline.to_ascii_lowercase());
    // A line break belongs to the line it ends.
    let starts: Vec<usize> = std::iter::once(0)
        .chain(output.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let line_at = |at: usize| starts.partition_point(|s| *s <= at) - 1;
    // Each line once: a long line can hold thousands of matches.
    let expected: BTreeSet<usize> = regex
        .iter()
        .flat_map(|re| re.find_iter(output))
        .flat_map(|m| {
            let begin = m.start() + (m.len() - m.as_str().trim_start().len());
            let end = m.start() + m.as_str().trim_end().len();
            if end <= m.start() {
                [line_at(m.start()); 2]
            } else {
                [line_at(begin), line_at(end - 1)]
            }
        })
        .collect();
    COULD_NOT_RUN
        .iter()
        .filter(|t| !holds(&baseline, t))
        .filter_map(|t| {
            let on: BTreeSet<usize> = places(&lower, t).map(line_at).collect();
            on.is_disjoint(&expected).then(|| on.first().copied())?
        })
        .min()
        .and_then(|n| output[starts[n]..].lines().next())
}

/// Where `text` stands in `output`; "error 137" does not stand in "error 1370".
fn places<'a>(output: &'a str, text: &'a str) -> impl Iterator<Item = usize> + 'a {
    let number = text.ends_with(|c: char| c.is_ascii_digit());
    output.match_indices(text).map(|(i, _)| i).filter(move |i| {
        !(number && output[i + text.len()..].starts_with(|c: char| c.is_ascii_digit()))
    })
}

fn holds(output: &str, text: &str) -> bool {
    places(output, text).next().is_some()
}

/// The planted run must be a real rejection: a non-zero exit, not a hang,
/// not a kill by a signal (an OOM or runner kill is not the check judging the
/// input), also when a shell reports it as 128 + signal, not a command or a
/// program below it that could not start, and matching the regex when one is
/// given. Exit codes that rarely are a judgement, a crash (134 abort, 139
/// segfault) among them, count only with the regex.
/// `baseline` is the output of the green baseline run, empty when it was skipped.
pub fn judge_planted(
    outcome: &Outcome,
    timeout: f64,
    regex: Option<&Regex>,
    output: &str,
    baseline: &str,
) -> Result<String, String> {
    let red = match outcome {
        Outcome::TimedOut => {
            return Err(format!(
                "planted run timed out after {timeout}s (a hang is not a red)"
            ))
        }
        Outcome::NotStarted(e) => {
            return Err(format!("command could not start ({e}), which is not a red"))
        }
        Outcome::Exited(c @ (126 | 127)) => {
            return Err(format!(
                "command could not start (exit {c}), which is not a red"
            ))
        }
        Outcome::Exited(0) => {
            return Err(
                "FAIL-OPEN: planted run exited 0, the check did not notice the plant".into(),
            )
        }
        Outcome::Signaled(s) => {
            return Err(format!(
                "planted run was killed by signal {s}, which is not a red"
            ))
        }
        // 128 + HUP, INT, KILL, ALRM, TERM, XCPU: signals that come from outside.
        Outcome::Exited(c @ (129 | 130 | 137 | 142 | 143 | 152)) => {
            return Err(format!(
                "planted run exited {c}, a shell's code for a command killed by signal {}, \
                 which is not a red",
                c - 128
            ))
        }
        Outcome::Exited(c) => format!("exited {c}"),
    };
    if let Some(line) = could_not_run(regex, output, baseline) {
        return Err(format!(
            "planted run {red}, but a program could not run, which is not a red \
             (if the check is meant to print this, let a match of \
             stderr_or_stdout_matches begin or end on this line): {}",
            line.trim()
        ));
    }
    if let (Outcome::Exited(c @ (124 | 125 | 128..)), None) = (&Outcome::TimedOut, regex) {
        return Err(format!(
            "planted run exited {c}, which mostly means that the check did not judge \
             (timeout, git, ssh and crashes end that way); it counts only when \
             stderr_or_stdout_matches says what the check prints"
        ));
    }
    match regex {
        Some(re) if !re.is_match(output) => Err(format!(
            "planted run {red} but the output does not match /{re}/, \
             so it went red for some other reason"
        )),
        Some(_) => Ok(format!("planted run {red}, output matched")),
        None => Ok(format!("planted run {red}")),
    }
}

/// Exit 0 only when at least one control ran and every control passed.
pub fn overall(passed: usize, failed: usize) -> u8 {
    if passed + failed == 0 || failed > 0 {
        1
    } else {
        0
    }
}
