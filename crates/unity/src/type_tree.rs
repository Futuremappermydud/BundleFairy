use std::{collections::HashMap, sync::Arc};

use bundle_fairy_core::{Error, Result};

use crate::wire::{EndianReader, EndianWriter};

/// Bounds recursion over hostile trees.
const MAX_DEPTH: u8 = 64;
/// Set on a string offset that points into [`COMMON_STRINGS`].
const COMMON: u32 = 1 << 31;
const ALIGN: u32 = 0x4000;
const IS_ARRAY: u8 = 1;

/// Names that Unity leaves out of each file and refers to by byte offset.
/// Unity only ever appends to this table.
const COMMON_STRINGS: &str = "AABB\0AnimationClip\0AnimationCurve\0AnimationState\0Array\0Base\0\
    BitField\0bitset\0bool\0char\0ColorRGBA\0Component\0data\0deque\0double\0dynamic_array\0\
    FastPropertyName\0first\0float\0Font\0GameObject\0Generic Mono\0GradientNEW\0GUID\0GUIStyle\0\
    int\0list\0long long\0map\0Matrix4x4f\0MdFour\0MonoBehaviour\0MonoScript\0m_ByteSize\0\
    m_Curve\0m_EditorClassIdentifier\0m_EditorHideFlags\0m_Enabled\0m_ExtensionPtr\0\
    m_GameObject\0m_Index\0m_IsArray\0m_IsStatic\0m_MetaFlag\0m_Name\0m_ObjectHideFlags\0\
    m_PrefabInternal\0m_PrefabParentObject\0m_Script\0m_StaticEditorFlags\0m_Type\0m_Version\0\
    Object\0pair\0PPtr<Component>\0PPtr<GameObject>\0PPtr<Material>\0PPtr<MonoBehaviour>\0\
    PPtr<MonoScript>\0PPtr<Object>\0PPtr<Prefab>\0PPtr<Sprite>\0PPtr<TextAsset>\0PPtr<Texture>\0\
    PPtr<Texture2D>\0PPtr<Transform>\0Prefab\0Quaternionf\0Rectf\0RectInt\0RectOffset\0second\0\
    set\0short\0size\0SInt16\0SInt32\0SInt64\0SInt8\0staticvector\0string\0TextAsset\0TextMesh\0\
    Texture\0Texture2D\0Transform\0TypelessData\0UInt16\0UInt32\0UInt64\0UInt8\0unsigned int\0\
    unsigned long long\0unsigned short\0vector\0Vector2f\0Vector3f\0Vector4f\0\
    m_ScriptingClassIdentifier\0Gradient\0Type*\0int2_storage\0int3_storage\0BoundsInt\0\
    m_CorrespondingSourceObject\0m_PrefabInstance\0m_PrefabAsset\0FileSize\0Hash128\0\
    RenderingLayerMask\0fixed_array\0EntityId\0LoadableObjectId\0LoadableSceneId\0";

/// Describes the layout of one type's serialized data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTree {
    nodes: Vec<TypeTreeNode>,
    strings: String,
}

/// One field. Nodes are stored depth first, so children follow their parent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TypeTreeNode {
    pub version: u16,
    pub level: u8,
    pub type_flags: u8,
    pub type_name: Arc<str>,
    pub name: Arc<str>,
    /// Size of the data, or -1 if it varies.
    pub byte_size: i32,
    pub index: i32,
    pub meta_flags: u32,
    /// Zero before format 19.
    pub ref_type_hash: u64,
    type_offset: u32,
    name_offset: u32,
    /// Index of the first node after this one's descendants.
    end: usize,
    pub(crate) kind: Kind,
    /// Verified size if the subtree is fixed-width and contains no padding.
    pub(crate) stride: Option<u32>,
}

