//! Turns a Windows bundle into an Android one for Quest.

use bundle_fairy_core::{Error, Limits, Pipeline, Platform, Report, Result};
use bundle_fairy_unity::{BuildTarget, Bundle, Compression, SerializedFile};

use crate::{
    bump::BumpDefaults,
    convert::IS_SERIALIZED,
    data::{self, Resources},
    multiview, urp,
};

const GLES3: u64 = 9;

/// Converts a whole bundle. `name` replaces the name that the bundle gives
/// itself.
pub fn convert_bundle(
    input: &[u8],
    name: Option<&str>,
    pipeline: Pipeline,
    limits: &Limits,
    report: &mut Report,
) -> Result<Vec<u8>> {
    let mut bundle = Bundle::parse(input, limits)?;
    let mut rebuilt = Vec::new();
    let mut resources = Resources::default();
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
        multiview::convert_shaders(&mut file, limits, &mut report.entries, defaults.as_mut())?;
        if let Some(defaults) = defaults {
            defaults.mark_materials(&mut file, limits, &mut report.entries)?;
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
        file.raw_target = BuildTarget::ANDROID;
        rebuilt.push((entry.path.clone(), file.write()?));
    }
    rebuilt.extend(resources.files);
    for (path, bytes) in rebuilt {
        bundle.replace(&path, bytes)?;
    }
    let output = bundle.write(Compression::Lz4)?;
    check(&output, pipeline, limits)?;
    Ok(output)
}

/// Reads a finished bundle back.
fn check(output: &[u8], pipeline: Pipeline, limits: &Limits) -> Result<()> {
    let bundle = Bundle::parse(output, limits)?;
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
        data::check(&file, &bundle, Platform::Android, limits)?;
    }
    Ok(())
}
