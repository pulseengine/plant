//! plant: prove your CI checks can fail.
//!
//! Work in progress. See docs/DESIGN.md for the target behaviour.

mod census;
#[cfg(not(target_os = "wasi"))]
mod control;
mod docs;
mod guard;
#[cfg_attr(target_os = "wasi", allow(dead_code))]
mod manifest;
mod northstar;
#[cfg(not(target_os = "wasi"))]
mod queue_trust;
mod relax;
#[cfg(not(target_os = "wasi"))]
mod report;
#[cfg(not(target_os = "wasi"))]
mod runner;
#[cfg(not(target_os = "wasi"))]
mod scratch;
#[cfg(not(target_os = "wasi"))]
mod verdict;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "plant",
    bin_name = "plant",
    version,
    about = "Prove your CI checks can fail: run each one against a planted bad input",
    args_conflicts_with_subcommands = true,
    after_help = docs::EXIT_CODES
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,

    /// The manifest to run
    #[arg(default_value = "ci-controls.toml")]
    manifest: PathBuf,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Text)]
    format: Format,

    /// Run only the control with this id (repeatable)
    #[arg(long, value_name = "ID")]
    only: Vec<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show embedded documentation; without a topic, list the topics
    Docs { topic: Option<String> },
    /// Write the North Star indicator input (north-star-input.<Ox>.json) from a facts file
    NorthStar {
        /// The facts file, e.g. north-star/O3.toml
        input: PathBuf,
        /// The release version the input belongs to, e.g. v0.4.0
        #[arg(long)]
        version: String,
        /// RFC 3339 timestamp to record (default: now, UTC)
        #[arg(long)]
        generated_at: Option<String>,
    },
    /// Count the required checks a planted input turned red, per repository
    Census {
        /// Directory holding one OWNER/REPO directory per repository
        dir: PathBuf,
        /// The layer month the reports must be from, e.g. 2026-11
        #[arg(long)]
        month: String,
        /// Output format
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Report whether every merge queue entry is from this repository (merge_group runs)
    #[cfg(not(target_os = "wasi"))]
    QueueTrust,
    /// Fail a diff that relaxes a gate unless the PR body names an owner decision id
    Relax {
        /// Unified diff to check, `-` for stdin (default: git diff BASE...HEAD)
        #[arg(long, value_name = "FILE")]
        diff: Option<PathBuf>,
        /// Base ref for the default diff
        #[arg(long, default_value = "origin/main")]
        base: String,
        /// File holding the PR body (default: the PLANT_PR_BODY variable)
        #[arg(long, value_name = "FILE")]
        body_file: Option<PathBuf>,
        /// Rules file (default: plant-relax.yaml when present)
        #[arg(long, value_name = "FILE")]
        rules: Option<PathBuf>,
        /// Output format
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Check that no workflow can route a fork pull request to a self-hosted runner
    Guard {
        /// Repository root holding .github/workflows
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Config file (default: DIR/plant-guard.toml when present)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Output format
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Text,
    Json,
}

fn main() -> ExitCode {
    let code = plant_main();
    #[cfg(target_os = "wasi")]
    wasi_exit(code);
    code
}

/// On wasm32-wasip2, returning a nonzero ExitCode from main reaches the host
/// as 1, so a "could not run" (2) would read as "a control failed" (1).
/// std::process::exit keeps the code with Rust 1.100 (it does not with
/// 1.99.1; measured with wasmtime 50.0.2, with and without
/// `-S cli-exit-with-code=y`). CI builds with 1.100.0 and asserts 0/1/2.
#[cfg(target_os = "wasi")]
fn wasi_exit(code: ExitCode) {
    if code != ExitCode::SUCCESS {
        std::process::exit(if code == ExitCode::from(1) { 1 } else { 2 });
    }
}

fn plant_main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(if e.use_stderr() { 2 } else { 0 });
        }
    };
    if let Some(Cmd::NorthStar {
        input,
        version,
        generated_at,
    }) = &cli.command
    {
        return match northstar::run(input, version, generated_at.as_deref()) {
            Ok(json) => {
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("plant north-star: {e}");
                ExitCode::from(2)
            }
        };
    }
    if let Some(Cmd::Census { dir, month, format }) = &cli.command {
        return match census::run(dir, month) {
            Err(e) => {
                eprintln!("plant census: {e}");
                ExitCode::from(2)
            }
            Ok(c) if c.repos.is_empty() => {
                eprintln!("plant census: no repository found; nothing compared");
                ExitCode::from(1)
            }
            Ok(c) => {
                match format {
                    Format::Text => print!("{}", census::text(&c)),
                    Format::Json => print!("{}", census::json(&c)),
                }
                ExitCode::SUCCESS
            }
        };
    }
    #[cfg(not(target_os = "wasi"))]
    if let Some(Cmd::QueueTrust) = &cli.command {
        return ExitCode::from(queue_trust::run());
    }
    if let Some(Cmd::Relax {
        diff,
        base,
        body_file,
        rules,
        format,
    }) = &cli.command
    {
        return match relax_inputs(
            diff.as_deref(),
            base,
            body_file.as_deref(),
            rules.as_deref(),
        ) {
            Err(e) => {
                eprintln!("plant relax: {e}");
                ExitCode::from(2)
            }
            Ok((d, body, r, logs)) => {
                let report = relax::check(&d, &body, &r, &logs);
                match format {
                    Format::Text => println!("{}", relax::text(&report)),
                    Format::Json => println!("{}", relax::json(&report)),
                }
                ExitCode::from(report.exit_code())
            }
        };
    }
    if let Some(Cmd::Guard {
        dir,
        config,
        format,
    }) = &cli.command
    {
        let r = guard::load_config(dir, config.as_deref()).and_then(|c| guard::run(dir, &c));
        return match r {
            Err(e) => {
                eprintln!("plant guard: {e}");
                ExitCode::from(2)
            }
            Ok(r) => {
                match format {
                    Format::Text => println!("{}", guard::text(&r)),
                    Format::Json => println!("{}", guard::json(&r)),
                }
                ExitCode::from(r.exit_code())
            }
        };
    }
    if let Some(Cmd::Docs { topic }) = cli.command {
        return match topic {
            None => {
                print!("{}", docs::list());
                ExitCode::SUCCESS
            }
            Some(t) => match docs::topic(&t) {
                Some(text) => {
                    print!("{text}");
                    ExitCode::SUCCESS
                }
                None => {
                    eprintln!("plant: no docs topic {t:?}\n{}", docs::list());
                    ExitCode::from(2)
                }
            },
        };
    }
    run_controls(&cli)
}

