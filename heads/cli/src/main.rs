use std::{fs, io::Write, path::PathBuf};

use anyhow::{Context, bail};
use bundle_fairy::{Limits, TargetProfile, convert, describe_avatar, inspect};
use clap::{Parser, Subcommand};

/// Convert Beat Saber assets between platforms and rendering setups.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Describe an asset as JSON.
    Inspect { input: PathBuf },
    /// Describe a PC .avatar's rig as JSON.
    Describe {
        input: PathBuf,
        /// Write the cover picture here, as PNG.
        #[arg(long)]
        cover: Option<PathBuf>,
    },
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
    },
    /// List target profiles as JSON.
    Profiles,
}

fn main() -> anyhow::Result<()> {
    let limits = Limits::default();
    let read = |path: &PathBuf| fs::read(path).with_context(|| format!("reading {path:?}"));
    match Cli::parse().command {
        Command::Inspect { input } => print_json(&inspect(&read(&input)?, &limits)?),
        Command::Profiles => print_json(&TargetProfile::ALL),
        Command::Describe { input, cover } => {
            let avatar = describe_avatar(&read(&input)?, &limits)?;
            if let Some(path) = cover {
                let png = avatar.cover_png.context("the avatar has no cover")?;
                fs::File::create_new(&path)
                    .and_then(|mut file| file.write_all(&png))
                    .with_context(|| format!("writing {path:?}"))?;
            }
            print_json(&avatar.description)
        }
        Command::Convert {
            input,
            target,
            output,
            force,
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
            let converted = convert(&read(&input)?, target, &limits)?;
            fs::write(&output, converted.bytes).with_context(|| format!("writing {output:?}"))?;
            print_json(&converted.report)
        }
    }
}

fn print_json(value: &impl serde::Serialize) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
