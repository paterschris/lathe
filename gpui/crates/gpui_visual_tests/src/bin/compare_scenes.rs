//! Compares render sets from several platforms with a baseline, for the daily `Visual` workflow.
//!
//! ```text
//! cargo run -p gpui_visual_tests --release --bin compare_scenes -- --baseline DIR --current DIR --out DIR
//! ```
//!
//! `--baseline` and `--current` each hold one directory per platform, as `render_scenes` wrote
//! it. The comparison writes `report.json`, `report.md` and the images behind every failure to
//! `--out`. It exits with 1 when something fails and with 2 when it can't compare.

use std::{fs, path::PathBuf, process::ExitCode};

use anyhow::{Context as _, Result, bail};
use gpui_visual_tests::compare::{Thresholds, compare_render_sets};

fn main() -> ExitCode {
    match run() {
        Ok(Outcome::Passed) => ExitCode::SUCCESS,
        Ok(Outcome::Failed) => ExitCode::from(1),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(2)
        }
    }
}

enum Outcome {
    Passed,
    Failed,
}

/// The directories to compare, parsed from the command line.
struct Options {
    baseline: PathBuf,
    current: PathBuf,
    out: PathBuf,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut baseline = None;
        let mut current = None;
        let mut out = None;
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .map(PathBuf::from)
                    .with_context(|| format!("{arg} needs a value"))
            };
            match arg.as_str() {
                "--baseline" => baseline = Some(value()?),
                "--current" => current = Some(value()?),
                "--out" => out = Some(value()?),
                _ => bail!("unknown argument {arg}"),
            }
        }
        Ok(Self {
            baseline: baseline.context("--baseline is required")?,
            current: current.context("--current is required")?,
            out: out.context("--out is required")?,
        })
    }
}

fn run() -> Result<Outcome> {
    let Options {
        baseline,
        current,
        out,
    } = Options::parse(std::env::args().skip(1))?;
    if !current.is_dir() {
        bail!("{} is not a directory", current.display());
    }
    fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;

    let report = compare_render_sets(&baseline, &current, &out, Thresholds::default())?;

    let json_path = out.join("report.json");
    fs::write(&json_path, serde_json::to_string_pretty(&report)?)
        .with_context(|| format!("writing {}", json_path.display()))?;
    let markdown_path = out.join("report.md");
    fs::write(&markdown_path, report.to_markdown(&footer()))
        .with_context(|| format!("writing {}", markdown_path.display()))?;
    print!("{}", report.to_markdown(""));

    Ok(if report.failed() {
        Outcome::Failed
    } else {
        Outcome::Passed
    })
}

/// Where to find the images, and how to make this run's images the baseline, when running in
/// GitHub Actions.
fn footer() -> String {
    let (Ok(server), Ok(repository), Ok(run)) = (
        std::env::var("GITHUB_SERVER_URL"),
        std::env::var("GITHUB_REPOSITORY"),
        std::env::var("GITHUB_RUN_ID"),
    ) else {
        return String::new();
    };
    format!(
        "The `visual-report` artifact of [this run]({server}/{repository}/actions/runs/{run}) \
         holds the comparison failures. For invariant failures, see `visual-invariants-<os>`. \
         To make this run's images the baseline, run \
         the Visual workflow with `promote_run` set to `{run}`."
    )
}
