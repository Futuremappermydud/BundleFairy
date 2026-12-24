//! Converts the corpus to single-pass instanced stereo and checks the output.

use std::{collections::BTreeMap, fs, path::PathBuf, sync::Mutex};

use anyhow::{Context, Result, ensure};
use bundle_fairy::{Limits, TargetProfile, convert, inspect};

static SUMMARY: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

fn dir(kind: &str) -> PathBuf {
    crate::root().join("target/convert").join(kind)
}

/// Empties the folders that [`save`] fills.
pub fn prepare() -> Result<()> {
    for kind in ["original", "converted"] {
        let dir = dir(kind);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;
    }
    Ok(())
}

/// Saves the Windows bundles of an asset beside their conversions. Converting
/// again must give the same bytes, and converting the output must change
/// nothing.
pub fn save(id: u32, asset: &[u8]) -> Result<()> {
    let limits = Limits::default();
    let target = TargetProfile::by_id("pc-birp-spi")?;
    let output = convert(asset, target, &limits)?;
    ensure!(
        convert(asset, target, &limits)?.bytes == output.bytes,
        "output is not deterministic"
    );
    let again = convert(&output.bytes, target, &limits).context("converting the output")?;
    ensure!(again.bytes == output.bytes, "output is not stable");
    ensure!(
        inspect(asset, &limits)? == inspect(&output.bytes, &limits)?,
        "output describes itself differently"
    );
    let old = crate::rewrite::bundles(asset)?;
    let new = crate::rewrite::bundles(&output.bytes)?;
    ensure!(old.len() == new.len(), "bundle count changed");
    let found = inspect(asset, &limits)?.bundles;
    for (index, ((_, old), (_, new))) in old.into_iter().zip(new).enumerate() {
        let platform = found.get(index).and_then(|bundle| bundle.platform);
        if platform != Some(bundle_fairy::Platform::Windows) {
            ensure!(old == new, "a bundle for another platform changed");
            continue;
        }
        let file = format!("{id}-{index}.bundle");
        fs::write(dir("original").join(&file), old)?;
        fs::write(dir("converted").join(&file), new)?;
    }
    if let Ok(mut summary) = SUMMARY.lock() {
        for entry in output.report.entries {
            let note = entry.note.unwrap_or_default();
            *summary
                .entry(format!("{:?}: {note}", entry.fidelity))
                .or_default() += 1;
        }
    }
    Ok(())
}

pub fn print_summary() {
    if let Ok(summary) = SUMMARY.lock() {
        for (what, count) in summary.iter() {
            println!("{count:5} shaders {what}");
        }
    }
}
