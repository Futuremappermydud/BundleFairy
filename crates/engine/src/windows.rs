//! Turns a Quest bundle into a Windows one, for assets that have no other.

use std::collections::BTreeMap;

use bundle_fairy_core::{Error, Limits, Pipeline, Platform, Report, Result, StereoMode};
use bundle_fairy_unity::{BuildTarget, Bundle, SerializedFile};

use crate::{
    convert::{IS_SERIALIZED, compression},
    d3d11,
    data::{self, Resources},
    shader_object::D3D11,
    urp,
};

const GLES3: u64 = 9;
/// Unity's number for 64-bit Windows, which every PC bundle in the corpus has.
const WINDOWS_64: i32 = 19;

/// Converts a whole bundle. `name` replaces the name that the bundle gives
/// itself.
pub fn convert_bundle(
    bundle: Bundle,
    name: Option<&str>,
    stereo: StereoMode,
    pipeline: Pipeline,
    limits: &Limits,
    report: &mut Report,
) -> Result<Vec<u8>> {
    let mut rebuilt = BTreeMap::new();
    let mut resources = Resources::default();
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != BuildTarget::Android {
            return Err(Error::Unsupported("bundle mixes platforms".into()));
        }
        if pipeline == Pipeline::BuiltIn {
            urp::convert_to_built_in(&mut file, GLES3, limits, &mut report.entries)?;
        }
        d3d11::convert_shaders(&mut file, stereo, limits, &mut report.entries)?;
        if pipeline == Pipeline::Universal {
            urp::convert_shaders(&mut file, D3D11, limits, &mut report.entries)?;
        }
        data::convert(
            &mut file,
            &bundle,
            &mut resources,
            name,
            Platform::Windows,
            limits,
            &mut report.entries,
        )?;
        file.raw_target = WINDOWS_64;
        rebuilt.insert(entry.path.clone(), file.write_parts()?);
    }
    rebuilt.extend(resources.files);
    let output = bundle.write_replacing(compression(name), rebuilt)?;
    let verify = bundle.reparse(&output, limits)?;
    check(&verify, pipeline, limits)?;
    Ok(output)
}

/// Reads a finished bundle back.
fn check(bundle: &Bundle, pipeline: Pipeline, limits: &Limits) -> Result<()> {
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != BuildTarget::Windows {
            return Err(Error::Malformed("converted bundle did not verify".into()));
        }
        d3d11::check_shaders(&file, limits)?;
        if pipeline == Pipeline::BuiltIn {
            urp::check_built_in(&file, limits)?;
        }
        if pipeline == Pipeline::Universal {
            urp::check_shaders(&file, D3D11, limits)?;
        }
        data::check(&file, bundle, Platform::Windows, limits)?;
    }
    Ok(())
}
