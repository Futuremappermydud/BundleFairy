//! Turns a Windows bundle into an Android one for Quest.

use std::collections::BTreeMap;

use bundle_fairy_core::{Error, Limits, Pipeline, Platform, Report, Result};
use bundle_fairy_unity::{BuildTarget, Bundle, SerializedFile};

use crate::{
    bump::BumpDefaults,
    convert::{IS_SERIALIZED, compression},
    data::{self, Resources},
    multiview, urp,
};

const GLES3: u64 = 9;
const MATERIAL: i32 = 21;

/// Converts a whole bundle. `name` replaces the name that the bundle gives
/// itself. Return the verified bundle too so the packager can reuse
/// its allocation for the archive.
pub fn convert_bundle(
    bundle: Bundle,
    name: Option<&str>,
    pipeline: Pipeline,
    limits: &Limits,
    report: &mut Report,
    depth: &std::collections::BTreeSet<String>,
) -> Result<(Vec<u8>, Bundle)> {
    let closed = pipeline == Pipeline::BuiltIn
        && bundle
            .files
            .iter()
            .filter(|f| f.flags & IS_SERIALIZED != 0)
            .count()
            == 1;
    let mut rebuilt = BTreeMap::new();
    let mut resources = Resources::for_android(pipeline);
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != BuildTarget::Windows {
            return Err(Error::Unsupported("bundle mixes platforms".into()));
        }
        // Path IDs are local to one serialized file. The host supplies the
        // actual D3D11 default texture when loading a converted BiRP material.
        let mut defaults = (pipeline == Pipeline::BuiltIn).then(BumpDefaults::default);
        let (ordinary, point_shaders) = multiview::convert_shaders(
            &mut file,
            limits,
            &mut report.entries,
            defaults.as_mut(),
            closed.then_some(&bundle),
            depth,
        )?;
        if let Some(defaults) = defaults {
            // Apply all changes to the same material before serializing it.
            for index in 0..file.objects.len() {
                let object = file
                    .objects
                    .get(index)
                    .ok_or_else(|| Error::Malformed("missing object".into()))?;
                if file.object_type(object)?.class_id != MATERIAL {
                    continue;
                }
                let mut material = file.read_object(object, limits)?;
                let cleared = material
                    .get_mut("stringTagMap")
                    .is_some_and(|tags| multiview::set_camera_depth_tag(tags, false));
                let marked = defaults.mark_material(&mut material, &mut report.entries);
                let changed =
                    multiview::instancing::apply(&ordinary, &mut material, &mut report.entries);
                if cleared || marked || changed {
                    file.replace_object(object.path_id, &material)?;
                }
            }
        }
        if pipeline == Pipeline::Universal {
            urp::convert_shaders(&mut file, GLES3, limits, &mut report.entries)?;
        }
        data::convert(
            &mut file,
            &bundle,
            &mut resources,
            name,
            Platform::Android,
            limits,
            &mut report.entries,
        )?;
        // Keep the rebuilt vertex stream shared with the original mesh.
        if !point_shaders.is_empty() {
            multiview::point_mesh::apply(&mut file, &point_shaders, limits, &mut report.entries)?;
        }
        file.raw_target = BuildTarget::ANDROID;
        rebuilt.insert(entry.path.clone(), file.write_parts()?);
    }
    rebuilt.extend(resources.files);
    let output = bundle.write_replacing(compression(name), rebuilt)?;
    let verify = bundle.reparse(&output, limits)?;
    check(&verify, pipeline, limits)?;
    Ok((output, verify))
}

/// Reads a finished bundle back.
fn check(bundle: &Bundle, pipeline: Pipeline, limits: &Limits) -> Result<()> {
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != BuildTarget::Android {
            return Err(Error::Malformed("converted bundle did not verify".into()));
        }
        multiview::check_shaders(&file, limits)?;
        if pipeline == Pipeline::Universal {
            urp::check_shaders(&file, GLES3, limits)?;
        }
        data::check(&file, bundle, Platform::Android, limits)?;
    }
    Ok(())
}