/// How a node's data is read, decided once from its name and children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Primitive(Primitive),
    /// A count, then that many of the node at index `element`.
    Array {
        element: usize,
    },
    /// An array of single bytes with nothing between them.
    Bytes,
    /// `string`: holds only a [`Kind::Bytes`] node.
    String,
    /// `map`: holds only an array of pairs, whose node is at index `element`.
    Map {
        element: usize,
    },
    /// Any other container that holds only an array, such as `vector`.
    Container,
    Pair,
    Struct,
    /// Managed references, or a leaf of unknown type.
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Primitive {
    Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

impl Primitive {
    fn from_name(name: &str) -> Option<(Self, i32)> {
        Some(match name {
            "bool" => (Self::Bool, 1),
            "SInt8" => (Self::I8, 1),
            "UInt8" | "char" => (Self::U8, 1),
            "SInt16" | "short" => (Self::I16, 2),
            "UInt16" | "unsigned short" => (Self::U16, 2),
            "SInt32" | "int" => (Self::I32, 4),
            "UInt32" | "unsigned int" | "Type*" => (Self::U32, 4),
            "SInt64" | "long long" => (Self::I64, 8),
            "UInt64" | "unsigned long long" | "FileSize" => (Self::U64, 8),
            "float" => (Self::F32, 4),
            "double" => (Self::F64, 8),
            _ => return None,
        })
    }
}

impl TypeTreeNode {
    /// Whether padding to four bytes follows this node's data.
    pub fn is_aligned(&self) -> bool {
        self.meta_flags & ALIGN != 0
    }
}

impl TypeTree {
    /// All nodes, depth first. Empty if the type has no fields recorded.
    pub fn nodes(&self) -> &[TypeTreeNode] {
        &self.nodes
    }

    /// Indices of the direct children of the node at `index`.
    pub fn children(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        let end = self.nodes.get(index).map_or(0, |node| node.end);
        let within = move |next: &usize| *next < end;
        std::iter::successors(Some(index.saturating_add(1)).filter(within), move |child| {
            self.nodes.get(*child).map(|node| node.end).filter(within)
        })
    }

    pub(crate) fn node(&self, index: usize) -> Result<&TypeTreeNode> {
        self.nodes
            .get(index)
            .ok_or_else(|| Error::Unsupported("empty type tree".into()))
    }

    pub(crate) fn parse(reader: &mut EndianReader, format: u32) -> Result<Self> {
        let count = reader.count()?;
        let string_bytes = reader.count()?;
        let node_size = if format >= 19 { 32 } else { 24 };
        let blob = count
            .checked_mul(node_size)
            .ok_or_else(|| Error::Malformed("type tree size overflows".into()))?;
        let mut blob = EndianReader::new(reader.take(blob)?, reader.endian);
        let strings = std::str::from_utf8(reader.take(string_bytes)?)
            .map_err(|_| Error::Malformed("type tree strings are not UTF-8".into()))?;

        let mut names = Names {
            strings,
            seen: HashMap::new(),
        };
        let mut nodes: Vec<TypeTreeNode> = Vec::with_capacity(count);
        // Indices of the previous node and its ancestors.
        let mut open: Vec<usize> = Vec::new();
        for index in 0..count {
            let version = blob.u16()?;
            let level = blob.u8()?;
            let type_flags = blob.u8()?;
            let type_offset = blob.u32()?;
            let name_offset = blob.u32()?;
            let depth = usize::from(level);
            if depth > open.len() || (depth == 0) != (index == 0) {
                return Err(Error::Malformed(format!(
                    "type tree node {index} has level {level}"
                )));
            }
            if level > MAX_DEPTH {
                return Err(Error::LimitExceeded(format!("type tree depth {level}")));
            }
            for closed in open.drain(depth..) {
                if let Some(node) = nodes.get_mut(closed) {
                    node.end = index;
                }
            }
            open.push(index);
            nodes.push(TypeTreeNode {
                version,
                level,
                type_flags,
                type_name: names.get(type_offset)?,
                name: names.get(name_offset)?,
                byte_size: blob.i32()?,
                index: blob.i32()?,
                meta_flags: blob.u32()?,
                ref_type_hash: if format >= 19 { blob.u64()? } else { 0 },
                type_offset,
                name_offset,
                end: count,
                kind: Kind::Unsupported,
                stride: None,
            });
        }

        let mut tree = Self {
            nodes,
            strings: strings.to_owned(),
        };
        // Children come after their parent, so this sees them classified first.
        for index in (0..count).rev() {
            let kind = tree.classify(index);
            // Only primitive sizes have been checked against their types.
            // Derive all other strides from those, never from a claimed size.
            let stride = match kind {
                Kind::Primitive(_) => tree.nodes.get(index).map(|node| node.byte_size as u32),
                Kind::Struct | Kind::Pair => tree.children(index).try_fold(0u32, |sum, child| {
                    sum.checked_add(tree.nodes.get(child)?.stride?)
                }),
                _ => None,
            };
            if let Some(node) = tree.nodes.get_mut(index) {
                node.kind = kind;
                if !node.is_aligned() {
                    node.stride = stride;
                }
            }
        }
        Ok(tree)
    }

    pub(crate) fn write(&self, writer: &mut EndianWriter, format: u32) -> Result<()> {
        writer.count(self.nodes.len())?;
        writer.count(self.strings.len())?;
        for node in &self.nodes {
            writer.le(node.version.to_le_bytes());
            writer.bytes(&[node.level, node.type_flags]);
            writer.le(node.type_offset.to_le_bytes());
            writer.le(node.name_offset.to_le_bytes());
            writer.le(node.byte_size.to_le_bytes());
            writer.le(node.index.to_le_bytes());
            writer.le(node.meta_flags.to_le_bytes());
            if format >= 19 {
                writer.le(node.ref_type_hash.to_le_bytes());
            }
        }
        writer.bytes(self.strings.as_bytes());
        Ok(())
    }

    fn classify(&self, index: usize) -> Kind {
        let Some(node) = self.nodes.get(index) else {
            return Kind::Unsupported;
        };
        let mut children = self
            .children(index)
            .filter_map(|child| Some((child, self.nodes.get(child)?)));
        let children = (children.next(), children.next(), children.next());
        let type_name = &*node.type_name;
        if matches!(
            type_name,
            "ManagedReferencesRegistry" | "ReferencedObject" | "ReferencedObjectData"
        ) {
            // Their layout depends on data and on the file's reference types.
            return Kind::Unsupported;
        }
        if node.type_flags & IS_ARRAY != 0 || type_name == "Array" {
            return match children {
                (Some((_, size)), Some((element, data)), None)
                    if size.kind == Kind::Primitive(Primitive::I32) =>
                {
                    if data.kind == Kind::Primitive(Primitive::U8) && !data.is_aligned() {
                        Kind::Bytes
                    } else {
                        Kind::Array { element }
                    }
                }
                _ => Kind::Unsupported,
            };
        }
        match children {
            (None, ..) => match Primitive::from_name(type_name) {
                Some((primitive, size)) if size == node.byte_size => Kind::Primitive(primitive),
                None if node.byte_size <= 0 => Kind::Struct,
                _ => Kind::Unsupported,
            },
            (Some((_, only)), None, _) => match only.kind {
                Kind::Bytes if type_name == "string" => Kind::String,
                Kind::Array { element }
                    if type_name == "map"
                        && self.nodes.get(element).map(|node| node.kind) == Some(Kind::Pair) =>
                {
                    Kind::Map { element }
                }
                Kind::Bytes | Kind::Array { .. } => Kind::Container,
                _ => Kind::Struct,
            },
            (_, Some(_), None) if type_name == "pair" => Kind::Pair,
            _ => Kind::Struct,
        }
    }
}

struct Names<'a> {
    strings: &'a str,
    seen: HashMap<u32, Arc<str>>,
}

