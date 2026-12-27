use std::{
    collections::BTreeMap,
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

/// Packs a bundle with LZMA, to make it smaller to share. Its content stays
/// the same. `.whacker` archives are not bundles and are refused.
pub fn pack_lzma(input: &[u8], limits: &Limits) -> Result<Vec<u8>> {
    if !input.starts_with(Bundle::MAGIC) {
        return Err(Error::Unsupported("LZMA for anything but a bundle".into()));
    }
    Bundle::parse(input, limits)?.write(Compression::Lzma)
}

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
            (Platform::Windows, Some(Platform::Windows))
            | (Platform::Android, Some(Platform::Android)) => {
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
    let mut archive = open_archive(input, limits)?;
    let mut changes = ArchiveChanges::new();
    let matches = |info: &crate::BundleInfo| info.platform == Some(target.platform);
    let found = inspect_archive(&mut archive, limits, |archive, index, info, bundle| {
        if !matches(info) {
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
        let mut changed = false;
        if target.pipeline == Pipeline::BuiltIn {
            changed |= urp::convert_to_built_in(&mut file, api, limits, &mut report.entries)?;
        }
        if platform == BuildTarget::Windows {
            changed |=
                stereo::convert_shaders(&mut file, limits, &mut report.entries, target.stereo)?;
        }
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
            if target.pipeline == Pipeline::BuiltIn {
                urp::check_built_in(&file, limits)?;
            }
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
    use bundle_fairy_unity::{SerializedType, Value};
    use zip::write::SimpleFileOptions;

    use super::*;
    use crate::shader_object::SHADER_CLASS;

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

    /// A bundle for one platform with one shader, which has a SubShader for each
    /// of `pipelines`. An empty name leaves out the `RenderPipeline` tag.
    fn shader_bundle(target: i32, pipelines: &[&str]) -> Vec<u8> {
        const ALIGN: u32 = 0x4000;
        const ARRAY: u8 = 1;
        // An empty file of format 21, and then the shader.
        let metadata = [
            &b"2019.3.15f1\0"[..],
            &target.to_le_bytes(),
            &[1],
            &[0; 5 * 4],
            &[0],
        ]
        .concat();
        let size = 20 + metadata.len() as u32;
        let mut bytes = [metadata.len() as u32, size, 21, size]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect::<Vec<_>>();
        bytes.extend([0; 4]);
        bytes.extend(metadata);
        let mut file = SerializedFile::parse(&bytes, &Limits::default()).unwrap();

        let mut rows = vec![
            (0, "Shader", "Base", -1, 0, 0, 1),
            (1, "SerializedShader", "m_ParsedForm", -1, 0, 0, 1),
        ];
        let text = |level: u8, name: &'static str| {
            [
                (level, "string", name, -1, ALIGN, 0, 1),
                (level + 1, "Array", "Array", -1, ALIGN, ARRAY, 1),
                (level + 2, "int", "size", 4, 0, 0, 1),
                (level + 2, "char", "data", 1, 0, 0, 1),
            ]
        };
        rows.extend(text(2, "m_Name"));
        rows.extend([
            (2, "vector", "m_SubShaders", -1, 0, 0, 1),
            (3, "Array", "Array", -1, 0, ARRAY, 1),
            (4, "int", "size", 4, 0, 0, 1),
            (4, "SerializedSubShader", "data", -1, 0, 0, 1),
            (5, "vector", "m_Passes", -1, 0, 0, 1),
            (6, "Array", "Array", -1, 0, ARRAY, 1),
            (7, "int", "size", 4, 0, 0, 1),
            (7, "int", "data", 4, 0, 0, 1),
            (5, "SerializedTagMap", "m_Tags", -1, 0, 0, 1),
            (6, "map", "tags", -1, 0, 0, 1),
            (7, "Array", "Array", -1, 0, ARRAY, 1),
            (8, "int", "size", 4, 0, 0, 1),
            (8, "pair", "data", -1, 0, 0, 1),
        ]);
        rows.extend(text(9, "first"));
        rows.extend(text(9, "second"));
        let kind = file
            .add_type(SerializedType {
                class_id: SHADER_CLASS,
                is_stripped: false,
                script_type_index: -1,
                script_id: None,
                type_hash: [0; 16],
                tree: Some(SerializedFile::build_type_tree(&rows).unwrap()),
                dependencies: Vec::new(),
                ref_name: None,
            })
            .unwrap();
        let fields = |fields: Vec<(&str, Value)>| {
            Value::Struct(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
        };
        let sub_shader = |pipeline: &&str| {
            let tag = (!pipeline.is_empty()).then(|| {
                (
                    Value::String("RenderPipeline".into()),
                    Value::String((*pipeline).into()),
                )
            });
            fields(vec![
                ("m_Passes", Value::Array(Vec::new())),
                (
                    "m_Tags",
                    fields(vec![("tags", Value::Map(tag.into_iter().collect()))]),
                ),
            ])
        };
        let form = fields(vec![
            ("m_Name", Value::String("Test/Glow".into())),
            (
                "m_SubShaders",
                Value::Array(pipelines.iter().map(sub_shader).collect()),
            ),
        ]);
        file.add_value(1, kind, &fields(vec![("m_ParsedForm", form)]))
            .unwrap();
        let contents = file.write().unwrap();

        // One uncompressed block with one file.
        let length = contents.len() as u32;
        let mut lists = vec![0; 16];
        lists.extend([1, length, length].into_iter().flat_map(u32::to_be_bytes));
        lists.extend([0, 0, 0, 0, 0, 1]);
        lists.extend([0; 8]);
        lists.extend(u64::from(length).to_be_bytes());
        lists.extend(IS_SERIALIZED.to_be_bytes());
        lists.extend(b"CAB-test\0");
        let mut bundle = [Bundle::MAGIC, &[0, 0, 0, 6], b"5.x.x\0", b"2019.3.15f1\0"].concat();
        let size = bundle.len() + 20 + lists.len() + contents.len();
        bundle.extend((size as u64).to_be_bytes());
        let lengths = [lists.len() as u32, lists.len() as u32, 0x40];
        bundle.extend(lengths.into_iter().flat_map(u32::to_be_bytes));
        bundle.extend(lists);
        bundle.extend(contents);
        bundle
    }

    /// A `.whacker` with one bundle.
    fn whacker(path: &str, bundle: &[u8]) -> Vec<u8> {
        let mut output = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in [(path, bundle), ("package.json", b"{}")] {
            output
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            output.write_all(bytes).unwrap();
        }
        output.finish().unwrap().into_inner()
    }

    #[test]
    fn shaderlab_lists_the_same_shader_in_an_archive() {
        let bundle = shader_bundle(WINDOWS, &["UniversalPipeline", ""]);
        let limits = Limits::default();
        let listing = crate::export_shaderlab(&bundle, &limits).unwrap();
        assert!(listing.contains(r#"Shader "Test/Glow" {"#));
        assert!(listing.contains(r#"Tags { "RenderPipeline"="UniversalPipeline" }"#));
        assert_eq!(listing.matches("SubShader {").count(), 2);
        let archive = whacker("windows.bundle", &bundle);
        assert_eq!(
            crate::export_shaderlab(&archive, &limits).unwrap(),
            format!("// Archive member \"windows.bundle\"\n{listing}")
        );
    }

    const WINDOWS: i32 = 19;
    const BUILT_IN: [&str; 3] = ["pc-birp-sp", "pc-birp-spi", "quest-birp-multiview"];

    fn run(input: &[u8], target: &str) -> Result<Conversion> {
        convert(
            input,
            TargetProfile::by_id(target).unwrap(),
            &Limits::default(),
        )
    }

    /// Shaders whose SubShaders only target an unsupported render pipeline
    /// (such as HDRP) are still refused for the built-in pipeline, while URP
    /// shaders are converted to built-in.
    #[test]
    fn converts_urp_and_refuses_other_pipelines_for_built_in() {
        for platform in [WINDOWS, BuildTarget::ANDROID] {
            let hdrp = shader_bundle(platform, &["HDRenderPipeline"]);
            let path = if platform == WINDOWS {
                "a_pc"
            } else {
                "a_android"
            };
            for input in [&hdrp, &whacker(path, &hdrp)] {
                for target in BUILT_IN {
                    let result = run(input, target).map(|output| output.report);
                    assert!(
                        matches!(&result, Err(Error::Unsupported(why))
                            if why.contains("Test/Glow") && why.contains("HDRenderPipeline")),
                        "from {platform} to {target}: {result:?}"
                    );
                }
            }
        }
        for (platform, targets) in [
            (WINDOWS, &BUILT_IN[..2]),
            (BuildTarget::ANDROID, &BUILT_IN[2..]),
        ] {
            let urp_bundle = shader_bundle(platform, &["UniversalPipeline"]);
            for target in targets {
                let converted = run(&urp_bundle, target).unwrap();
                assert_ne!(converted.bytes, urp_bundle);
                let listing =
                    crate::export_shaderlab(&converted.bytes, &Limits::default()).unwrap();
                assert!(!listing.contains("UniversalPipeline"), "{listing}");
                // Converting a second time is a no-op.
                let again = run(&converted.bytes, target).unwrap();
                assert_eq!(again.bytes, converted.bytes);
            }
        }
    }

    #[test]
    fn keeps_shaders_that_the_built_in_pipeline_can_draw() {
        for pipelines in [&[""][..], &["UniversalPipeline", ""], &[]] {
            for (platform, targets) in [
                (WINDOWS, &BUILT_IN[..2]),
                (BuildTarget::ANDROID, &BUILT_IN[2..]),
            ] {
                let bundle = shader_bundle(platform, pipelines);
                for target in targets {
                    assert_eq!(run(&bundle, target).unwrap().bytes, bundle, "{pipelines:?}");
                }
            }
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
