use std::sync::Arc;

use bundle_fairy_core::{Error, Limits, Result};

use crate::{
    type_tree::{Kind, Primitive, TypeTree, TypeTreeNode},
    wire::{Endian, EndianReader, EndianWriter},
};

/// Data read through a [`TypeTree`].
///
/// Containers that only wrap an array, such as `vector`, become the array
/// itself.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    I8(i8),
    /// Also a `bool` whose byte is neither 0 nor 1.
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
    /// Text, usually UTF-8. Unity also stores arbitrary bytes this way.
    String(Vec<u8>),
    /// An array of `UInt8` or `char`, or `TypelessData`.
    Bytes(Vec<u8>),
    Array(Vec<Value>),
    Map(Vec<(Value, Value)>),
    Pair(Box<(Value, Value)>),
    /// Fields in serialized order.
    Struct(Vec<(Arc<str>, Value)>),
}

impl Value {
    /// The struct field called `name`, or the map value with that string key.
    pub fn get(&self, name: &str) -> Option<&Value> {
        match self {
            Self::Struct(fields) => fields
                .iter()
                .find(|(field, _)| **field == *name)
                .map(|(_, value)| value),
            Self::Map(entries) => entries
                .iter()
                .find(|(key, _)| key.as_str() == Some(name))
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        match self {
            Self::Struct(fields) => fields
                .iter_mut()
                .find(|(field, _)| **field == *name)
                .map(|(_, value)| value),
            Self::Map(entries) => entries
                .iter_mut()
                .find(|(key, _)| key.as_str() == Some(name))
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// Like [`Value::get`], with an error that names the missing field.
    pub fn field(&self, name: &str) -> Result<&Value> {
        self.get(name).ok_or_else(|| missing(name))
    }

    pub fn field_mut(&mut self, name: &str) -> Result<&mut Value> {
        self.get_mut(name).ok_or_else(|| missing(name))
    }

    /// Text, if this is a string and valid UTF-8.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(bytes) => std::str::from_utf8(bytes).ok(),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::String(bytes) | Self::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(values) => Some(values),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&[(Value, Value)]> {
        match self {
            Self::Map(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn as_pair(&self) -> Option<&(Value, Value)> {
        match self {
            Self::Pair(pair) => Some(pair),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::Bool(value) => Some(value),
            Self::U8(value) => Some(value != 0),
            _ => None,
        }
    }

    /// Any integer that fits an `i64`.
    pub fn as_i64(&self) -> Option<i64> {
        Some(match *self {
            Self::I8(value) => value.into(),
            Self::U8(value) => value.into(),
            Self::I16(value) => value.into(),
            Self::U16(value) => value.into(),
            Self::I32(value) => value.into(),
            Self::U32(value) => value.into(),
            Self::I64(value) => value,
            Self::U64(value) => value.try_into().ok()?,
            _ => return None,
        })
    }

    /// Any integer that is not negative.
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::U64(value) => Some(value),
            _ => self.as_i64()?.try_into().ok(),
        }
    }

    /// A `float` or `double`.
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::F32(value) => Some(value.into()),
            Self::F64(value) => Some(value),
            _ => None,
        }
    }
}

fn missing(name: &str) -> Error {
    Error::Malformed(format!("missing field {name}"))
}

/// Reads one object. The tree must account for every byte.
///
/// Memory use is bounded by `limits.max_unpacked_bytes`.
pub fn read_value(tree: &TypeTree, bytes: &[u8], endian: Endian, limits: &Limits) -> Result<Value> {
    read_fields(tree, bytes, endian, limits, |_| true)
}

/// Validate the entire object, but materialize only selected top-level fields.
pub(crate) fn read_fields(
    tree: &TypeTree,
    bytes: &[u8],
    endian: Endian,
    limits: &Limits,
    keep: impl Fn(&str) -> bool,
) -> Result<Value> {
    let mut reader = ValueReader {
        tree,
        input: EndianReader::new(bytes, endian),
        limits,
        used: 0,
        keep: &keep,
    };
    let value = reader.value(0)?;
    match reader.input.inner.rest().len() {
        0 => Ok(value),
        left => Err(Error::Malformed(format!(
            "{left} bytes left after reading {}",
            tree.node(0)?.type_name
        ))),
    }
}

struct ValueReader<'a> {
    tree: &'a TypeTree,
    input: EndianReader<'a>,
    limits: &'a Limits,
    used: u64,
    keep: &'a dyn Fn(&str) -> bool,
}

