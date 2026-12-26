use std::io::{Cursor, Write};

use bundle_fairy_core::{
    Error, GraphicsApi, Limits, Pipeline, Platform, Report, Result, StereoMode, TargetProfile,
};
use bundle_fairy_unity::{BuildTarget, Bundle, Compression, SerializedFile};
use zip::{ZipArchive, ZipWriter};

use crate::{
    Conversion, android,
    inspect::{Container, inspect, read_entry},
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
        ) => to_pc(input, target, limits),
        (
            Platform::Android,
            GraphicsApi::Gles3,
            StereoMode::Multiview,
            Pipeline::BuiltIn | Pipeline::Universal,
        ) => to_quest(input, target, limits),
        _ => Err(Error::Unsupported(format!(
            "conversion to {} is not implemented yet",
            target.id
        ))),
    }
}

/// For an asset that only has a Quest bundle.
fn quest_to_pc(
    input: &[u8],
    found: &crate::Inspection,
    target: &TargetProfile,
    limits: &Limits,
) -> Result<Conversion> {
    let mut report = Report::new(target.id);
    let is_quest = |item: &&crate::BundleInfo| item.platform == Some(Platform::Android);
    let quest = found
        .bundles
        .iter()
        .find(is_quest)
        .ok_or_else(|| Error::Unsupported("asset has no Windows or Android bundle".into()))?;
    let bytes = match (&quest.path, found.container) {
        (Some(path), Container::Archive) => package::add_windows(
            input,
            path,
            target.stereo,
            target.pipeline,
            limits,
            &mut report,
        )?,
        _ => windows::convert_bundle(
            input,
            None,
            target.stereo,
            target.pipeline,
            limits,
            &mut report,
        )?,
    };
    Ok(Conversion { bytes, report })
}

fn to_quest(input: &[u8], target: &TargetProfile, limits: &Limits) -> Result<Conversion> {
    let found = inspect(input, limits)?;
    let mut report = Report::new(target.id);
    let is_android = |platform: &Option<Platform>| *platform == Some(Platform::Android);
    if found.bundles.iter().any(|item| is_android(&item.platform)) {
        if target.pipeline == Pipeline::BuiltIn {
            return Ok(Conversion {
                bytes: input.to_vec(),
                report,
            });
        }
        let bytes = match found.container {
            Container::Bundle => convert_android_urp_bundle(input, limits, &mut report)?,
            Container::Archive => {
                let paths: Vec<_> = found
                    .bundles
                    .into_iter()
                    .filter(|item| is_android(&item.platform))
                    .filter_map(|item| item.path)
                    .collect();
                convert_archive_with(input, &paths, limits, |bytes| {
                    convert_android_urp_bundle(bytes, limits, &mut report)
                })?
            }
        };
        return Ok(Conversion {
            bytes: bytes.unwrap_or_else(|| input.to_vec()),
            report,
        });
    }
    let bytes = match found.container {
        Container::Bundle if package::is_saber(input, limits)? => {
            package::from_saber(input, target.pipeline, limits, &mut report)?
        }
        Container::Bundle => {
            android::convert_bundle(input, None, target.pipeline, limits, &mut report)?
        }
        Container::Archive => {
            let is_windows = |item: &&crate::BundleInfo| item.platform == Some(Platform::Windows);
            let pc = found.bundles.iter().find(is_windows);
            let path = pc
                .and_then(|item| item.path.as_deref())
                .ok_or_else(|| Error::Unsupported("archive has no Windows bundle".into()))?;
            package::add_android(input, path, target.pipeline, limits, &mut report)?
        }
    };
    Ok(Conversion { bytes, report })
}

fn to_pc(input: &[u8], target: &TargetProfile, limits: &Limits) -> Result<Conversion> {
    let found = inspect(input, limits)?;
    let is_windows = |platform: &Option<Platform>| *platform == Some(Platform::Windows);
    if !found.bundles.iter().any(|item| is_windows(&item.platform)) {
        return quest_to_pc(input, &found, target, limits);
    }
    let mut report = Report::new(target.id);
    let bytes = match found.container {
        Container::Bundle => {
            convert_bundle(input, target.stereo, target.pipeline, limits, &mut report)?
        }
        Container::Archive => {
            let paths: Vec<_> = found
                .bundles
                .into_iter()
                .filter(|item| is_windows(&item.platform))
                .filter_map(|item| item.path)
                .collect();
            convert_archive_with(input, &paths, limits, |bytes| {
                convert_bundle(bytes, target.stereo, target.pipeline, limits, &mut report)
            })?
        }
    };
    Ok(Conversion {
        bytes: bytes.unwrap_or_else(|| input.to_vec()),
        report,
    })
}

/// Returns `None` if the bundle already suits the target.
fn convert_bundle(
    input: &[u8],
    stereo: StereoMode,
    pipeline: Pipeline,
    limits: &Limits,
    report: &mut Report,
) -> Result<Option<Vec<u8>>> {
    let mut bundle = Bundle::parse(input, limits)?;
    let mut rebuilt = Vec::new();
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != BuildTarget::Windows {
            return Err(Error::Unsupported("bundle mixes platforms".into()));
        }
        let mut changed = stereo::convert_shaders(&mut file, limits, &mut report.entries, stereo)?;
        if pipeline == Pipeline::Universal {
            changed |= urp::convert_shaders(&mut file, D3D11, limits, &mut report.entries)?;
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
    let output = bundle.write(Compression::Lz4)?;
    check(&output, limits, stereo, pipeline)?;
    Ok(Some(output))
}

/// Updates an existing Android bundle's shaders in place for URP.
fn convert_android_urp_bundle(
    input: &[u8],
    limits: &Limits,
    report: &mut Report,
) -> Result<Option<Vec<u8>>> {
    let mut bundle = Bundle::parse(input, limits)?;
    let mut rebuilt = Vec::new();
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != BuildTarget::Android {
            return Err(Error::Unsupported("bundle mixes platforms".into()));
        }
        if urp::convert_shaders(&mut file, GLES3, limits, &mut report.entries)? {
            rebuilt.push((entry.path.clone(), file.write()?));
        }
    }
    if rebuilt.is_empty() {
        return Ok(None);
    }
    for (path, bytes) in rebuilt {
        bundle.replace(&path, bytes)?;
    }
    let output = bundle.write(Compression::Lz4)?;
    let verify = Bundle::parse(&output, limits)?;
    for entry in &verify.files {
        if entry.flags & IS_SERIALIZED != 0 {
            let file = SerializedFile::parse(verify.contents(entry), limits)?;
            urp::check_shaders(&file, GLES3, limits)?;
        }
    }
    Ok(Some(output))
}

/// Reads a finished bundle back and verifies that it suits the target.
fn check(output: &[u8], limits: &Limits, stereo: StereoMode, pipeline: Pipeline) -> Result<()> {
    let bundle = Bundle::parse(output, limits)?;
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED != 0 {
            let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
            if stereo::convert_shaders(&mut file, limits, &mut Vec::new(), stereo)? {
                return Err(Error::Malformed("converted bundle did not verify".into()));
            }
            if pipeline == Pipeline::Universal {
                urp::check_shaders(&file, D3D11, limits)?;
            }
        }
    }
    Ok(())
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
