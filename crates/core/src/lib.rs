//! Vocabulary shared by every BundleFairy crate. No I/O and no format knowledge.

mod error;
mod limits;
mod profile;
mod report;

pub use error::{Error, Result};
pub use limits::Limits;
pub use profile::{GraphicsApi, Pipeline, Platform, StereoMode, TargetProfile};
pub use report::{Fidelity, Report, ReportEntry};

/// Bump whenever the same input could convert to different output.
///
/// Hosts compare this with the revision stored beside a generated asset to
/// decide whether to regenerate it. It is part of every cache key.
pub const TRANSLATOR_REVISION: u32 = 46;