// Recursion is bounded because type trees have a maximum depth.
impl ValueReader<'_> {
    /// Accounts for memory before it is used. Elements can take no input at
    /// all, so the input length alone does not bound the output.
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.used = self.used.saturating_add(bytes as u64);
        self.limits.check_unpacked(self.used)
    }

    fn skip(&mut self, index: usize) -> Result<()> {
        // Bound work even when elements take no bytes. A fixed-stride array
        // (e.g. mesh vertices) only needs a single checked read.
        self.charge(size_of::<(Arc<str>, Value)>())?;
        let tree = self.tree;
        let node = tree.node(index)?;
        match node.kind {
            Kind::Primitive(_) => {
                self.input.take(node.byte_size as usize)?;
            }
            Kind::Bytes => {
                let len = self.input.count()?;
                self.input.take(len)?;
            }
            Kind::Array { element } => {
                let count = self.input.count()?;
                if let Some(stride) = tree.node(element)?.stride {
                    let bytes = count
                        .checked_mul(stride as usize)
                        .ok_or_else(|| Error::Malformed("array size overflows".into()))?;
                    self.input.take(bytes)?;
                } else {
                    for _ in 0..count {
                        self.skip(element)?;
                    }
                }
            }
            Kind::Container | Kind::String | Kind::Map { .. } => self.skip(index + 1)?,
            Kind::Struct | Kind::Pair => {
                for child in tree.children(index) {
                    self.skip(child)?;
                }
            }
            Kind::Unsupported => return Err(unsupported(node)),
        }
        self.align(node)
    }

    fn value(&mut self, index: usize) -> Result<Value> {
        self.charge(size_of::<(Arc<str>, Value)>())?;
        let tree = self.tree;
        let node = tree.node(index)?;
        let value = match node.kind {
            Kind::Primitive(primitive) => self.primitive(primitive)?,
            Kind::Bytes => {
                let len = self.input.count()?;
                let bytes = self.input.take(len)?;
                self.charge(len)?;
                Value::Bytes(bytes.to_vec())
            }
            Kind::Array { element } => {
                let mut values = Vec::new();
                for _ in 0..self.input.count()? {
                    values.push(self.value(element)?);
                }
                Value::Array(values)
            }
            Kind::Container => self.value(index + 1)?,
            Kind::String => match self.value(index + 1)? {
                Value::Bytes(bytes) => Value::String(bytes),
                other => other,
            },
            Kind::Map { element } => {
                let mut entries = Vec::new();
                for _ in 0..self.input.count()? {
                    entries.push(self.pair(element)?);
                }
                self.align(tree.node(index + 1)?)?;
                Value::Map(entries)
            }
            // `pair` applies the alignment itself.
            Kind::Pair => return Ok(Value::Pair(Box::new(self.pair(index)?))),
            Kind::Struct => {
                let mut fields = Vec::new();
                for child in tree.children(index) {
                    let name = &tree.node(child)?.name;
                    if index == 0 && !(self.keep)(name) {
                        self.skip(child)?;
                    } else {
                        fields.push((name.clone(), self.value(child)?));
                    }
                }
                Value::Struct(fields)
            }
            Kind::Unsupported => return Err(unsupported(node)),
        };
        self.align(node)?;
        Ok(value)
    }

    fn pair(&mut self, index: usize) -> Result<(Value, Value)> {
        let (first, second) = pair_children(self.tree, index)?;
        let pair = (self.value(first)?, self.value(second)?);
        self.align(self.tree.node(index)?)?;
        Ok(pair)
    }

    fn align(&mut self, node: &TypeTreeNode) -> Result<()> {
        if node.is_aligned() {
            self.input.align(4)?;
        }
        Ok(())
    }

    fn primitive(&mut self, primitive: Primitive) -> Result<Value> {
        let input = &mut self.input;
        Ok(match primitive {
            Primitive::Bool => match input.u8()? {
                0 => Value::Bool(false),
                1 => Value::Bool(true),
                other => Value::U8(other),
            },
            Primitive::I8 => Value::I8(i8::from_le_bytes(input.le()?)),
            Primitive::U8 => Value::U8(input.u8()?),
            Primitive::I16 => Value::I16(i16::from_le_bytes(input.le()?)),
            Primitive::U16 => Value::U16(input.u16()?),
            Primitive::I32 => Value::I32(input.i32()?),
            Primitive::U32 => Value::U32(input.u32()?),
            Primitive::I64 => Value::I64(input.i64()?),
            Primitive::U64 => Value::U64(input.u64()?),
            Primitive::F32 => Value::F32(f32::from_le_bytes(input.le()?)),
            Primitive::F64 => Value::F64(f64::from_le_bytes(input.le()?)),
        })
    }
}

