use std::{
    fs,
    io::{Cursor, Read},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use bundle_fairy::Limits;
use bundle_fairy_unity::{Bundle, Compression, SerializedFile};
use zip::ZipArchive;

use crate::{corpus::Asset, serialized};

/// Writes every bundle in an asset with all compression modes, checks that reading it back
/// changes nothing, and returns the number of bundles.
pub fn check(asset: &[u8]) -> Result<usize> {
    let bundles = bundles(asset)?;
    for (name, bundle) in &bundles {
        check_bundle(bundle).with_context(|| name.clone())?;
    }
    Ok(bundles.len())
}

fn dir(kind: &str) -> PathBuf {
    crate::root().join("target/rewrite").join(kind)
}

/// Empties the folders that [`save`] fills.
pub fn prepare() -> Result<()> {
    for kind in ["original", "none", "lz4"] {
        let dir = dir(kind);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;
    }
    Ok(())
}

/// Saves an asset's bundles beside versions in which every object was decoded
/// and written again, for `cargo xtask unity compare`.
pub fn save(asset: &Asset, bytes: &[u8]) -> Result<()> {
    let limits = serialized::LIMITS;
    for (index, (name, original)) in bundles(bytes)?.into_iter().enumerate() {
        let mut bundle = Bundle::parse(&original, &limits).with_context(|| name)?;
        let mut rebuilt = Vec::new();
        for entry in &bundle.files {
            if entry.flags & serialized::IS_SERIALIZED == 0 {
                continue;
            }
            let input = bundle.contents(entry);
            let source = SerializedFile::parse(input, &limits)?;
            let mut file = source.clone();
            for object in &source.objects {
                file.replace_object(object.path_id, &source.read_object(object, &limits)?)?;
            }
            rebuilt.push((entry.path.clone(), file.write()?));
        }
        ensure!(!rebuilt.is_empty(), "bundle has no serialized file");
        for (path, bytes) in rebuilt {
            bundle.replace(&path, bytes)?;
        }
        let file = format!("{}-{index}.bundle", asset.id);
        fs::write(dir("original").join(&file), original)?;
        fs::write(dir("none").join(&file), bundle.write(Compression::None)?)?;
        fs::write(dir("lz4").join(&file), bundle.write(Compression::Lz4Dense)?)?;
    }
    Ok(())
}

/// The bundles in an asset, with their names if it is an archive.
pub fn bundles(asset: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    if asset.starts_with(Bundle::MAGIC) {
        return Ok(vec![(String::new(), asset.to_vec())]);
    }
    let mut archive = ZipArchive::new(Cursor::new(asset))?;
    let mut found = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        if bytes.starts_with(Bundle::MAGIC) {
            found.push((entry.name().to_owned(), bytes));
        }
    }
    Ok(found)
}

fn check_bundle(input: &[u8]) -> Result<()> {
    let limits = Limits::default();
    let old = Bundle::parse(input, &limits)?;
    for compression in [Compression::None, Compression::Lz4, Compression::Lz4Dense] {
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
