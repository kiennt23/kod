use anyhow::Result;
use clap::{Parser, Subcommand};
use std::{io::Write, path::PathBuf, process::ExitCode};

#[derive(Parser)]
#[command(version, about = "Validate and compare a repo's docs/domain model")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Checks a domain directory (a repo's docs/domain). Exits non-zero on the first fault.
    Validate { dir: PathBuf },
    /// Compares two domain directories entry by entry and prints the report as JSON. Exits 3
    /// when the new version makes a refused change (a published event broken in place), 2 when
    /// it is breaking, 0 when it is compatible.
    Diff { old: PathBuf, new: PathBuf },
}

fn execute(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::Validate { dir } => {
            let domain = kod_domain::load(&dir)?;
            println!(
                "{}: {} context(s), valid",
                dir.display(),
                domain.models.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Diff { old, new } => {
            let report =
                kod_domain::diff::compare(&kod_domain::load(&old)?, &kod_domain::load(&new)?);
            let mut out = std::io::stdout().lock();
            serde_json::to_writer_pretty(&mut out, &report)?;
            writeln!(out)?;
            for r in &report.refused {
                eprintln!("refused: {}: {}", r.id, r.reason);
            }
            Ok(if !report.refused.is_empty() {
                ExitCode::from(3)
            } else if report.compatible {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }
    }
}

fn main() -> ExitCode {
    match execute(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}