/// Writes one object. `value` must have exactly the shape that
/// [`read_value`] gives for `tree`.
pub fn write_value(tree: &TypeTree, value: &Value, endian: Endian) -> Result<Vec<u8>> {
    let mut writer = ValueWriter {
        tree,
        out: EndianWriter::new(endian),
    };
    writer.value(0, value)?;
    Ok(writer.out.out)
}

struct ValueWriter<'a> {
    tree: &'a TypeTree,
    out: EndianWriter,
}

impl ValueWriter<'_> {
    fn value(&mut self, index: usize, value: &Value) -> Result<()> {
        let tree = self.tree;
        let node = tree.node(index)?;
        match (node.kind, value) {
            (Kind::Primitive(primitive), _) => {
                if !self.primitive(primitive, value) {
                    return Err(mismatch(node));
                }
            }
            (Kind::Bytes, Value::Bytes(bytes)) => self.byte_array(bytes)?,
            (Kind::String, Value::String(bytes)) => {
                self.byte_array(bytes)?;
                self.align(tree.node(index + 1)?);
            }
            (Kind::Array { element }, Value::Array(values)) => {
                self.out.count(values.len())?;
                for value in values {
                    self.value(element, value)?;
                }
            }
            (Kind::Container, _) => self.value(index + 1, value)?,
            (Kind::Map { element }, Value::Map(entries)) => {
                self.out.count(entries.len())?;
                for entry in entries {
                    self.pair(element, entry)?;
                }
                self.align(tree.node(index + 1)?);
            }
            (Kind::Pair, Value::Pair(pair)) => return self.pair(index, pair),
            (Kind::Struct, Value::Struct(fields)) => {
                let mut fields = fields.iter();
                for child in tree.children(index) {
                    let child_node = tree.node(child)?;
                    match fields.next() {
                        Some((name, value)) if *name == child_node.name => {
                            self.value(child, value)?;
                        }
                        _ => return Err(mismatch(child_node)),
                    }
                }
                if fields.next().is_some() {
                    return Err(mismatch(node));
                }
            }
            (Kind::Unsupported, _) => return Err(unsupported(node)),
            _ => return Err(mismatch(node)),
        }
        self.align(node);
        Ok(())
    }

    fn pair(&mut self, index: usize, pair: &(Value, Value)) -> Result<()> {
        let (first, second) = pair_children(self.tree, index)?;
        self.value(first, &pair.0)?;
        self.value(second, &pair.1)?;
        self.align(self.tree.node(index)?);
        Ok(())
    }

    fn align(&mut self, node: &TypeTreeNode) {
        if node.is_aligned() {
            self.out.align(4);
        }
    }

    fn byte_array(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.count(bytes.len())?;
        self.out.bytes(bytes);
        Ok(())
    }

    /// Returns false if `value` is of another type.
    fn primitive(&mut self, primitive: Primitive, value: &Value) -> bool {
        let out = &mut self.out;
        match (primitive, value) {
            (Primitive::Bool, Value::Bool(value)) => out.bytes(&[u8::from(*value)]),
            (Primitive::Bool | Primitive::U8, Value::U8(value)) => out.bytes(&[*value]),
            (Primitive::I8, Value::I8(value)) => out.le(value.to_le_bytes()),
            (Primitive::I16, Value::I16(value)) => out.le(value.to_le_bytes()),
            (Primitive::U16, Value::U16(value)) => out.le(value.to_le_bytes()),
            (Primitive::I32, Value::I32(value)) => out.le(value.to_le_bytes()),
            (Primitive::U32, Value::U32(value)) => out.le(value.to_le_bytes()),
            (Primitive::I64, Value::I64(value)) => out.le(value.to_le_bytes()),
            (Primitive::U64, Value::U64(value)) => out.le(value.to_le_bytes()),
            (Primitive::F32, Value::F32(value)) => out.le(value.to_le_bytes()),
            (Primitive::F64, Value::F64(value)) => out.le(value.to_le_bytes()),
            _ => return false,
        }
        true
    }
}

