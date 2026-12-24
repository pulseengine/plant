//! The verdict rules of docs/DESIGN.md, as pure functions.
//!
//! Kept in one small file on purpose: plant's own ci-controls.toml plants
//! broken copies of this file and expects the self-tests to go red.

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
const COULD_NOT_RUN: &[&str] = &[
    "Resource temporarily unavailable",
    "Cannot allocate memory",
    "Too many open files",
    "No space left on device",
    "Text file busy",
    "(never executed)",
    "Exec format error",
    "Bad CPU type in executable",
    "error while loading shared libraries",
    "Library not loaded",
    "signal: 9, SIGKILL",
    "signal: 15, SIGTERM",
];

/// The first output line that says a program could not run. Not counted: a text
/// the green baseline prints too (noise), and a line the expected output matches.
fn could_not_run<'a>(regex: Option<&Regex>, output: &'a str, baseline: &str) -> Option<&'a str> {
    let new: Vec<&str> = COULD_NOT_RUN
        .iter()
        .filter(|t| !baseline.contains(**t))
        .copied()
        .collect();
    output
        .lines()
        .find(|l| new.iter().any(|t| l.contains(t)) && !regex.is_some_and(|re| re.is_match(l)))
}

/// The planted run must be a real rejection: a non-zero exit, not a hang,
/// not a kill by a signal (an OOM or runner kill is not the check judging the
/// input), also when a shell reports it as 128 + signal, not a command or a
/// program below it that could not start, and matching the regex when one is
/// given. Exit codes that rarely are a judgement count only with the regex.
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
        Outcome::Exited(c @ 129..=192) => {
            return Err(format!(
                "planted run exited {c}: its command was killed by signal {}, which is not a red",
                c - 128
            ))
        }
        Outcome::Exited(c) => format!("exited {c}"),
    };
    if let Some(line) = could_not_run(regex, output, baseline) {
        return Err(format!(
            "planted run {red}, but a program could not run, which is not a red: {}",
            line.trim()
        ));
    }
    if let (Outcome::Exited(c @ (124 | 125 | 128 | 193..)), None) = (&Outcome::TimedOut, regex) {
        return Err(format!(
            "planted run exited {c}, which mostly means that the check did not judge \
             (timeout, git and ssh use such codes); it counts only when \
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
