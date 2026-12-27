//! Makes `.whacker` archives: from a `.saber`, or from a `.whacker` that lacks
//! its Quest bundle.

use std::{
    collections::BTreeMap,
    io::{Cursor, Write},
};

use bundle_fairy_core::{
    Error, Fidelity, Limits, Pipeline, Report, ReportEntry, Result, StereoMode,
};
use bundle_fairy_unity::{BuildTarget, Bundle, Compression, SerializedFile, Value};
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{
    android,
    convert::IS_SERIALIZED,
    data,
    inspect::read_entry,
    whacker::{self, TextureReference},
    windows,
};

const MANIFEST: &str = "package.json";
const THUMBNAIL: &str = "thumbnail.png";
const ASSET_BUNDLE: i32 = 142;

fn holds_saber(file: &SerializedFile, limits: &Limits) -> Result<bool> {
    for object in &file.objects {
        if file.object_type(object)?.class_id == ASSET_BUNDLE {
            let value = file.read_object(object, limits)?;
            let container = value.field("m_Container")?.as_map().unwrap_or_default();
            let mut paths = container.iter().filter_map(|(path, _)| path.as_str());
            return Ok(paths.any(|path| path == whacker::SABER));
        }
    }
    Ok(false)
}

/// Maps a saber to a whacker. Other assets stay bare bundles.
pub fn to_quest(
    bundle: Bundle,
    depth: &std::collections::BTreeSet<String>,
    pipeline: Pipeline,
    limits: &Limits,
    report: &mut Report,
) -> Result<Vec<u8>> {
    let mut mapped = None;
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != BuildTarget::Windows || !holds_saber(&file, limits)? {
            continue;
        }
        let mut descriptor = whacker::map_saber(&mut file, limits, &mut report.entries)?;
        let thumbnail = match descriptor.cover_image {
            Some(cover) => match thumbnail(&bundle, &file, cover, limits) {
                Ok(png) => Some(png),
                Err(Error::Unsupported(why)) => {
                    report.entries.push(ReportEntry {
                        kind: "descriptor".into(),
                        name: "CoverImage".into(),
                        fidelity: Fidelity::Dropped,
                        note: Some(why),
                    });
                    descriptor.cover_image = None;
                    None
                }
                Err(error) => return Err(error),
            },
            None => None,
        };
        let base = file_name(&descriptor.name);
        let names = [format!("{base}_pc"), format!("{base}_android")];
        rename(&mut file, &names[0], limits)?;
        mapped = Some((
            entry.path.clone(),
            file.write_parts()?,
            descriptor,
            thumbnail,
            names,
        ));
        break;
    }
    let Some((path, bytes, descriptor, thumbnail, [pc_name, android_name])) = mapped else {
        return Ok(android::convert_bundle(bundle, None, pipeline, limits, report, depth)?.0);
    };
    let pc = bundle.write_replacing(Compression::Lz4, BTreeMap::from([(path, bytes)]))?;
    let checked = bundle.reparse(&pc, limits)?;
    let (android, verified) = android::convert_bundle(
        checked,
        Some(&android_name),
        pipeline,
        limits,
        report,
        depth,
    )?;
    let manifest = whacker::package_json(&descriptor, &pc_name, &android_name)?;

    // Verification is finished. Its unpacked bytes can now hold the ZIP.
    let mut output = ZipWriter::new(Cursor::new(verified.into_buffer()));
    add(&mut output, &pc_name, &pc)?;
    drop(pc);
    add(&mut output, &android_name, &android)?;
    drop(android);
    add(&mut output, MANIFEST, manifest.as_bytes())?;
    if let Some(png) = thumbnail {
        add(&mut output, THUMBNAIL, &png)?;
    }
    let mut bytes = output.finish().map_err(malformed)?.into_inner();
    bytes.shrink_to_fit();
    Ok(bytes)
}

/// Adds a Quest bundle to an archive that only has the PC one at `pc_path`.
pub fn add_android(
    input: &[u8],
    pc_path: &str,
    pipeline: Pipeline,
    limits: &Limits,
    report: &mut Report,
) -> Result<Vec<u8>> {
    add_half(
        input,
        pc_path,
        ["_pc", "_android"],
        "androidFileName",
        limits,
        |pc, name| {
            android::convert_bundle(
                Bundle::parse(pc, limits)?,
                Some(name),
                pipeline,
                limits,
                report,
                &Default::default(),
            )
            .map(|(bytes, _)| bytes)
        },
    )
}

/// Adds a PC bundle to an archive that only has the Quest one at `quest_path`.
pub fn add_windows(
    input: &[u8],
    quest_path: &str,
    stereo: StereoMode,
    pipeline: Pipeline,
    limits: &Limits,
    report: &mut Report,
) -> Result<Vec<u8>> {
    let suffixes = ["_android", "_pc"];
    add_half(
        input,
        quest_path,
        suffixes,
        "pcFileName",
        limits,
        |quest, name| {
            windows::convert_bundle(
                Bundle::parse(quest, limits)?,
                Some(name),
                stereo,
                pipeline,
                limits,
                report,
            )
        },
    )
}

/// Refuses to change or add to the bundles of a Vivify map. Its `Info.dat` holds
/// a CRC of each one, and Vivify does not load a bundle that differs.
pub fn refuse_vivify_map(path: &str) -> Result<()> {
    if path.to_ascii_lowercase().ends_with(".vivify") {
        return Err(Error::Unsupported(
            "changing the bundles of a Vivify map, because its Info.dat holds their CRCs; \
             convert a bundle by itself instead"
                .into(),
        ));
    }
    Ok(())
}