impl Names<'_> {
    fn get(&mut self, offset: u32) -> Result<Arc<str>> {
        if let Some(name) = self.seen.get(&offset) {
            return Ok(name.clone());
        }
        let is_common = offset & COMMON != 0;
        let (table, start) = if is_common {
            (COMMON_STRINGS, offset & !COMMON)
        } else {
            (self.strings, offset)
        };
        // Offsets into the middle of a file's own strings would let a small file
        // expand into a huge number of name bytes. The common ones are few and short,
        // and some tools do point into the middle of those.
        let start = start as usize;
        // Unity 2019.4 also encodes "vector" with the suffix of "staticvector".
        // Only allow that documented alias, never arbitrary suffixes of local input.
        let at_start =
            start == 0 || table.as_bytes().get(start - 1) == Some(&0) || offset == (COMMON | 0x341);
        let name: Arc<str> = table
            .get(start..)
            .filter(|_| is_common || at_start)
            .and_then(|rest| rest.split_once('\0'))
            .map(|(name, _)| name.into())
            .ok_or_else(|| Error::Malformed(format!("bad type tree string {offset:#x}")))?;
        self.seen.insert(offset, name.clone());
        Ok(name)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::wire::Endian;

    /// Serializes `(level, type, name, byte_size, meta_flags)` rows.
    pub fn blob(rows: &[(u8, &str, &str, i32, u32)], format: u32, endian: Endian) -> Vec<u8> {
        let mut strings = String::new();
        let mut offset = |text: &str| {
            if let Some(found) = format!("\0{COMMON_STRINGS}").find(&format!("\0{text}\0")) {
                return found as u32 | COMMON;
            }
            let start = strings.len() as u32;
            strings.push_str(text);
            strings.push('\0');
            start
        };
        let mut nodes = EndianWriter::new(endian);
        for (index, (level, type_name, name, size, flags)) in rows.iter().enumerate() {
            nodes.le(1u16.to_le_bytes());
            nodes.bytes(&[
                *level,
                u8::from(["Array", "TypelessData"].contains(type_name)),
            ]);
            nodes.le(offset(type_name).to_le_bytes());
            nodes.le(offset(name).to_le_bytes());
            nodes.le(size.to_le_bytes());
            nodes.le((index as i32).to_le_bytes());
            nodes.le(flags.to_le_bytes());
            if format >= 19 {
                nodes.le(7u64.to_le_bytes());
            }
        }
        let mut out = EndianWriter::new(endian);
        out.count(rows.len()).unwrap();
        out.count(strings.len()).unwrap();
        out.bytes(&nodes.out);
        out.bytes(strings.as_bytes());
        out.out
    }

    pub fn tree(rows: &[(u8, &str, &str, i32, u32)]) -> TypeTree {
        try_tree(rows).unwrap()
    }

    fn try_tree(rows: &[(u8, &str, &str, i32, u32)]) -> Result<TypeTree> {
        let blob = blob(rows, 21, Endian::Little);
        TypeTree::parse(&mut EndianReader::new(&blob, Endian::Little), 21)
    }

    #[test]
    fn resolves_names_and_children() {
        let tree = tree(&[
            (0, "Custom", "Base", -1, 0),
            (1, "Vector2f", "a", 8, 0),
            (2, "float", "x", 4, 0),
            (2, "float", "y", 4, 0),
            (1, "LoadableSceneId", "b", 0, 0),
        ]);
        assert_eq!(&*tree.nodes()[0].type_name, "Custom");
        assert_eq!(&*tree.nodes()[4].type_name, "LoadableSceneId");
        assert_eq!(tree.nodes()[4].type_offset, 1226 | COMMON);
        assert_eq!(tree.children(0).collect::<Vec<_>>(), [1, 4]);
        assert_eq!(tree.children(1).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(tree.children(4).count(), 0);
        assert_eq!(tree.children(99).count(), 0);
    }

    #[test]
    fn rejects_bad_levels_and_depth() {
        let row = |level| (level, "Custom", "x", -1, 0);
        for levels in [&[1][..], &[0, 0], &[0, 2]] {
            let rows: Vec<_> = levels.iter().copied().map(row).collect();
            assert!(matches!(try_tree(&rows), Err(Error::Malformed(_))));
        }
        let deep: Vec<_> = (0..=MAX_DEPTH + 1).map(row).collect();
        assert!(matches!(try_tree(&deep), Err(Error::LimitExceeded(_))));
        assert!(try_tree(&deep[..=usize::from(MAX_DEPTH)]).is_ok());
    }

    /// ShaderKeywordRewriter, which most Vivify bundles go through, searches the
    /// table for `vector` and finds the end of `staticvector`.
    #[test]
    fn reads_common_strings_from_the_middle() {
        let mut blob = blob(&[(0, "Custom", "x", -1, 0)], 21, Endian::Little);
        blob[12..16].copy_from_slice(&(833 | COMMON).to_le_bytes());
        let tree = TypeTree::parse(&mut EndianReader::new(&blob, Endian::Little), 21).unwrap();
        assert_eq!(&*tree.nodes()[0].type_name, "vector");
        let mut writer = EndianWriter::new(Endian::Little);
        tree.write(&mut writer, 21).unwrap();
        assert_eq!(writer.out, blob);
    }

    #[test]
    fn legacy_vector_alias_roundtrips() {
        let mut bytes = blob(&[(0, "vector", "Base", -1, 0)], 21, Endian::Little);
        bytes[12..16].copy_from_slice(&(COMMON | 0x341).to_le_bytes());
        let tree = TypeTree::parse(&mut EndianReader::new(&bytes, Endian::Little), 21).unwrap();
        assert_eq!(&*tree.nodes()[0].type_name, "vector");
        assert_eq!(tree.nodes()[0].type_offset, COMMON | 0x341);
    }

    #[test]
    fn rejects_bad_string_offsets() {
        let good = blob(&[(0, "Custom", "x", -1, 0)], 21, Endian::Little);
        // Mid-string in the file's own table, past the end, and past the common table.
        for offset in [1u32, 500, COMMON | 5000, u32::MAX] {
            let mut bad = good.clone();
            bad[12..16].copy_from_slice(&offset.to_le_bytes());
            let mut reader = EndianReader::new(&bad, Endian::Little);
            assert!(matches!(
                TypeTree::parse(&mut reader, 21),
                Err(Error::Malformed(_))
            ));
        }
    }
}
