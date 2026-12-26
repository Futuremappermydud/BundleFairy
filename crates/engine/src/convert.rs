use std::io::{Cursor, Write};

use bundle_fairy_core::{
    Error, GraphicsApi, Limits, Pipeline, Platform, Report, Result, StereoMode, TargetProfile,
};
use bundle_fairy_unity::{BuildTarget, Bundle, Compression, SerializedFile};
use zip::{ZipArchive, ZipWriter};

use crate::{
    Conversion,
    inspect::{bundle_info, inspect, read_entry},
    package,
    shader_object::D3D11,
    stereo, urp, windows,
};

const GLES3: u64 = 9;

/// Set on a bundle entry that is a serialized file.
pub const IS_SERIALIZED: u32 = 4;

/// Converts an asset for `target`.
///
/// An asset with bundles for both platforms keeps the other one. PC bundles are
/// made from the Quest one only if there is no other. A `.saber` for Quest comes
/// back as a `.whacker`. An asset that already suits the target comes back
/// unchanged. The bundles of a Vivify map can only be converted one by one.
pub fn convert(input: &[u8], target: &TargetProfile, limits: &Limits) -> Result<Conversion> {
    match (
        target.platform,
        target.graphics,
        target.stereo,
        target.pipeline,
    ) {
        (
            Platform::Windows,
            GraphicsApi::D3d11,
            StereoMode::SinglePass | StereoMode::SinglePassInstanced,
            Pipeline::BuiltIn | Pipeline::Universal,
        )
        | (
            Platform::Android,
            GraphicsApi::Gles3,
            StereoMode::Multiview,
            Pipeline::BuiltIn | Pipeline::Universal,
        ) => {}
        _ => {
            return Err(Error::Unsupported(format!(
                "conversion to {} is not implemented yet",
                target.id
            )));
        }
    }
    let mut report = Report::new(target.id);
    // A bare bundle may be one large LZMA stream. Keep it unpacked from
    // identification through conversion, including the saber check.
    let converted = if input.starts_with(Bundle::MAGIC) {
        let bundle = Bundle::parse(input, limits)?;
        let source = bundle_info(None, &bundle)?.platform;
        match (target.platform, source) {
            (Platform::Windows, Some(Platform::Windows)) => {
                update_bundle(bundle, target, Compression::Lz4Dense, limits, &mut report)?
            }
            (Platform::Windows, Some(Platform::Android)) => Some(windows::convert_bundle(
                bundle,
                None,
                target.stereo,
                target.pipeline,
                limits,
                &mut report,
            )?),
            (Platform::Windows, None) => {
                return Err(Error::Unsupported(
                    "asset has no Windows or Android bundle".into(),
                ));
            }
            (Platform::Android, Some(Platform::Android)) => match target.pipeline {
                Pipeline::BuiltIn => None,
                Pipeline::Universal => {
                    update_bundle(bundle, target, Compression::Lz4Dense, limits, &mut report)?
                }
            },
            (Platform::Android, _) => Some(package::to_quest(
                bundle,
                target.pipeline,
                limits,
                &mut report,
            )?),
        }
    } else {
        convert_archive(input, target, limits, &mut report)?
    };
    Ok(Conversion {
        bytes: converted.unwrap_or_else(|| input.to_vec()),
        report,
    })
}

fn convert_archive(
    input: &[u8],
    target: &TargetProfile,
    limits: &Limits,
    report: &mut Report,
) -> Result<Option<Vec<u8>>> {
    let found = inspect(input, limits)?;
    let paths: Vec<_> = found
        .bundles
        .iter()
        .filter(|item| item.platform == Some(target.platform))
        .filter_map(|item| item.path.clone())
        .collect();
    if !paths.is_empty() {
        if target.platform == Platform::Android && target.pipeline == Pipeline::BuiltIn {
            return Ok(None);
        }
        return convert_archive_with(input, &paths, limits, |bytes| {
            let bundle = Bundle::parse(bytes, limits)?;
            update_bundle(bundle, target, Compression::Lz4, limits, report)
        });
    }
    // Only the other platform is available.
    let path = found
        .bundles
        .iter()
        .find(|item| item.platform.is_some())
        .and_then(|item| item.path.as_deref());
    let bytes = match target.platform {
        Platform::Windows => {
            let path = path.ok_or_else(|| {
                Error::Unsupported("asset has no Windows or Android bundle".into())
            })?;
            package::add_windows(input, path, target.stereo, target.pipeline, limits, report)?
        }
        Platform::Android => {
            let path =
                path.ok_or_else(|| Error::Unsupported("archive has no Windows bundle".into()))?;
            package::add_android(input, path, target.pipeline, limits, report)?
        }
    };
    Ok(Some(bytes))
}

