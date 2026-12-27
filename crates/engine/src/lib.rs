//! BundleFairy's public Rust API: bytes in, bytes and a report out.
//!
//! This crate does no file, network or thread work. Heads own all of that.

mod android;
mod array_asset;
mod bump;
mod convert;
mod d3d11;
mod data;
mod inspect;
mod multiview;
mod package;
mod shader_object;
mod stereo;
mod urp;
mod whacker;
mod windows;

pub use bundle_fairy_core::{
    Error, Fidelity, GraphicsApi, Limits, Pipeline, Platform, Report, ReportEntry, Result,
    StereoMode, TRANSLATOR_REVISION, TargetProfile,
};
pub use convert::{convert, convert_with_depth};
pub use inspect::{BundleInfo, Container, Inspection, inspect};
#[doc(hidden)]
pub use shader_object::{Blob as ShaderBlob, PlayerBlob, stage_variants};
pub use stereo::d3d11_variants;

use sha2::{Digest, Sha256};

#[derive(Debug)]
pub struct Conversion {
    pub bytes: Vec<u8>,
    pub report: Report,
}

/// Names a conversion result. Equal keys mean interchangeable output.
pub fn cache_key(input: &[u8], target: &TargetProfile) -> String {
    cache_key_with_depth(input, target, &Default::default())
}

/// Include caller-supplied device-depth bindings in cache identity.
pub fn cache_key_with_depth(
    input: &[u8],
    target: &TargetProfile,
    depth: &std::collections::BTreeSet<String>,
) -> String {
    let mut hash = Sha256::new();
    hash.update(TRANSLATOR_REVISION.to_le_bytes());
    hash.update(target.id.as_bytes());
    hash.update([0]);
    hash.update((depth.len() as u64).to_le_bytes());
    for name in depth {
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
    }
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
        assert_ne!(
            cache_key(b"x", a),
            cache_key_with_depth(b"x", a, &["_DeviceZ".into()].into())
        );
    }
}
