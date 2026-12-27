use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Write},
};

use bundle_fairy_core::{
    Error, GraphicsApi, Limits, Pipeline, Platform, Report, Result, StereoMode, TargetProfile,
};
use bundle_fairy_unity::{BuildTarget, Bundle, Compression, SerializedFile};
use zip::ZipWriter;

use crate::{
    Conversion,
    inspect::{Archive, bundle_info, inspect_archive, open_archive},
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
    convert_with_depth(input, target, limits, &BTreeSet::new())
}

/// Additional global samplers whose producer supplies raw device depth.
/// Local material properties and grabbed textures take precedence.
pub fn convert_with_depth(
    input: &[u8],
    target: &TargetProfile,
    limits: &Limits,
    depth: &BTreeSet<String>,
) -> Result<Conversion> {
    if !depth.is_empty()
        && (!input.starts_with(Bundle::MAGIC)
            || target.platform != Platform::Android
            || target.pipeline != Pipeline::BuiltIn)
    {
        return Err(Error::Unsupported(
            "external depth bindings require a bare Quest BiRP bundle".into(),
        ));
    }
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
                update_bundle(bundle, target, Compression::Lz4Dense, limits, &mut report)?.0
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
                    update_bundle(bundle, target, Compression::Lz4Dense, limits, &mut report)?.0
                }
            },
            (Platform::Android, _) => Some(package::to_quest(
                bundle,
                depth,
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
    let mut archive = open_archive(input, limits)?;
    let mut changes = ArchiveChanges::new();
    let passthrough = target.platform == Platform::Android && target.pipeline == Pipeline::BuiltIn;
    let matches = |info: &crate::BundleInfo| info.platform == Some(target.platform);
    let found = inspect_archive(&mut archive, limits, |archive, index, info, bundle| {
        if passthrough || !matches(info) {
            return Ok(bundle);
        }
        let (changed, checked) = update_bundle(bundle, target, Compression::Lz4, limits, report)?;
        if let Some(bytes) = changed {
            changes.replace(archive, index, &bytes)?;
        }
        Ok(checked)
    })?;
    if found.bundles.iter().any(matches) {
        return changes.finish(&mut archive);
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
    bundle: Bundle,
    target: &TargetProfile,
    compression: Compression,
    limits: &Limits,
    report: &mut Report,
) -> Result<(Option<Vec<u8>>, Bundle)> {
    let (platform, api) = match target.platform {
        Platform::Windows => (BuildTarget::Windows, D3D11),
        Platform::Android => (BuildTarget::Android, GLES3),
    };
    let mut rebuilt = BTreeMap::new();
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
            rebuilt.insert(entry.path.clone(), file.write_parts()?);
        }
    }
    if rebuilt.is_empty() {
        return Ok((None, bundle));
    }
    let output = bundle.write_replacing(compression, rebuilt)?;
    let verify = bundle.reparse(&output, limits)?;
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
    Ok((Some(output), verify))
}

/// Copy untouched members in their original compressed form, only
/// starting an output archive once we know a bundle actually changed.
struct ArchiveChanges {
    output: ZipWriter<Cursor<Vec<u8>>>,
    next: usize,
}

fn malformed(error: zip::result::ZipError) -> Error {
    Error::Malformed(format!("zip: {error}"))
}

impl ArchiveChanges {
    fn new() -> Self {
        Self {
            output: ZipWriter::new(Cursor::new(Vec::new())),
            next: 0,
        }
    }

    fn copy_until(&mut self, archive: &mut Archive<'_>, end: usize) -> Result<()> {
        for index in self.next..end {
            let raw = archive.by_index_raw(index).map_err(malformed)?;
            self.output.raw_copy_file(raw).map_err(malformed)?;
        }
        Ok(())
    }

    fn replace(&mut self, archive: &mut Archive<'_>, index: usize, bytes: &[u8]) -> Result<()> {
        self.copy_until(archive, index)?;
        let entry = archive.by_index_raw(index).map_err(malformed)?;
        package::refuse_vivify_map(entry.name())?;
        self.output
            .start_file(entry.name(), entry.options())
            .map_err(malformed)?;
        self.output
            .write_all(bytes)
            .map_err(|e| Error::Malformed(format!("zip: {e}")))?;
        self.next = index + 1;
        Ok(())
    }

    fn finish(mut self, archive: &mut Archive<'_>) -> Result<Option<Vec<u8>>> {
        if self.next == 0 {
            return Ok(None);
        }
        self.copy_until(archive, archive.len())?;
        let output = self.output.finish().map_err(malformed)?;
        Ok(Some(output.into_inner()))
    }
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
    fn replacing_multiple_members_keeps_all_others_in_order() {
        use std::io::Read;
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["before", "PC", "between", "Android", "after"] {
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(name.as_bytes()).unwrap();
        }
        let bytes = writer.finish().unwrap().into_inner();
        let limits = Limits::default();
        let mut archive = open_archive(&bytes, &limits).unwrap();
        let mut changes = ArchiveChanges::new();
        changes.replace(&mut archive, 1, b"first").unwrap();
        changes.replace(&mut archive, 3, b"second").unwrap();
        let bytes = changes.finish(&mut archive).unwrap().unwrap();
        let mut result = open_archive(&bytes, &limits).unwrap();
        assert_eq!(result.len(), 5);
        for (i, expected) in ["before", "first", "between", "second", "after"]
            .iter()
            .enumerate()
        {
            let mut member = result.by_index(i).unwrap();
            assert_eq!(member.name(), archive.by_index(i).unwrap().name());
            let mut text = String::new();
            member.read_to_string(&mut text).unwrap();
            assert_eq!(text, *expected);
        }
    }

    #[test]
    fn refuses_to_change_a_bundle_of_a_vivify_map() {
        let path = "bundleWindows2019.vivify";
        let run = |path: &str, new: Option<&[u8]>| {
            let bytes = archive(path);
            let mut archive = open_archive(&bytes, &Limits::default())?;
            let mut changes = ArchiveChanges::new();
            if let Some(new) = new {
                changes.replace(&mut archive, 0, new)?;
            }
            changes.finish(&mut archive)
        };
        assert!(matches!(
            run(path, Some(b"new")),
            Err(Error::Unsupported(why)) if why.contains("Vivify map")
        ));
        assert!(run(path, None).unwrap().is_none());
        assert!(run("saber_pc", Some(b"new")).unwrap().is_some());
    }
}
