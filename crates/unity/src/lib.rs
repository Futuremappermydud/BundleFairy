//! Reads Unity's `UnityFS` bundles and the serialized files inside them.

mod bundle;
mod reader;
mod serialized;

pub use bundle::{Bundle, BundleFile};
pub use serialized::{BuildTarget, SerializedHeader};
