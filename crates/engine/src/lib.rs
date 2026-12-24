//! BundleFairy's public Rust API: bytes in, bytes and a report out.
//!
//! This crate does no file, network or thread work. Heads own all of that.

mod inspect;

pub use bundle_fairy_core::{
    Error, Fidelity, GraphicsApi, Limits, Pipeline, Platform, Report, ReportEntry, Result,
    StereoMode, TRANSLATOR_REVISION, TargetProfile,
};
pub use inspect::{BundleInfo, Container, Inspection, inspect};

use sha2::{Digest, Sha256};

#[derive(Debug)]
pub struct Conversion {
    pub bytes: Vec<u8>,
    pub report: Report,
}

/// Converts an asset for `target`.
///
/// No conversion route exists yet: valid input gives [`Error::Unsupported`].
pub fn convert(input: &[u8], target: &TargetProfile, limits: &Limits) -> Result<Conversion> {
    inspect(input, limits)?;
    Err(Error::Unsupported(format!(
        "conversion to {} is not implemented yet",
        target.id
    )))
}

/// Names a conversion result. Equal keys mean interchangeable output.
pub fn cache_key(input: &[u8], target: &TargetProfile) -> String {
    let mut hash = Sha256::new();
    hash.update(TRANSLATOR_REVISION.to_le_bytes());
    hash.update(target.id.as_bytes());
    hash.update([0]);
    hash.update(input);
    format!("{:x}", hash.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_depends_on_input_and_target() {
        let [a, b, ..] = TargetProfile::ALL else {
            panic!("expected two profiles")
        };
        assert_eq!(cache_key(b"x", a), cache_key(b"x", a));
        assert_ne!(cache_key(b"x", a), cache_key(b"x", b));
        assert_ne!(cache_key(b"x", a), cache_key(b"y", a));
    }
}
