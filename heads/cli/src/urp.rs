//! Converts dropped files for URP, on whichever platforms they are for.

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, bail};
use bundle_fairy::{Limits, Report, TargetProfile, convert, inspect};

/// One for each platform that was converted.
type Reports = Vec<(&'static str, Report)>;

const TARGETS: [(&str, &str); 2] = [("Quest", "quest-urp-multiview"), ("PC", "pc-urp-spi")];

/// Converts every file, also after one fails.
pub fn convert_dropped(files: &[PathBuf]) -> ExitCode {
    let failed = files.iter().filter(|file| !convert_file(file)).count();
    // Windows closes the window of a program that files were dropped on.
    if cfg!(windows) && io::stdin().is_terminal() {
        println!("Press Enter to close.");
        let _ = io::stdin().read_line(&mut String::new());
    }
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Terminals type the path of a file that is dragged into them.
pub fn ask_for_files() -> io::Result<()> {
    println!("BundleFairy converts Quest and PC bundles for URP.");
    loop {
        print!("\nDrag a file here and press Enter, or just press Enter to quit: ");
        io::stdout().flush()?;
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        let path = typed_path(&line, cfg!(windows));
        if path.is_empty() {
            return Ok(());
        }
        convert_file(Path::new(&path));
    }
}

fn convert_file(path: &Path) -> bool {
    println!("{}", path.display());
    match save_for_urp(path) {
        Ok(Some(output)) => println!("  Saved {}", output.display()),
        Ok(None) => println!("  Nothing to change for URP, so nothing was saved."),
        Err(error) => {
            println!("  Not converted: {error:#}");
            return false;
        }
    }
    true
}

/// Returns the path of the new file, or `None` if it would equal the source.
fn save_for_urp(path: &Path) -> anyhow::Result<Option<PathBuf>> {
    let input = fs::read(path).context("reading the file")?;
    let (output, reports) = to_urp(&input)?;
    for (platform, report) in reports {
        println!("  {platform}:");
        for entry in report.entries {
            let fidelity = format!("{:?}", entry.fidelity).to_lowercase();
            let note = entry.note.map(|note| format!(", {note}"));
            let note = note.unwrap_or_default();
            println!("    {} {}: {fidelity}{note}", entry.kind, entry.name);
        }
    }
    if output == input {
        return Ok(None);
    }
    save_new(path, &output).map(Some)
}

/// Keeps the platforms that an asset is for, and changes only their pipeline.
fn to_urp(input: &[u8]) -> anyhow::Result<(Vec<u8>, Reports)> {
    let limits = Limits::default();
    let bundles = inspect(input, &limits)?.bundles;
    let mut output = input.to_vec();
    let mut reports = Vec::new();
    for (platform, id) in TARGETS {
        let target = TargetProfile::by_id(id)?;
        if bundles
            .iter()
            .any(|bundle| bundle.platform == Some(target.platform))
        {
            let converted = convert(&output, target, &limits).context(platform)?;
            output = converted.bytes;
            reports.push((platform, converted.report));
        }
    }
    if reports.is_empty() {
        bail!("it has no Quest or PC bundle");
    }
    Ok((output, reports))
}

/// Writes next to the source, under a name that is still free.
fn save_new(source: &Path, bytes: &[u8]) -> anyhow::Result<PathBuf> {
    for number in 1..100 {
        let path = output_path(source, number);
        match File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(bytes)
                    .with_context(|| format!("writing {path:?}"))?;
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("writing {path:?}")),
        }
    }
    bail!("there are too many converted copies of it already")
}

fn output_path(source: &Path, number: u32) -> PathBuf {
    let mut name = OsString::from(source.file_stem().unwrap_or_default());
    name.push("-urp");
    if number > 1 {
        name.push(format!("-{number}"));
    }
    if let Some(extension) = source.extension() {
        name.push(".");
        name.push(extension);
    }
    source.with_file_name(name)
}

/// Windows quotes a dragged path if it has to. Other terminals may instead put
/// a backslash before special characters.
fn typed_path(line: &str, windows: bool) -> String {
    let line = line.trim();
    for quote in ['"', '\''] {
        let inner = line.strip_prefix(quote);
        if let Some(inner) = inner.and_then(|line| line.strip_suffix(quote)) {
            return inner.to_owned();
        }
    }
    if windows {
        return line.to_owned();
    }
    let mut path = String::new();
    let mut characters = line.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' => path.extend(characters.next()),
            _ => path.push(character),
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_goes_next_to_the_source_and_keeps_its_extension() {
        let name = |source: &str, number| output_path(Path::new(source), number);
        assert_eq!(name("a/My v1.2.saber", 1), Path::new("a/My v1.2-urp.saber"));
        assert_eq!(
            name("a/My v1.2.saber", 2),
            Path::new("a/My v1.2-urp-2.saber")
        );
        assert_eq!(name("bundle", 1), Path::new("bundle-urp"));
    }

    #[test]
    fn saving_never_replaces_a_file() {
        let folder = std::env::temp_dir().join(format!("bundle-fairy-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let source = folder.join("a.saber");
        let first = save_new(&source, b"first").unwrap();
        let second = save_new(&source, b"second").unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"first");
        assert_eq!(fs::read(&second).unwrap(), b"second");
        assert_eq!(second, folder.join("a-urp-2.saber"));
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn dragged_paths_lose_their_quoting() {
        assert_eq!(
            typed_path("\"C:\\My Sabers\\a.saber\"\r\n", true),
            "C:\\My Sabers\\a.saber"
        );
        assert_eq!(
            typed_path("C:\\Sabers\\a.saber\r\n", true),
            "C:\\Sabers\\a.saber"
        );
        assert_eq!(
            typed_path("/My\\ Sabers/a\\(1\\).saber \n", false),
            "/My Sabers/a(1).saber"
        );
        assert_eq!(
            typed_path("'/My Sabers/a.saber'\n", false),
            "/My Sabers/a.saber"
        );
        assert_eq!(typed_path("\n", true), "");
    }

    #[test]
    fn other_files_are_refused() {
        assert!(to_urp(b"not a bundle").is_err());
    }
}
