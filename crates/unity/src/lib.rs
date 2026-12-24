//! Reads and writes Unity's `UnityFS` bundles and the serialized files inside them.

mod bundle;
mod reader;
mod serialized;

pub use bundle::{Bundle, BundleFile, Compression};
pub use serialized::{BuildTarget, SerializedHeader};
