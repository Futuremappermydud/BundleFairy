//! Converts the PC bundles of the corpus between stereo modes and checks the
//! output.

use std::{fs, path::PathBuf};

use anyhow::{Context, Result, ensure};
use bundle_fairy::{BundleInfo, Limits, Platform, TargetProfile, inspect};

use crate::corpus::{Asset, count};

fn dir(kind: &str) -> PathBuf {
    crate::root().join("target/convert").join(kind)
}

/// Empties the folders that [`save`] fills.
pub fn prepare() -> Result<()> {
    for kind in ["original", "converted", "single-pass"] {
        let dir = dir(kind);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;
    }
    Ok(())
}

/// Saves the Windows bundles of an asset, what they become for instanced
/// stereo, and what that becomes for single-pass. If they cannot be made
/// instanced, the original is converted to single-pass without saving it.
pub fn save(asset: &Asset, original: &[u8]) -> Result<()> {
    let found = inspect(original, &Limits::default())?.bundles;
    if !found.iter().any(is_windows) {
        count("assets without a PC bundle, skipped");
        return Ok(());
    }
    write("original", asset, original)?;
    let Some(instanced) = convert(asset, original, "pc-birp-spi")? else {
        convert(asset, original, "pc-birp-sp")?;
        return Ok(());
    };
    write("converted", asset, &instanced)?;
    if let Some(single_pass) = convert(asset, &instanced, "pc-birp-sp")? {
        write("single-pass", asset, &single_pass)?;
    }
    Ok(())
}

fn is_windows(bundle: &BundleInfo) -> bool {
    bundle.platform == Some(Platform::Windows)
}

/// Converting again must give the same bytes, and converting the output must
/// change nothing.
fn convert(asset: &Asset, input: &[u8], target: &str) -> Result<Option<Vec<u8>>> {
    let limits = Limits::default();
    let target = TargetProfile::by_id(target)?;
    let Some(output) = asset.convert(input, target)? else {
        return Ok(None);
    };
    ensure!(
        bundle_fairy::convert(input, target, &limits)?.bytes == output.bytes,
        "output is not deterministic"
    );
    let again = bundle_fairy::convert(&output.bytes, target, &limits);
    let again = again.context("converting the output")?;
    ensure!(again.bytes == output.bytes, "output is not stable");
    let found = inspect(input, &limits)?;
    ensure!(
        found == inspect(&output.bytes, &limits)?,
        "output describes itself differently"
    );
    let old = crate::rewrite::bundles(input)?;
    let new = crate::rewrite::bundles(&output.bytes)?;
    ensure!(old.len() == new.len(), "bundle count changed");
    for (bundle, (old, new)) in found.bundles.iter().zip(old.iter().zip(&new)) {
        ensure!(
            is_windows(bundle) || old == new,
            "a bundle for another platform changed"
        );
    }
    for entry in output.report.entries {
        let note = entry.note.unwrap_or_default();
        count(format!(
            "{} shaders {:?}: {note}",
            target.id, entry.fidelity
        ));
    }
    Ok(Some(output.bytes))
}

fn write(kind: &str, asset: &Asset, bytes: &[u8]) -> Result<()> {
    let found = inspect(bytes, &Limits::default())?.bundles;
    let bundles = crate::rewrite::bundles(bytes)?;
    for (index, (info, (_, bundle))) in found.iter().zip(bundles).enumerate() {
        if is_windows(info) {
            fs::write(
                dir(kind).join(format!("{}-{index}.bundle", asset.id)),
                bundle,
            )?;
        }
    }
    Ok(())
}