/// Makes the missing half of an archive from the one at `path`. The new name
/// swaps one suffix for the other and goes in `field` of the manifest.
fn add_half(
    input: &[u8],
    path: &str,
    [old_suffix, new_suffix]: [&str; 2],
    field: &str,
    limits: &Limits,
    convert: impl FnOnce(&[u8], &str) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    refuse_vivify_map(path)?;
    let mut archive = ZipArchive::new(Cursor::new(input)).map_err(malformed)?;
    if archive.index_for_name(MANIFEST).is_none() {
        return Err(Error::Unsupported(format!("archive has no {MANIFEST}")));
    }
    let mut read = |name: &str| {
        let mut entry = archive.by_name(name).map_err(malformed)?;
        read_entry(&mut entry, limits.max_unpacked_bytes)
    };
    let source = read(path)?;
    let manifest = read(MANIFEST)?;
    let mut manifest: serde_json::Value = serde_json::from_slice(&manifest)
        .map_err(|error| Error::Malformed(format!("{MANIFEST}: {error}")))?;
    let fields = manifest
        .as_object_mut()
        .ok_or_else(|| Error::Malformed(format!("{MANIFEST} is not an object")))?;
    let name = format!(
        "{}{new_suffix}",
        path.strip_suffix(old_suffix).unwrap_or(path)
    );
    if archive.index_for_name(&name).is_some() {
        return Err(Error::Unsupported(format!("{name} is not a bundle")));
    }
    fields.insert(field.into(), name.clone().into());
    let manifest = serde_json::to_string_pretty(&manifest)
        .map_err(|error| Error::Malformed(format!("{MANIFEST}: {error}")))?;
    // The bundle's own name has no folder.
    let own = name.rsplit('/').next().unwrap_or(&name);
    let converted = convert(&source, own)?;

    let mut output = ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(malformed)?;
        if entry.name() != MANIFEST {
            output.raw_copy_file(entry).map_err(malformed)?;
        }
    }
    add(&mut output, &name, &converted)?;
    add(&mut output, MANIFEST, manifest.as_bytes())?;
    Ok(output.finish().map_err(malformed)?.into_inner())
}

fn malformed(error: zip::result::ZipError) -> Error {
    Error::Malformed(format!("zip: {error}"))
}

fn add(output: &mut ZipWriter<Cursor<Vec<u8>>>, name: &str, bytes: &[u8]) -> Result<()> {
    // A fixed time keeps the output the same from run to run.
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::default());
    output.start_file(name, options).map_err(malformed)?;
    output
        .write_all(bytes)
        .map_err(|error| Error::Malformed(format!("zip: {error}")))
}

/// A lower-case name for the bundles that is safe as a file name anywhere.
fn file_name(name: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || " -_()".contains(c);
    let name: String = name
        .chars()
        .filter(|c| safe(*c))
        .take(64)
        .collect::<String>()
        .to_lowercase();
    match name.trim() {
        "" => "saber".into(),
        name => name.into(),
    }
}

fn rename(file: &mut SerializedFile, name: &str, limits: &Limits) -> Result<()> {
    for object in file.objects.clone() {
        if file.object_type(&object)?.class_id == ASSET_BUNDLE {
            let mut value = file.read_object(&object, limits)?;
            for field in ["m_Name", "m_AssetBundleName"] {
                *value.field_mut(field)? = Value::String(name.as_bytes().to_vec());
            }
            file.replace_object(object.path_id, &value)?;
        }
    }
    Ok(())
}

/// Writes a texture as PNG.
fn thumbnail(
    bundle: &Bundle,
    file: &SerializedFile,
    cover: TextureReference,
    limits: &Limits,
) -> Result<Vec<u8>> {
    let object = file
        .object(cover.path_id)
        .ok_or_else(|| Error::Malformed("no cover texture".into()))?;
    let value = file.read_object(object, limits)?;
    let (pixels, width, height) = data::pixels(&value, bundle, limits)?;
    let mut bytes = Vec::with_capacity(pixels.len() * 4);
    // Unity stores the bottom row first.
    for row in pixels.chunks_exact(width as usize).rev() {
        bytes.extend_from_slice(row.as_flattened());
    }
    let mut output = Vec::new();
    let mut encoder = png::Encoder::new(&mut output, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let write = |encoder: png::Encoder<&mut Vec<u8>>| {
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&bytes)?;
        writer.finish()
    };
    write(encoder).map_err(|error| Error::Malformed(format!("cover image: {error}")))?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tries to add a second bundle to an archive that only has the one at `path`.
    fn add_to_archive_with(path: &str) -> Result<Vec<u8>> {
        let mut input = ZipWriter::new(Cursor::new(Vec::new()));
        add(&mut input, path, b"bundle").unwrap();
        let input = input.finish().unwrap().into_inner();
        let suffixes = ["_pc", "_android"];
        let limits = Limits::default();
        add_half(&input, path, suffixes, "field", &limits, |_, _| {
            Ok(b"new".to_vec())
        })
    }

    #[test]
    fn needs_a_manifest_to_add_a_bundle() {
        assert!(matches!(
            add_to_archive_with("saber_pc"),
            Err(Error::Unsupported(why)) if why.contains(MANIFEST)
        ));
    }

    #[test]
    fn refuses_to_add_a_bundle_to_a_vivify_map() {
        assert!(matches!(
            add_to_archive_with("bundleWindows2019.vivify"),
            Err(Error::Unsupported(why)) if why.contains("Vivify map")
        ));
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(
            file_name("JCKIE - Bamboo (Trans)"),
            "jckie - bamboo (trans)"
        );
        assert_eq!(file_name("../..\\C:évil\n"), "cvil");
        assert_eq!(file_name("剣"), "saber");
    }
}
