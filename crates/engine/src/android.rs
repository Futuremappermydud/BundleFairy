//! Turns a Windows bundle into an Android one for Quest.

use std::collections::BTreeMap;

use bundle_fairy_core::{Error, Limits, Pipeline, Platform, Report, Result};
use bundle_fairy_unity::{BuildTarget, Bundle, SerializedFile};

use crate::{
    convert::{IS_SERIALIZED, compression},
    data::{self, Resources},
    multiview,
    shader_object::D3D11,
    urp,
};

const GLES3: u64 = 9;

/// Converts a whole bundle. `name` replaces the name that the bundle gives
/// itself. Return the verified bundle too so the packager can reuse
/// its allocation for the archive.
pub fn convert_bundle(
    bundle: Bundle,
    name: Option<&str>,
    pipeline: Pipeline,
    limits: &Limits,
    report: &mut Report,
) -> Result<(Vec<u8>, Bundle)> {
    let mut rebuilt = BTreeMap::new();
    let mut resources = Resources::default();
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != BuildTarget::Windows {
            return Err(Error::Unsupported("bundle mixes platforms".into()));
        }
        if pipeline == Pipeline::BuiltIn {
            urp::convert_to_built_in(&mut file, D3D11, limits, &mut report.entries)?;
        }
        multiview::convert_shaders(&mut file, limits, &mut report.entries)?;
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
        if pipeline == Pipeline::BuiltIn {
            urp::check_built_in(&file, limits)?;
        }
        if pipeline == Pipeline::Universal {
            urp::check_shaders(&file, GLES3, limits)?;
        }
        data::check(&file, bundle, Platform::Android, limits)?;
    }
    Ok(())
}