fn pair_children(tree: &TypeTree, index: usize) -> Result<(usize, usize)> {
    let mut children = tree.children(index);
    children
        .next()
        .zip(children.next())
        .ok_or_else(|| Error::Malformed("pair without two fields".into()))
}

fn unsupported(node: &TypeTreeNode) -> Error {
    Error::Unsupported(format!(
        "field {} of type {} ({} bytes)",
        node.name, node.type_name, node.byte_size
    ))
}

fn mismatch(node: &TypeTreeNode) -> Error {
    Error::Malformed(format!(
        "value does not match field {} of type {}",
        node.name, node.type_name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::type_tree::tests::tree;

    const ALIGN: u32 = 0x4000;

    fn sample_tree() -> TypeTree {
        tree(&[
            (0, "Sample", "Base", -1, 0),
            (1, "string", "m_Name", -1, 0),
            (2, "Array", "Array", -1, ALIGN),
            (3, "int", "size", 4, 0),
            (3, "char", "data", 1, 0),
            (1, "bool", "on", 1, ALIGN),
            (1, "bool", "odd", 1, 0),
            (1, "SInt16", "half", 2, ALIGN),
            (1, "map", "props", -1, 0),
            (2, "Array", "Array", -1, 0),
            (3, "int", "size", 4, 0),
            (3, "pair", "data", -1, 0),
            (4, "string", "first", -1, 0),
            (5, "Array", "Array", -1, ALIGN),
            (6, "int", "size", 4, 0),
            (6, "char", "data", 1, 0),
            (4, "float", "second", 4, 0),
            (1, "vector", "blob", -1, ALIGN),
            (2, "Array", "Array", -1, 0),
            (3, "int", "size", 4, 0),
            (3, "UInt8", "data", 1, 0),
            (1, "vector", "flags", -1, 0),
            (2, "Array", "Array", -1, ALIGN),
            (3, "int", "size", 4, 0),
            (3, "bool", "data", 1, 0),
            (1, "TypelessData", "raw", -1, ALIGN),
            (2, "int", "size", 4, 0),
            (2, "UInt8", "data", 1, 0),
            (1, "pair", "ids", -1, 0),
            (2, "UInt64", "first", 8, 0),
            (2, "SInt64", "second", 8, 0),
        ])
    }

    fn sample_bytes() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(b"\x05\0\0\0hello\0\0\0");
        out.extend([1, 0, 0, 0]);
        out.extend([7, 0xfe, 0xff, 0]);
        out.extend(b"\x01\0\0\0\x02\0\0\0_X\0\0\0\0\x80\x3f");
        out.extend(b"\x03\0\0\0\xff\xfe\xfd\0");
        out.extend(b"\x02\0\0\0\x01\0\0\0");
        out.extend(b"\x01\0\0\0\x09\0\0\0");
        out.extend(u64::MAX.to_le_bytes());
        out.extend((-2i64).to_le_bytes());
        out
    }

    fn read(tree: &TypeTree, bytes: &[u8]) -> Result<Value> {
        read_value(tree, bytes, Endian::Little, &Limits::default())
    }

    #[test]
    fn round_trips_every_shape() {
        let (tree, bytes) = (sample_tree(), sample_bytes());
        let value = read(&tree, &bytes).unwrap();
        assert_eq!(value.field("m_Name").unwrap().as_str(), Some("hello"));
        assert_eq!(value.get("on"), Some(&Value::Bool(true)));
        assert_eq!(value.get("odd"), Some(&Value::U8(7)));
        assert_eq!(value.get("half").unwrap().as_i64(), Some(-2));
        let props = value.get("props").unwrap();
        assert_eq!(props.get("_X").unwrap().as_f64(), Some(1.0));
        assert_eq!(
            value.get("blob").unwrap().as_bytes(),
            Some(&[255, 254, 253][..])
        );
        assert_eq!(value.get("flags").unwrap().as_array().unwrap().len(), 2);
        assert_eq!(value.get("raw"), Some(&Value::Bytes(vec![9])));
        let ids = value.get("ids").unwrap().as_pair().unwrap();
        assert_eq!((ids.0.as_i64(), ids.0.as_u64()), (None, Some(u64::MAX)));
        assert_eq!((ids.1.as_i64(), ids.1.as_u64()), (Some(-2), None));
        assert!(matches!(value.field("nope"), Err(Error::Malformed(_))));

        assert_eq!(write_value(&tree, &value, Endian::Little).unwrap(), bytes);
        let big = write_value(&tree, &value, Endian::Big).unwrap();
        assert!(big.starts_with(b"\0\0\0\x05hello"));
        let again = read_value(&tree, &big, Endian::Big, &Limits::default()).unwrap();
        assert_eq!(again, value);
    }

    #[test]
    fn reads_selected_fields_and_still_validates_skipped_data() {
        let (tree, mut bytes) = (sample_tree(), sample_bytes());
        let selected = |bytes: &[u8]| {
            read_fields(&tree, bytes, Endian::Little, &Limits::default(), |name| {
                name == "ids"
            })
        };
        let value = selected(&bytes).unwrap();
        assert!(value.get("props").is_none());
        assert_eq!(value.get("ids"), read(&tree, &bytes).unwrap().get("ids"));
        for end in 0..bytes.len() {
            assert!(selected(&bytes[..end]).is_err());
        }
        bytes[9] = 1; // Non-zero padding in a skipped string.
        assert!(matches!(selected(&bytes), Err(Error::Unsupported(_))));
    }

    #[test]
    fn skips_only_verified_fixed_size_arrays() {
        let tree = tree(&[
            (0, "Mesh", "Base", -1, 0),
            (1, "Array", "points", -1, 0),
            (2, "int", "size", 4, 0),
            // The stride claimed by the file is wrong.
            (2, "Point", "data", 1, 0),
            (3, "int", "x", 4, 0),
            (3, "int", "y", 4, 0),
            (1, "int", "offset", 4, 0),
        ]);
        let limits = Limits {
            max_unpacked_bytes: 1024,
            ..Limits::default()
        };
        let mut bytes = 100i32.to_be_bytes().to_vec();
        bytes.extend([0; 800]);
        bytes.extend(42i32.to_be_bytes());
        let selected =
            |bytes: &[u8]| read_fields(&tree, bytes, Endian::Big, &limits, |name| name == "offset");
        assert!(matches!(
            read_value(&tree, &bytes, Endian::Big, &limits),
            Err(Error::LimitExceeded(_))
        ));
        assert_eq!(
            selected(&bytes).unwrap().get("offset"),
            Some(&Value::I32(42))
        );
        assert!(selected(&bytes[..104]).is_err());
        assert!(selected(&i32::MAX.to_be_bytes()).is_err());
        assert!(selected(&(-1i32).to_be_bytes()).is_err());
    }

    #[test]
    fn skipping_an_array_still_checks_padding_inside_each_element() {
        let tree = tree(&[
            (0, "Mesh", "Base", -1, 0),
            (1, "Array", "points", -1, 0),
            (2, "int", "size", 4, 0),
            (2, "Point", "data", 4, 0),
            (3, "bool", "visible", 1, ALIGN),
            (1, "int", "offset", 4, 0),
        ]);
        let selected = |bytes: &[u8]| {
            read_fields(&tree, bytes, Endian::Little, &Limits::default(), |name| {
                name == "offset"
            })
        };
        let mut bytes = [2, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 42, 0, 0, 0];
        assert_eq!(
            selected(&bytes).unwrap().get("offset"),
            Some(&Value::I32(42))
        );
        bytes[10] = 42;
        assert!(matches!(selected(&bytes), Err(Error::Unsupported(_))));
    }

    #[test]
    fn edits_change_sizes() {
        let tree = sample_tree();
        let mut value = read(&tree, &sample_bytes()).unwrap();
        *value.field_mut("m_Name").unwrap() = Value::String(b"longer name".to_vec());
        let bytes = write_value(&tree, &value, Endian::Little).unwrap();
        assert_eq!(bytes.len(), sample_bytes().len() + 4);
        assert_eq!(read(&tree, &bytes).unwrap(), value);
    }

    #[test]
    fn rejects_wrong_lengths_and_padding() {
        let (tree, mut bytes) = (sample_tree(), sample_bytes());
        for len in 0..bytes.len() {
            assert!(read(&tree, &bytes[..len]).is_err());
        }
        bytes.push(0);
        assert!(matches!(read(&tree, &bytes), Err(Error::Malformed(_))));
        bytes.pop();
        bytes[9] = 1;
        assert!(matches!(read(&tree, &bytes), Err(Error::Unsupported(_))));
    }

    #[test]
    fn rejects_values_of_the_wrong_shape() {
        let tree = sample_tree();
        let good = read(&tree, &sample_bytes()).unwrap();
        let mut wrong_type = good.clone();
        *wrong_type.field_mut("half").unwrap() = Value::I32(1);
        let mut missing = good.clone();
        let mut extra = good;
        if let (Value::Struct(a), Value::Struct(b)) = (&mut missing, &mut extra) {
            a.pop();
            b.push(("more".into(), Value::I32(1)));
        }
        for bad in [wrong_type, missing, extra] {
            assert!(matches!(
                write_value(&tree, &bad, Endian::Little),
                Err(Error::Malformed(_))
            ));
        }
    }

    #[test]
    fn huge_counts_fail_early() {
        let bytes = i32::MAX.to_le_bytes();
        let array = |element| {
            tree(&[
                (0, "vector", "Base", -1, 0),
                (1, "Array", "Array", -1, 0),
                (2, "int", "size", 4, 0),
                element,
            ])
        };
        let floats = array((2, "float", "data", 4, 0));
        assert!(matches!(read(&floats, &bytes), Err(Error::Malformed(_))));
        // Empty elements need no input, so only the limit stops them.
        let empties = array((2, "Empty", "data", 0, 0));
        let limits = Limits {
            max_unpacked_bytes: 1 << 20,
            ..Limits::default()
        };
        assert!(matches!(
            read_value(&empties, &bytes, Endian::Little, &limits),
            Err(Error::LimitExceeded(_))
        ));
        assert!(read(&floats, &(-1i32).to_le_bytes()).is_err());
    }

    #[test]
    fn managed_references_and_unknown_leaves_are_unsupported() {
        for row in [
            (1, "ManagedReferencesRegistry", "references", -1, 0),
            (1, "Mystery", "x", 4, 0),
        ] {
            let tree = tree(&[(0, "Sample", "Base", -1, 0), row]);
            assert!(matches!(read(&tree, &[0; 4]), Err(Error::Unsupported(_))));
        }
    }
}
