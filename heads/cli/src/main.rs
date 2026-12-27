mod urp;

use std::{
    fs,
    io::{IsTerminal, stdin},
    path::PathBuf,
    process::ExitCode,
};

use anyhow::{Context, bail};
use bundle_fairy::{Limits, TargetProfile, convert, inspect, pack_lzma};
use clap::{CommandFactory, Parser, Subcommand};

/// Convert Beat Saber assets between platforms and rendering setups.
///
/// Drop assets onto the program to convert them for URP, or start it without
/// any and drag them into its window. URP output is experimental: it loads in
/// Unity, but has not been checked in the game.
#[derive(Parser)]
#[command(name = "bundle-fairy", version, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Assets to convert for URP, each into a new file next to it.
    files: Vec<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Describe an asset as JSON.
    Inspect { input: PathBuf },
    /// Convert an asset and print the report as JSON.
    Convert {
        input: PathBuf,
        /// Target profile; run `profiles` for the list.
        #[arg(short, long)]
        target: String,
        #[arg(short, long)]
        output: PathBuf,
        /// Replace the output file if it exists.
        #[arg(long)]
        force: bool,
        /// Pack the output with LZMA: much smaller, but slower to write and load.
        #[arg(long)]
        lzma: bool,
    },
    /// List target profiles as JSON.
    Profiles,
}

fn main() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    if let Some(command) = cli.command {
        run(command)?;
    } else if !cli.files.is_empty() {
        return Ok(urp::convert_dropped(&cli.files));
    } else if stdin().is_terminal() {
        urp::ask_for_files()?;
    } else {
        Cli::command().print_help()?;
        return Ok(ExitCode::from(2));
    }
    Ok(ExitCode::SUCCESS)
}

fn run(command: Command) -> anyhow::Result<()> {
    let limits = Limits::default();
    let read = |path: &PathBuf| fs::read(path).with_context(|| format!("reading {path:?}"));
    match command {
        Command::Inspect { input } => print_json(&inspect(&read(&input)?, &limits)?),
        Command::Profiles => print_json(&TargetProfile::ALL),
        Command::Convert {
            input,
            target,
            output,
            force,
            lzma,
        } => {
            let target = TargetProfile::by_id(&target)?;
            if output.exists() {
                if fs::canonicalize(&input).ok() == fs::canonicalize(&output).ok() {
                    bail!("refusing to overwrite the source asset");
                }
                if !force {
                    bail!("{output:?} exists; pass --force to replace it");
                }
            }
            let mut converted = convert(&read(&input)?, target, &limits)?;
            if lzma {
                converted.bytes = pack_lzma(&converted.bytes, &limits)?;
            }
            fs::write(&output, converted.bytes).with_context(|| format!("writing {output:?}"))?;
            print_json(&converted.report)
        }
    }
}

fn print_json(value: &impl serde::Serialize) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
