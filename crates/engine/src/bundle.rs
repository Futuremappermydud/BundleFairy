//! Carries out a plan on a whole bundle, and reads the result back.

use std::collections::BTreeMap;

use bundle_fairy_core::{Error, Limits, Platform, Report, Result};
use bundle_fairy_unity::{BuildTarget, Bundle, Compression, FileParts, SerializedFile};

use crate::{
    convert::IS_SERIALIZED,
    data::Resources,
    inspect::platform,
    plan::{Plan, Work, api},
};

/// Unity's number for 64-bit Windows, which every PC bundle in the corpus has.
const WINDOWS_64: i32 = 19;

/// Converts a bundle for another platform. `name` replaces the name that the
/// bundle gives itself. Returns the verified bundle too, so that the packager
/// can reuse its allocation for the archive.
pub fn convert(
    bundle: Bundle,
    plan: &Plan,
    name: Option<&str>,
    limits: &Limits,
    report: &mut Report,
) -> Result<(Vec<u8>, Bundle)> {
    // It gets a new name only inside a ZIP. Searching harder for LZ4 matches
    // there can make the deflated ZIP larger.
    let compression = match name {
        Some(_) => Compression::Lz4,
        None => Compression::Lz4Dense,
    };
    let rebuilt = rebuild(&bundle, plan, name, limits, report)?;
    let output = bundle.write_replacing(compression, rebuilt)?;
    let verified = check(bundle, &output, plan, limits)?;
    Ok((output, verified))
}

/// Changes a bundle already on the right platform. Returns no bytes if the
/// original ones suit the target.
pub fn update(
    bundle: Bundle,
    plan: &Plan,
    compression: Compression,
    limits: &Limits,
    report: &mut Report,
) -> Result<(Option<Vec<u8>>, Bundle)> {
    let rebuilt = rebuild(&bundle, plan, None, limits, report)?;
    if rebuilt.is_empty() {
        return Ok((None, bundle));
    }
    let output = bundle.write_replacing(compression, rebuilt)?;
    let verified = check(bundle, &output, plan, limits)?;
    Ok((Some(output), verified))
}

/// The files that the plan changes, by path.
fn rebuild<'a>(
    bundle: &'a Bundle,
    plan: &Plan,
    name: Option<&str>,
    limits: &Limits,
    report: &mut Report,
) -> Result<BTreeMap<String, FileParts<'a>>> {
    let mut rebuilt = BTreeMap::new();
    let mut work = Work {
        bundle,
        resources: Resources::default(),
        name,
        limits,
        entries: &mut report.entries,
    };
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if platform(file.target()) != Some(plan.from) {
            return Err(Error::Unsupported("bundle mixes platforms".into()));
        }
        let mut changed = plan.from != plan.to;
        let mut api = api(plan.from);
        for step in &plan.steps {
            changed |= step.apply(&mut file, api, &mut work)?;
            api = step.api_after(api);
        }
        if plan.from != plan.to {
            file.raw_target = match plan.to {
                Platform::Windows => WINDOWS_64,
                Platform::Android => BuildTarget::ANDROID,
            };
        }
        if changed {
            rebuilt.insert(entry.path.clone(), file.write_parts()?);
        }
    }
    rebuilt.extend(work.resources.files);
    Ok(rebuilt)
}

/// Reads finished bytes back, into the storage of the bundle they came from.
fn check(source: Bundle, output: &[u8], plan: &Plan, limits: &Limits) -> Result<Bundle> {
    let bundle = source.reparse(output, limits)?;
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let mut file = SerializedFile::parse(bundle.contents(entry), limits)?;
        if platform(file.target()) != Some(plan.to) {
            return Err(Error::Malformed("converted bundle did not verify".into()));
        }
        for step in &plan.steps {
            step.check(&mut file, api(plan.to), &bundle, limits)?;
        }
    }
    Ok(bundle)
}
