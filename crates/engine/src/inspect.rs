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
    if input.starts_with(Bundle::MAGIC) {
        return Ok(Inspection {
            container: Container::Bundle,
            bundles: vec![bundle_info(None, &Bundle::parse(input, limits)?)?],
        });
    }
    let mut archive = open_archive(input, limits)?;
    inspect_archive(&mut archive, limits, |_, _, _, bundle| Ok(bundle))
}

pub(crate) type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;

pub(crate) fn open_archive<'a>(input: &'a [u8], limits: &Limits) -> Result<Archive<'a>> {
    limits.check_input(input.len())?;
    if !input.starts_with(b"PK\x03\x04") {
        return Err(Error::Unsupported("unrecognised file type".into()));
    }
    ZipArchive::new(Cursor::new(input)).map_err(|e| Error::Malformed(format!("zip: {e}")))
}

/// Visit each unpacked bundle in directory order. Conversion can use it
/// immediately, without inflating the member and its UnityFS blocks twice.
pub(crate) fn inspect_archive(
    archive: &mut Archive<'_>,
    limits: &Limits,
    mut visit: impl FnMut(&mut Archive<'_>, usize, &BundleInfo, Bundle) -> Result<Bundle>,
) -> Result<Inspection> {
    let mut remaining = limits.max_unpacked_bytes;
    let mut bundles = Vec::new();
    let mut previous: Option<Bundle> = None;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| Error::Malformed(format!("zip: {e}")))?;
        let Some(bytes) = read_bundle(&mut entry, &mut remaining)? else {
            continue;
        };
        let path = entry.name().to_owned();
        drop(entry);
        let bundle = match previous.take() {
            Some(old) => old.reparse(&bytes, limits)?,
            None => Bundle::parse(&bytes, limits)?,
        };
        drop(bytes);
        let info = bundle_info(Some(path), &bundle)?;
        previous = Some(visit(archive, index, &info, bundle)?);
        bundles.push(info);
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

/// Read a member to the end, including its CRC check, but keep only
/// Unity bundles in memory. Charge actual bytes even for non-bundle files.
fn read_bundle(entry: &mut impl Read, remaining: &mut u64) -> Result<Option<Vec<u8>>> {
    let malformed = |error| Error::Malformed(format!("zip: {error}"));
    let mut entry = entry.take(remaining.saturating_add(1));
    let mut bytes = Vec::new();
    entry
        .by_ref()
        .take(Bundle::MAGIC.len() as u64)
        .read_to_end(&mut bytes)
        .map_err(malformed)?;
    let bundle = bytes == Bundle::MAGIC;
    let size = if bundle {
        entry.read_to_end(&mut bytes).map_err(malformed)?;
        bytes.len() as u64
    } else {
        bytes.len() as u64 + std::io::copy(&mut entry, &mut std::io::sink()).map_err(malformed)?
    };
    *remaining = remaining
        .checked_sub(size)
        .ok_or_else(|| Error::LimitExceeded("archive unpacked size".into()))?;
    Ok(bundle.then_some(bytes))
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

pub(crate) fn bundle_info(path: Option<String>, bundle: &Bundle) -> Result<BundleInfo> {
    let file = bundle
        .files
        .iter()
        .find(|file| !file.path.ends_with(".resS") && !file.path.ends_with(".resource"))
        .ok_or_else(|| Error::Malformed("bundle has no serialized file".into()))?;
    let header = SerializedHeader::parse(bundle.contents(file))?;
    Ok(BundleInfo {
        path,
        unity_version: header.unity_version,
        platform: platform(header.target),
    })
}

pub(crate) fn platform(target: BuildTarget) -> Option<Platform> {
    match target {
        BuildTarget::Windows => Some(Platform::Windows),
        BuildTarget::Android => Some(Platform::Android),
        BuildTarget::Other(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charges_the_actual_size_of_every_member() {
        let mut left = 13;
        assert!(
            read_bundle(&mut &b"picture"[..], &mut left)
                .unwrap()
                .is_none()
        );
        assert_eq!(left, 6);
        assert!(matches!(
            read_bundle(&mut &b"another"[..], &mut left),
            Err(Error::LimitExceeded(_))
        ));
        let mut left = 10;
        assert_eq!(
            read_bundle(&mut &b"UnityFS\0ab"[..], &mut left)
                .unwrap()
                .unwrap(),
            b"UnityFS\0ab"
        );
        assert_eq!(left, 0);
        assert!(matches!(
            read_bundle(&mut &b"x"[..], &mut left),
            Err(Error::LimitExceeded(_))
        ));
    }

    #[test]
    fn still_checks_crc_when_discarding_non_bundles() {
        use std::io::Write;
        use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};
        let mut output = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        output.start_file("image", options).unwrap();
        output.write_all(b"this is a thumbnail").unwrap();
        let mut bytes = output.finish().unwrap().into_inner();
        let at = bytes.windows(9).position(|s| s == b"thumbnail").unwrap();
        bytes[at] ^= 1;
        assert!(matches!(
            inspect(&bytes, &Limits::default()),
            Err(Error::Malformed(_))
        ));
    }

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
