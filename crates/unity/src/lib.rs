//! Reads and writes Unity's `UnityFS` bundles and the serialized files inside them.

mod bundle;
mod reader;
mod serialized;
mod serialized_file;
mod type_tree;
mod value;
mod wire;

pub use bundle::{Bundle, BundleFile, Compression};
pub use serialized::{BuildTarget, SerializedHeader};
pub use serialized_file::{
    External, Object, RefTypeName, ScriptType, SerializedFile, SerializedType,
};
pub use type_tree::{TypeTree, TypeTreeNode};
pub use value::{Value, read_value, write_value};
pub use wire::Endian;