fn relax_inputs(
    diff: Option<&std::path::Path>,
    base: &str,
    body_file: Option<&std::path::Path>,
    rules: Option<&std::path::Path>,
) -> Result<RelaxInputs, String> {
    use std::io::Read as _;
    let read = |p: &std::path::Path| {
        std::fs::read_to_string(p).map_err(|e| format!("cannot read {}: {e}", p.display()))
    };
    let d = match diff {
        Some(p) if p.as_os_str() == "-" => {
            let mut b = Vec::new();
            std::io::stdin()
                .read_to_end(&mut b)
                .map_err(|e| format!("cannot read the diff from stdin: {e}"))?;
            relax::diff_text(&b)
        }
        Some(p) => relax::diff_text(
            &std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?,
        ),
        #[cfg(not(target_os = "wasi"))]
        None => relax::git_diff(base)?,
        #[cfg(target_os = "wasi")]
        None => {
            let _ = base;
            return Err("this WASI build cannot run git; pass --diff".to_string());
        }
    };
    let body = match body_file {
        Some(p) => read(p)?,
        None => std::env::var("PLANT_PR_BODY").unwrap_or_default(),
    };
    let rules_text = match rules {
        Some(p) => read(p)?,
        None => {
            let p = std::path::Path::new(relax::RULES_FILE);
            if p.exists() {
                read(p)?
            } else {
                String::new()
            }
        }
    };
    let r = relax::Rules::parse(&rules_text).map_err(|e| format!("rules: {e}"))?;
    // Decision logs come from the base ref when plant runs git, so an entry
    // the PR adds does not count. With --diff they come from the working tree.
    let mut logs = Vec::new();
    for path in r.logs() {
        let content = if diff.is_some() {
            std::fs::read_to_string(&path).ok()
        } else {
            #[cfg(not(target_os = "wasi"))]
            {
                relax::git_show(base, &path)
            }
            #[cfg(target_os = "wasi")]
            {
                None
            }
        };
        if let Some(c) = content {
            logs.push((path, c));
        }
    }
    Ok((d, body, r, logs))
}

/// The diff, the PR body, the rules and each decision log as (path, content).
type RelaxInputs = (String, String, relax::Rules, Vec<(String, String)>);

/// Running controls spawns a shell and git, which a WASI component cannot do
/// on its own; the component build carries guard, relax (with --diff), census, docs
/// and north-star only (REQ-018).
#[cfg(target_os = "wasi")]
fn run_controls(_cli: &Cli) -> ExitCode {
    eprintln!(
        "plant: running controls needs a host shell and git; this WASI build runs only \
         guard, relax, census, docs and north-star"
    );
    ExitCode::from(2)
}

#[cfg(not(target_os = "wasi"))]
fn run_controls(cli: &Cli) -> ExitCode {
    runner::install_signal_handlers();
    match control::run_manifest(&cli.manifest, &cli.only) {
        Err(e) => {
            eprintln!("plant: {e}");
            ExitCode::from(2)
        }
        Ok(report) => {
            if report.tracked_changes {
                eprintln!(
                    "plant: note: tracked files have uncommitted changes; the scratch copy \
                     is HEAD, so those edits are not under test"
                );
            }
            for f in &report.bot_visible {
                eprintln!(
                    "plant: warning: {f} is named like a manifest or lockfile; dependency \
                     bots read it and may open a PR that weakens the plant: store it as \
                     {f}.planted"
                );
            }
            match cli.format {
                Format::Text => println!("{}", report::text(&report)),
                Format::Json => println!("{}", report::json(&report)),
            }
            ExitCode::from(report.exit_code())
        }
    }
}
