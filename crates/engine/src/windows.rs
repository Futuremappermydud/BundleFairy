//! Turns a Quest bundle into a Windows one, for assets that have no other.

use bundle_fairy_core::{Error, Limits, Platform, Report, Result, StereoMode};
use bundle_fairy_unity::{BuildTarget, Bundle, Compression, SerializedFile};

use crate::{
    convert::IS_SERIALIZED,
    d3d11,
    data::{self, Resources},
};

/// Unity's number for 64-bit Windows, which every PC bundle in the corpus has.
const WINDOWS_64: i32 = 19;

/// Converts a whole bundle. `name` replaces the name that the bundle gives
/// itself.
pub fn convert_bundle(
    input: &[u8],
    name: Option<&str>,
    stereo: StereoMode,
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
        if file.target() != BuildTarget::Android {
            return Err(Error::Unsupported("bundle mixes platforms".into()));
        }
        d3d11::convert_shaders(&mut file, stereo, limits, &mut report.entries)?;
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
        rebuilt.push((entry.path.clone(), file.write()?));
    }
    rebuilt.extend(resources.files);
    for (path, bytes) in rebuilt {
        bundle.replace(&path, bytes)?;
    }
    let output = bundle.write(Compression::Lz4)?;
    check(&output, limits)?;
    Ok(output)
}

/// Reads a finished bundle back.
fn check(output: &[u8], limits: &Limits) -> Result<()> {
    let bundle = Bundle::parse(output, limits)?;
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if file.target() != BuildTarget::Windows {
            return Err(Error::Malformed("converted bundle did not verify".into()));
        }
        d3d11::check_shaders(&file, limits)?;
        data::check(&file, &bundle, Platform::Windows, limits)?;
    }
    Ok(())
}
