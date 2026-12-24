use std::io::{Cursor, Read};

use bundle_fairy_core::{Error, Limits, Platform, Result};
use bundle_fairy_unity::{BuildTarget, Bundle, SerializedHeader};
use serde::Serialize;
use zip::ZipArchive;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Container {
    /// A bare Unity bundle, as used by `.saber`.
    Bundle,
    /// A zip of bundles and metadata, as used by `.whacker`.
    Archive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Inspection {
    pub container: Container,
    pub bundles: Vec<BundleInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BundleInfo {
    /// Path inside the archive; absent for a bare bundle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub unity_version: String,
    /// `None` for a build target that is neither Windows nor Android.
    pub platform: Option<Platform>,
}

/// Identifies an asset by content. File extensions are never trusted.
pub fn inspect(input: &[u8], limits: &Limits) -> Result<Inspection> {
    limits.check_input(input.len())?;
    if input.starts_with(Bundle::MAGIC) {
        return Ok(Inspection {
            container: Container::Bundle,
            bundles: vec![inspect_bundle(None, input, limits)?],
        });
    }
    if input.starts_with(b"PK\x03\x04") {
        return inspect_archive(input, limits);
    }
    Err(Error::Unsupported("unrecognised file type".into()))
}

fn inspect_archive(input: &[u8], limits: &Limits) -> Result<Inspection> {
    let malformed = |error: &dyn std::fmt::Display| Error::Malformed(format!("zip: {error}"));
    let mut archive = ZipArchive::new(Cursor::new(input)).map_err(|e| malformed(&e))?;
    let mut remaining = limits.max_unpacked_bytes;
    let mut bundles = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|e| malformed(&e))?;
        let path = entry.name().to_owned();
        let bytes = read_entry(&mut entry, remaining)?;
        remaining -= bytes.len() as u64;
        if bytes.starts_with(Bundle::MAGIC) {
            bundles.push(inspect_bundle(Some(path), &bytes, limits)?);
        }
    }
    if bundles.is_empty() {
        return Err(Error::Unsupported(
            "archive contains no Unity bundle".into(),
        ));
    }
    Ok(Inspection {
        container: Container::Archive,
        bundles,
    })
}

/// Reads at most `limit` bytes. Zip headers can lie about sizes, so this bounds
/// the read itself.
pub(crate) fn read_entry(entry: &mut impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    entry
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| Error::Malformed(format!("zip: {error}")))?;
    if bytes.len() as u64 > limit {
        return Err(Error::LimitExceeded("archive unpacked size".into()));
    }
    Ok(bytes)
}

fn inspect_bundle(path: Option<String>, input: &[u8], limits: &Limits) -> Result<BundleInfo> {
    let bundle = Bundle::parse(input, limits)?;
    let file = bundle
        .files
        .iter()
        .find(|file| !file.path.ends_with(".resS") && !file.path.ends_with(".resource"))
        .ok_or_else(|| Error::Malformed("bundle has no serialized file".into()))?;
    let header = SerializedHeader::parse(bundle.contents(file))?;
    Ok(BundleInfo {
        path,
        unity_version: header.unity_version,
        platform: match header.target {
            BuildTarget::Windows => Some(Platform::Windows),
            BuildTarget::Android => Some(Platform::Android),
            BuildTarget::Other(_) => None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_and_broken_input() {
        let limits = Limits::default();
        assert!(matches!(inspect(b"", &limits), Err(Error::Unsupported(_))));
        assert!(matches!(
            inspect(b"PK\x03\x04junk", &limits),
            Err(Error::Malformed(_))
        ));
        let tiny = Limits {
            max_input_bytes: 2,
            ..limits
        };
        assert!(matches!(
            inspect(b"abc", &tiny),
            Err(Error::LimitExceeded(_))
        ));
    }
}
