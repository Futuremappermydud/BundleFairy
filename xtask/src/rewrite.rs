use std::io::{Cursor, Read};

use anyhow::{Context, Result, ensure};
use bundle_fairy::Limits;
use bundle_fairy_unity::{Bundle, Compression};
use zip::ZipArchive;

/// Writes every bundle in an asset both ways, checks that reading it back
/// changes nothing, and returns the number of bundles.
pub fn check(asset: &[u8]) -> Result<usize> {
    if asset.starts_with(Bundle::MAGIC) {
        check_bundle(asset)?;
        return Ok(1);
    }
    let mut archive = ZipArchive::new(Cursor::new(asset))?;
    let mut count = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        if bytes.starts_with(Bundle::MAGIC) {
            check_bundle(&bytes).with_context(|| entry.name().to_owned())?;
            count += 1;
        }
    }
    Ok(count)
}

fn check_bundle(input: &[u8]) -> Result<()> {
    let limits = Limits::default();
    let old = Bundle::parse(input, &limits)?;
    for compression in [Compression::None, Compression::Lz4] {
        let new = Bundle::parse(&old.write(compression)?, &limits)
            .with_context(|| format!("reading back {compression:?}"))?;
        let header = |bundle: &Bundle| {
            (
                bundle.format,
                bundle.player_version.clone(),
                bundle.unity_version.clone(),
                bundle.flags,
            )
        };
        ensure!(header(&new) == header(&old), "{compression:?}: header");
        ensure!(
            new.files.len() == old.files.len(),
            "{compression:?}: file count"
        );
        for (a, b) in new.files.iter().zip(&old.files) {
            ensure!(
                a.path == b.path && a.flags == b.flags && new.contents(a) == old.contents(b),
                "{compression:?}: {} changed",
                b.path
            );
        }
    }
    Ok(())
}