/// A cross-platform conversion gets a new bundle name only inside a ZIP.
/// Searching harder for LZ4 matches there can make the deflated ZIP larger.
pub(crate) fn compression(name: Option<&str>) -> Compression {
    if name.is_some() {
        Compression::Lz4
    } else {
        Compression::Lz4Dense
    }
}

/// Changes only the shaders of a bundle already on the right platform.
/// Returns `None` if the original bytes suit the target.
fn update_bundle(
    mut bundle: Bundle,
    target: &TargetProfile,
    compression: Compression,
    limits: &Limits,
    report: &mut Report,
) -> Result<Option<Vec<u8>>> {
    let (platform, api) = match target.platform {
        Platform::Windows => (BuildTarget::Windows, D3D11),
        Platform::Android => (BuildTarget::Android, GLES3),
    };
    let mut rebuilt = Vec::new();
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != platform {
            return Err(Error::Unsupported("bundle mixes platforms".into()));
        }
        let mut changed = platform == BuildTarget::Windows
            && stereo::convert_shaders(&mut file, limits, &mut report.entries, target.stereo)?;
        if target.pipeline == Pipeline::Universal {
            changed |= urp::convert_shaders(&mut file, api, limits, &mut report.entries)?;
        }
        if changed {
            rebuilt.push((entry.path.clone(), file.write()?));
        }
    }
    if rebuilt.is_empty() {
        return Ok(None);
    }
    for (path, bytes) in rebuilt {
        bundle.replace(&path, bytes)?;
    }
    let output = bundle.into_bytes(compression)?;
    let verify = Bundle::parse(&output, limits)?;
    for entry in &verify.files {
        if entry.flags & IS_SERIALIZED != 0 {
            let mut file = SerializedFile::parse(verify.contents(entry), limits)?;
            if platform == BuildTarget::Windows
                && stereo::convert_shaders(&mut file, limits, &mut Vec::new(), target.stereo)?
            {
                return Err(Error::Malformed("converted bundle did not verify".into()));
            }
            if target.pipeline == Pipeline::Universal {
                urp::check_shaders(&file, api, limits)?;
            }
        }
    }
    Ok(Some(output))
}

/// Replaces the bundles at `paths` using `convert_one` and copies everything else as it is.
fn convert_archive_with(
    input: &[u8],
    paths: &[String],
    limits: &Limits,
    mut convert_one: impl FnMut(&[u8]) -> Result<Option<Vec<u8>>>,
) -> Result<Option<Vec<u8>>> {
    let malformed = |error: zip::result::ZipError| Error::Malformed(format!("zip: {error}"));
    let mut archive = ZipArchive::new(Cursor::new(input)).map_err(malformed)?;
    let mut output = ZipWriter::new(Cursor::new(Vec::new()));
    let mut changed = false;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(malformed)?;
        if paths.iter().any(|path| path == entry.name()) {
            let name = entry.name().to_owned();
            let options = entry.options();
            let bytes = read_entry(&mut entry, limits.max_unpacked_bytes)?;
            if let Some(converted) = convert_one(&bytes)? {
                package::refuse_vivify_map(&name)?;
                output.start_file(name, options).map_err(malformed)?;
                output
                    .write_all(&converted)
                    .map_err(|error| Error::Malformed(format!("zip: {error}")))?;
                changed = true;
                continue;
            }
        }
        drop(entry);
        let raw = archive.by_index_raw(index).map_err(malformed)?;
        output.raw_copy_file(raw).map_err(malformed)?;
    }
    let output = output.finish().map_err(malformed)?;
    Ok(changed.then(|| output.into_inner()))
}

#[cfg(test)]
mod tests {
    use zip::write::SimpleFileOptions;

    use super::*;

    /// An archive with one file. The bundle inside need not be a real one here.
    fn archive(path: &str) -> Vec<u8> {
        let mut output = ZipWriter::new(Cursor::new(Vec::new()));
        output
            .start_file(path, SimpleFileOptions::default())
            .unwrap();
        output.write_all(b"old").unwrap();
        output.finish().unwrap().into_inner()
    }

    #[test]
    fn refuses_to_change_a_bundle_of_a_vivify_map() {
        let path = "bundleWindows2019.vivify";
        let run = |path: &str, new: Option<&[u8]>| {
            let paths = [path.to_owned()];
            convert_archive_with(&archive(path), &paths, &Limits::default(), |_| {
                Ok(new.map(<[u8]>::to_vec))
            })
        };
        assert!(matches!(
            run(path, Some(b"new")),
            Err(Error::Unsupported(why)) if why.contains("Vivify map")
        ));
        assert!(run(path, None).unwrap().is_none());
        assert!(run("saber_pc", Some(b"new")).unwrap().is_some());
    }
}
