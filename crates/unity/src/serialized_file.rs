use std::{borrow::Cow, collections::HashSet};

use bundle_fairy_core::{Error, Limits, Result};

use crate::{
    BuildTarget, FileParts,
    reader::Reader,
    type_tree::TypeTree,
    value::{Value, read_fields, read_value, write_value},
    wire::{Endian, EndianReader, EndianWriter},
};

const MONO_BEHAVIOUR: i32 = 114;
/// Unity's alignment for the data section, and the most it uses for objects.
const DATA_ALIGN: usize = 16;

/// A whole serialized file, which can be edited and written back.
///
/// Writing an unmodified file reproduces its input exactly. Object data is
/// borrowed from the input until it is replaced.
#[derive(Debug, Clone)]
pub struct SerializedFile<'a> {
    pub unity_version: String,
    /// Unity's raw `BuildTarget`; see [`SerializedFile::target`].
    pub raw_target: i32,
    pub types: Vec<SerializedType>,
    /// In table order, which is by path id. Data may be in another order.
    pub objects: Vec<Object<'a>>,
    pub script_types: Vec<ScriptType>,
    pub externals: Vec<External>,
    /// Types used by managed references. Empty before format 20.
    pub ref_types: Vec<SerializedType>,
    pub user_information: String,
    format: u32,
    endian: Endian,
    has_type_trees: bool,
    header: HeaderExtras,
    /// Largest alignment that every object in the input has.
    align: usize,
    /// Alignment of the data section itself.
    data_align: usize,
    /// Unusual bytes between metadata and data; see [`Object::gap`].
    data_gap: Option<&'a [u8]>,
    /// Bytes after the last object.
    tail: &'a [u8],
}

/// Header bytes with no known meaning. All are zero in files Unity wrote.
#[derive(Debug, Clone, Copy, Default)]
struct HeaderExtras {
    reserved: [u8; 3],
    /// From format 22, the 32-bit fields that the 64-bit ones replaced.
    legacy: [u32; 3],
    unknown: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerializedType {
    pub class_id: i32,
    pub is_stripped: bool,
    /// Index into [`SerializedFile::script_types`], or -1.
    pub script_type_index: i16,
    /// Present exactly for MonoBehaviours and scripted reference types.
    pub script_id: Option<[u8; 16]>,
    pub type_hash: [u8; 16],
    /// `None` if the file was built without type trees.
    pub tree: Option<TypeTree>,
    /// Indices of reference types. Empty before format 21.
    pub dependencies: Vec<u32>,
    /// Present exactly for reference types from format 21.
    pub ref_name: Option<RefTypeName>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefTypeName {
    pub class: String,
    pub namespace: String,
    pub assembly: String,
}

#[derive(Debug, Clone)]
pub struct Object<'a> {
    pub path_id: i64,
    /// Index into [`SerializedFile::types`].
    pub type_index: usize,
    pub data: Cow<'a, [u8]>,
    /// Position among the objects' data, which is not in table order.
    rank: usize,
    /// The bytes before this object, unless they are just the zero padding we
    /// would write anyway.
    gap: Option<&'a [u8]>,
}

/// A script used by this file, as a reference to its MonoScript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptType {
    /// 0 for this file, otherwise one more than an index into
    /// [`SerializedFile::externals`].
    pub file_index: i32,
    pub path_id: i64,
}

/// Another file that this one refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct External {
    /// Empty in files Unity wrote.
    pub asset_path: String,
    pub guid: [u8; 16],
    pub kind: i32,
    pub path: String,
}

impl<'a> SerializedFile<'a> {
    pub fn parse(input: &'a [u8], limits: &Limits) -> Result<Self> {
        limits.check_unpacked(input.len() as u64)?;
        let mut head = Reader::new(input);
        let legacy = [head.u32_be()?, head.u32_be()?];
        let format = head.u32_be()?;
        if !(17..=22).contains(&format) {
            return Err(Error::Unsupported(format!("serialized format {format}")));
        }
        let legacy = [legacy[0], legacy[1], head.u32_be()?];
        let [endian, reserved @ ..] = head.array::<4>()?;
        let endian = match endian {
            0 => Endian::Little,
            1 => Endian::Big,
            other => return Err(Error::Malformed(format!("byte order {other}"))),
        };
        let mut header = HeaderExtras {
            reserved,
            ..HeaderExtras::default()
        };
        let [metadata_size, file_size, data_offset] = if format >= 22 {
            header.legacy = legacy;
            let sizes = [u64::from(head.u32_be()?), head.u64_be()?, head.u64_be()?];
            header.unknown = head.u64_be()?;
            sizes
        } else {
            legacy.map(u64::from)
        };
        if file_size != input.len() as u64 {
            return Err(Error::Malformed(format!(
                "file size is {}, header says {file_size}",
                input.len()
            )));
        }
        let metadata_end = head.pos() as u64 + metadata_size;
        let out_of_bounds = |what: &str| Error::Malformed(format!("{what} out of bounds"));
        let split = |at: u64| input.split_at_checked(usize::try_from(at).ok()?);
        let (metadata, _) = split(metadata_end).ok_or_else(|| out_of_bounds("metadata"))?;
        let (before_data, data) = split(data_offset).ok_or_else(|| out_of_bounds("data"))?;
        let data_gap = before_data
            .get(metadata.len()..)
            .ok_or_else(|| out_of_bounds("data"))?;

        let data_align = alignment([data_offset].into_iter());

        // Positions stay relative to the file, because alignment is.
        let mut reader = EndianReader::new(metadata, endian);
        reader.take(head.pos())?;
        let unity_version = reader.cstr()?;
        let raw_target = reader.i32()?;
        let has_type_trees = reader.bool()?;
        let mut types = Vec::new();
        for _ in 0..reader.count()? {
            types.push(SerializedType::parse(
                &mut reader,
                format,
                has_type_trees,
                false,
            )?);
        }
        let entries = object_entries(&mut reader, format, types.len())?;
        let (objects, align, tail) = locate_objects(entries, data)?;

        let mut script_types = Vec::new();
        for _ in 0..reader.count()? {
            let file_index = reader.i32()?;
            reader.align(4)?;
            script_types.push(ScriptType {
                file_index,
                path_id: reader.i64()?,
            });
        }
        let mut externals = Vec::new();
        for _ in 0..reader.count()? {
            externals.push(External {
                asset_path: reader.cstr()?,
                guid: reader.inner.array()?,
                kind: reader.i32()?,
                path: reader.cstr()?,
            });
        }
        let mut ref_types = Vec::new();
        if format >= 20 {
            for _ in 0..reader.count()? {
                ref_types.push(SerializedType::parse(
                    &mut reader,
                    format,
                    has_type_trees,
                    true,
                )?);
            }
        }
        let user_information = reader.cstr()?;
        if !reader.inner.rest().is_empty() {
            return Err(Error::Malformed(format!(
                "{} bytes left after the metadata",
                reader.inner.rest().len()
            )));
        }
        Ok(Self {
            unity_version,
            raw_target,
            types,
            objects,
            script_types,
            externals,
            ref_types,
            user_information,
            format,
            endian,
            has_type_trees,
            header,
            align,
            data_align,
            data_gap: unusual_gap(data_gap, metadata.len(), data_align),
            tail,
        })
    }

    pub fn format(&self) -> u32 {
        self.format
    }

    pub fn endian(&self) -> Endian {
        self.endian
    }

    pub fn target(&self) -> BuildTarget {
        BuildTarget::from_raw(self.raw_target)
    }

    /// Removes an object and returns whether it was present.
    pub fn remove_object(&mut self, path_id: i64) -> bool {
        let before = self.objects.len();
        self.objects.retain(|object| object.path_id != path_id);
        self.objects.len() != before
    }

    /// Adds an owned object with the supplied type index.
    pub fn add_object(&mut self, path_id: i64, type_index: usize, data: Vec<u8>) -> Result<()> {
        if self.objects.iter().any(|object| object.path_id == path_id) {
            return Err(Error::Malformed(format!(
                "duplicate object path id {path_id}"
            )));
        }
        if type_index >= self.types.len() {
            return Err(Error::Malformed(format!("no type {type_index}")));
        }
        let rank = self
            .objects
            .iter()
            .map(|object| object.rank)
            .max()
            .unwrap_or(0);
        self.objects.push(Object {
            path_id,
            type_index,
            data: Cow::Owned(data),
            rank: rank.saturating_add(1),
            gap: None,
        });
        self.objects.sort_by_key(|object| object.path_id);
        Ok(())
    }

    /// Builds a type tree from field definitions in depth first order.
    /// Rows hold depth, type, name, size, metadata flags, type flags and version.
    pub fn build_type_tree(rows: &[(u8, &str, &str, i32, u32, u8, u16)]) -> Result<TypeTree> {
        let mut nodes = EndianWriter::new(Endian::Little);
        let mut strings = EndianWriter::new(Endian::Little);
        let mut offset = |name: &str| -> Result<u32> {
            let offset = u32::try_from(strings.out.len())
                .map_err(|_| Error::LimitExceeded("type tree strings".into()))?;
            strings.cstr(name)?;
            Ok(offset)
        };
        for (index, &(level, ty, name, size, flags, type_flags, version)) in rows.iter().enumerate()
        {
            let index =
                i32::try_from(index).map_err(|_| Error::LimitExceeded("type tree nodes".into()))?;
            nodes.le(version.to_le_bytes());
            nodes.bytes(&[level, type_flags]);
            nodes.le(offset(ty)?.to_le_bytes());
            nodes.le(offset(name)?.to_le_bytes());
            nodes.le(size.to_le_bytes());
            nodes.le(index.to_le_bytes());
            nodes.le(flags.to_le_bytes());
            nodes.le(0u64.to_le_bytes());
        }
        let mut blob = EndianWriter::new(Endian::Little);
        blob.count(rows.len())?;
        blob.count(strings.out.len())?;
        blob.bytes(&nodes.out);
        blob.bytes(&strings.out);
        TypeTree::parse(&mut EndianReader::new(&blob.out, Endian::Little), 21)
    }

    /// Appends a type without changing any existing type indices.
    pub fn add_type(&mut self, kind: SerializedType) -> Result<usize> {
        kind.write(
            &mut EndianWriter::new(self.endian),
            self.format,
            self.has_type_trees,
            false,
        )?;
        let index = self.types.len();
        self.types.push(kind);
        Ok(index)
    }

    /// Adds a typed object, encoding its value using this file's byte order.
    pub fn add_value(&mut self, path_id: i64, type_index: usize, value: &Value) -> Result<()> {
        let tree = self
            .types
            .get(type_index)
            .and_then(|kind| kind.tree.as_ref())
            .ok_or_else(|| Error::Unsupported(format!("no type tree for type {type_index}")))?;
        self.add_object(path_id, type_index, write_value(tree, value, self.endian)?)
    }

    /// Replaces both the type and value while preserving the object's path ID and data rank.
    pub fn replace_typed_value(
        &mut self,
        path_id: i64,
        type_index: usize,
        value: &Value,
    ) -> Result<()> {
        let tree = self
            .types
            .get(type_index)
            .and_then(|kind| kind.tree.as_ref())
            .ok_or_else(|| Error::Unsupported(format!("no type tree for type {type_index}")))?;
        let data = write_value(tree, value, self.endian)?;
        let object = self
            .objects
            .iter_mut()
            .find(|object| object.path_id == path_id)
            .ok_or_else(|| no_object(path_id))?;
        object.type_index = type_index;
        object.data = Cow::Owned(data);
        Ok(())
    }

    pub fn object(&self, path_id: i64) -> Option<&Object<'a>> {
        self.objects.iter().find(|object| object.path_id == path_id)
    }

    pub fn object_type(&self, object: &Object) -> Result<&SerializedType> {
        self.types
            .get(object.type_index)
            .ok_or_else(|| Error::Malformed(format!("no type {}", object.type_index)))
    }

    /// Reads an object through its type tree.
    pub fn read_object(&self, object: &Object, limits: &Limits) -> Result<Value> {
        read_value(self.object_tree(object)?, &object.data, self.endian, limits)
    }

    /// Reads selected top-level fields, still validating the rest of the
    /// object. A non-struct root is returned in full.
    pub fn read_fields(
        &self,
        object: &Object,
        limits: &Limits,
        keep: impl Fn(&str) -> bool,
    ) -> Result<Value> {
        read_fields(
            self.object_tree(object)?,
            &object.data,
            self.endian,
            limits,
            keep,
        )
    }

    /// Replaces an object's bytes. Offsets and sizes are worked out on write.
    pub fn replace_bytes(&mut self, path_id: i64, data: Vec<u8>) -> Result<()> {
        let object = self
            .objects
            .iter_mut()
            .find(|object| object.path_id == path_id)
            .ok_or_else(|| no_object(path_id))?;
        object.data = Cow::Owned(data);
        Ok(())
    }

    /// Replaces an object with `value`, written through its type tree.
    pub fn replace_object(&mut self, path_id: i64, value: &Value) -> Result<()> {
        let object = self.object(path_id).ok_or_else(|| no_object(path_id))?;
        let data = write_value(self.object_tree(object)?, value, self.endian)?;
        self.replace_bytes(path_id, data)
    }

    fn object_tree(&self, object: &Object) -> Result<&TypeTree> {
        self.object_type(object)?
            .tree
            .as_ref()
            .ok_or_else(|| Error::Unsupported("file has no type trees".into()))
    }

    pub fn write(&self) -> Result<Vec<u8>> {
        self.serialize(None)
    }

    /// Like [`Self::write`], keeping large unmodified objects in place.
    pub fn write_parts(&self) -> Result<FileParts<'a>> {
        let mut parts = FileParts::default();
        let last = self.serialize(Some(&mut parts))?;
        parts.push(Cow::Owned(last));
        Ok(parts)
    }

    fn serialize(&self, mut parts: Option<&mut FileParts<'a>>) -> Result<Vec<u8>> {
        // The table precedes the payload. Compute offsets without building a
        // second copy of every mesh, texture and shader.
        let mut order: Vec<_> = self.objects.iter().enumerate().collect();
        order.sort_by_key(|(_, object)| object.rank);
        let mut starts = vec![0; order.len()];
        let mut size = 0usize;
        for &(index, object) in &order {
            size += object.gap.unwrap_or_default().len();
            size = size.next_multiple_of(self.align);
            if let Some(start) = starts.get_mut(index) {
                *start = size as u64;
            }
            size += object.data.len();
        }
        let mut out = EndianWriter::new(self.endian);
        let header_size = if self.format >= 22 { 48 } else { 20 };
        out.out.resize(header_size, 0);
        self.write_metadata(&mut out, &starts)?;

        let metadata_size = out.out.len() - header_size;
        out.bytes(self.data_gap.unwrap_or_default());
        out.align(self.data_align);
        let data_offset = out.out.len();
        let header = self.write_header(
            metadata_size,
            data_offset + size + self.tail.len(),
            data_offset,
        )?;
        for (to, from) in out.out.iter_mut().zip(header) {
            *to = from;
        }
        if parts.is_none() {
            out.out.reserve_exact(size + self.tail.len());
        }
        for (index, object) in order {
            out.bytes(object.gap.unwrap_or_default());
            if let Some(&start) = starts.get(index) {
                let written = parts.as_ref().map_or(0, |parts| parts.len());
                out.out.resize(data_offset + start as usize - written, 0);
            }
            // Coalesce small objects so the list stays short even for files
            // with many tiny components.
            if let Some(parts) = &mut parts
                && let Cow::Borrowed(bytes) = object.data
                && bytes.len() >= 16 * 1024
            {
                parts.push(Cow::Owned(std::mem::take(&mut out.out)));
                parts.push(Cow::Borrowed(bytes));
            } else {
                out.bytes(&object.data);
            }
        }
        out.bytes(self.tail);
        Ok(out.out)
    }

    fn write_metadata(&self, out: &mut EndianWriter, starts: &[u64]) -> Result<()> {
        out.cstr(&self.unity_version)?;
        out.le(self.raw_target.to_le_bytes());
        out.bytes(&[u8::from(self.has_type_trees)]);
        out.count(self.types.len())?;
        for kind in &self.types {
            kind.write(out, self.format, self.has_type_trees, false)?;
        }
        out.count(self.objects.len())?;
        for (object, start) in self.objects.iter().zip(starts) {
            out.align(4);
            out.le(object.path_id.to_le_bytes());
            if self.format >= 22 {
                out.le(start.to_le_bytes());
            } else {
                out.le(to_u32(*start)?.to_le_bytes());
            }
            out.le(to_u32(object.data.len() as u64)?.to_le_bytes());
            out.count(object.type_index)?;
        }
        out.count(self.script_types.len())?;
        for script in &self.script_types {
            out.le(script.file_index.to_le_bytes());
            out.align(4);
            out.le(script.path_id.to_le_bytes());
        }
        out.count(self.externals.len())?;
        for external in &self.externals {
            out.cstr(&external.asset_path)?;
            out.bytes(&external.guid);
            out.le(external.kind.to_le_bytes());
            out.cstr(&external.path)?;
        }
        if self.format >= 20 {
            out.count(self.ref_types.len())?;
            for kind in &self.ref_types {
                kind.write(out, self.format, self.has_type_trees, true)?;
            }
        }
        out.cstr(&self.user_information)
    }

    fn write_header(
        &self,
        metadata_size: usize,
        file_size: usize,
        data_offset: usize,
    ) -> Result<Vec<u8>> {
        let metadata_size = to_u32(metadata_size as u64)?;
        let (file_size, data_offset) = (file_size as u64, data_offset as u64);
        let [first, second, third] = if self.format >= 22 {
            self.header.legacy
        } else {
            [metadata_size, to_u32(file_size)?, to_u32(data_offset)?]
        };
        let mut out = EndianWriter::new(Endian::Big);
        for field in [first, second, self.format, third] {
            out.le(field.to_le_bytes());
        }
        out.bytes(&[u8::from(self.endian == Endian::Big)]);
        out.bytes(&self.header.reserved);
        if self.format >= 22 {
            out.le(metadata_size.to_le_bytes());
            for field in [file_size, data_offset, self.header.unknown] {
                out.le(field.to_le_bytes());
            }
        }
        Ok(out.out)
    }
}

impl SerializedType {
    fn has_script_id(class_id: i32, script_type_index: i16, is_ref: bool) -> bool {
        class_id == MONO_BEHAVIOUR || (is_ref && script_type_index >= 0)
    }

    fn parse(
        reader: &mut EndianReader,
        format: u32,
        has_type_trees: bool,
        is_ref: bool,
    ) -> Result<Self> {
        let class_id = reader.i32()?;
        let is_stripped = reader.bool()?;
        let script_type_index = i16::from_le_bytes(reader.le()?);
        let script_id = if Self::has_script_id(class_id, script_type_index, is_ref) {
            Some(reader.inner.array()?)
        } else {
            None
        };
        let type_hash = reader.inner.array()?;
        let tree = if has_type_trees {
            Some(TypeTree::parse(reader, format)?)
        } else {
            None
        };
        let mut dependencies = Vec::new();
        let mut ref_name = None;
        // These follow the type tree and are absent without one.
        if format >= 21 && has_type_trees {
            if is_ref {
                ref_name = Some(RefTypeName {
                    class: reader.cstr()?,
                    namespace: reader.cstr()?,
                    assembly: reader.cstr()?,
                });
            } else {
                for _ in 0..reader.count()? {
                    dependencies.push(reader.u32()?);
                }
            }
        }
        Ok(Self {
            class_id,
            is_stripped,
            script_type_index,
            script_id,
            type_hash,
            tree,
            dependencies,
            ref_name,
        })
    }

    fn write(
        &self,
        out: &mut EndianWriter,
        format: u32,
        has_type_trees: bool,
        is_ref: bool,
    ) -> Result<()> {
        let named = format >= 21 && has_type_trees && is_ref;
        let has_dependencies = format >= 21 && has_type_trees && !is_ref;
        if self.script_id.is_some()
            != Self::has_script_id(self.class_id, self.script_type_index, is_ref)
            || self.tree.is_some() != has_type_trees
            || self.ref_name.is_some() != named
            || !(self.dependencies.is_empty() || has_dependencies)
        {
            return Err(Error::Malformed(format!(
                "type {} has fields that do not fit its file",
                self.class_id
            )));
        }
        out.le(self.class_id.to_le_bytes());
        out.bytes(&[u8::from(self.is_stripped)]);
        out.le(self.script_type_index.to_le_bytes());
        out.bytes(self.script_id.as_ref().map_or(&[], |id| id.as_slice()));
        out.bytes(&self.type_hash);
        if let Some(tree) = &self.tree {
            tree.write(out, format)?;
        }
        if let Some(name) = &self.ref_name {
            out.cstr(&name.class)?;
            out.cstr(&name.namespace)?;
            out.cstr(&name.assembly)?;
        }
        if has_dependencies {
            out.count(self.dependencies.len())?;
            for dependency in &self.dependencies {
                out.le(dependency.to_le_bytes());
            }
        }
        Ok(())
    }
}

struct ObjectEntry {
    path_id: i64,
    start: u64,
    size: u32,
    type_index: usize,
}

fn object_entries(
    reader: &mut EndianReader,
    format: u32,
    types: usize,
) -> Result<Vec<ObjectEntry>> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..reader.count()? {
        reader.align(4)?;
        let entry = ObjectEntry {
            path_id: reader.i64()?,
            start: if format >= 22 {
                reader.u64()?
            } else {
                reader.u32()?.into()
            },
            size: reader.u32()?,
            type_index: reader.count()?,
        };
        if !seen.insert(entry.path_id) {
            return Err(Error::Malformed(format!(
                "duplicate object {}",
                entry.path_id
            )));
        }
        if entry.type_index >= types {
            return Err(Error::Malformed(format!("no type {}", entry.type_index)));
        }
        entries.push(entry);
    }
    Ok(entries)
}

/// Finds each object's bytes, the alignment they share, and what follows them.
fn locate_objects(
    entries: Vec<ObjectEntry>,
    data: &[u8],
) -> Result<(Vec<Object<'_>>, usize, &[u8])> {
    // Unity 2021.3 aligns objects to 8 bytes and 6000.0 to 16, in the same
    // format, so the alignment has to be inferred.
    let align = alignment(entries.iter().map(|entry| entry.start));
    let mut order: Vec<_> = entries.into_iter().enumerate().collect();
    // An empty object can share its start with the object after it.
    order.sort_by_key(|(_, entry)| (entry.start, entry.size));

    let mut objects = Vec::with_capacity(order.len());
    let mut end = 0;
    for (rank, (index, entry)) in order.into_iter().enumerate() {
        // Unity never overlaps objects. Allowing it would let a small file
        // expand into a huge one.
        let located = usize::try_from(entry.start).ok().and_then(|start| {
            let gap = data.get(end..start)?;
            let bytes = data.get(start..)?.get(..entry.size as usize)?;
            Some((gap, bytes, start))
        });
        let (gap, bytes, start) = located.ok_or_else(|| {
            Error::Malformed(format!(
                "object {} overlaps another or is out of bounds",
                entry.path_id
            ))
        })?;
        let gap = unusual_gap(gap, end, align);
        end = start + bytes.len();
        objects.push((
            index,
            Object {
                path_id: entry.path_id,
                type_index: entry.type_index,
                data: Cow::Borrowed(bytes),
                rank,
                gap,
            },
        ));
    }
    objects.sort_by_key(|(index, _)| *index);
    let objects = objects.into_iter().map(|(_, object)| object).collect();
    Ok((objects, align, data.get(end..).unwrap_or_default()))
}

/// The largest alignment, up to 16, that all `offsets` have.
fn alignment(offsets: impl Iterator<Item = u64>) -> usize {
    let bits = offsets.fold(DATA_ALIGN as u64, |bits, offset| bits | offset);
    1 << bits.trailing_zeros()
}

/// `gap`, unless it is only the zeros that align `pos` to `align`.
fn unusual_gap(gap: &[u8], pos: usize, align: usize) -> Option<&[u8]> {
    let usual = gap.len() == pos.next_multiple_of(align) - pos && gap.iter().all(|byte| *byte == 0);
    (!usual).then_some(gap)
}

fn no_object(path_id: i64) -> Error {
    Error::Malformed(format!("no object {path_id}"))
}

fn to_u32(size: u64) -> Result<u32> {
    size.try_into()
        .map_err(|_| Error::LimitExceeded(format!("{size} does not fit this format")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::type_tree::tests::blob;

    /// Lays a file out by hand, independently of [`SerializedFile::write`].
    struct Sample {
        format: u32,
        endian: Endian,
        align: usize,
        trees: bool,
        /// Extra bytes before the data section, before each object, and at the end.
        junk: [&'static [u8]; 3],
    }

    const SAMPLE: Sample = Sample {
        format: 21,
        endian: Endian::Little,
        align: 8,
        trees: true,
        junk: [b"", b"", b""],
    };

    fn text(endian: Endian, text: &str) -> Vec<u8> {
        let mut out = EndianWriter::new(endian);
        out.count(text.len()).unwrap();
        out.bytes(text.as_bytes());
        out.align(4);
        out.out
    }

    impl Sample {
        fn build(&self) -> Vec<u8> {
            let Self { format, endian, .. } = *self;
            let mut data = Vec::new();
            let mut place = |bytes: &[u8]| {
                data.extend(self.junk[1]);
                data.resize(data.len().next_multiple_of(self.align), 0);
                let start = data.len();
                data.extend(bytes);
                (start, bytes.len())
            };
            // Data order differs from table order, and one object is empty.
            let third = place(&text(endian, "third"));
            let second = place(&[]);
            let first = place(&text(endian, "first object"));
            data.extend(self.junk[2]);

            let mut out = EndianWriter::new(endian);
            let header_size = if format >= 22 { 48 } else { 20 };
            out.bytes(&vec![0; header_size]);
            out.bytes(b"2019.4.28f1\0");
            out.le(19i32.to_le_bytes());
            out.bytes(&[u8::from(self.trees)]);

            let tree = |out: &mut EndianWriter, root| {
                if self.trees {
                    let rows = [
                        (0, root, "Base", -1, 0),
                        (1, "string", "m_Name", -1, 0),
                        (2, "Array", "Array", -1, 0x4000),
                        (3, "int", "size", 4, 0),
                        (3, "char", "data", 1, 0),
                    ];
                    out.bytes(&blob(&rows, format, endian));
                }
            };
            out.count(2).unwrap();
            for (class_id, script, root) in [(49i32, -1i16, "TextAsset"), (114, 0, "Script")] {
                out.le(class_id.to_le_bytes());
                out.bytes(&[0]);
                out.le(script.to_le_bytes());
                out.bytes(&vec![0xab; if class_id == 114 { 32 } else { 16 }]);
                tree(&mut out, root);
                if format >= 21 && self.trees {
                    out.count(1).unwrap();
                    out.count(0).unwrap();
                }
            }
            out.count(3).unwrap();
            for (path_id, (start, size), kind) in [(-5i64, first, 0), (1, second, 1), (9, third, 1)]
            {
                out.align(4);
                out.le(path_id.to_le_bytes());
                if format >= 22 {
                    out.le((start as u64).to_le_bytes());
                } else {
                    out.le((start as u32).to_le_bytes());
                }
                out.le((size as u32).to_le_bytes());
                out.count(kind).unwrap();
            }
            out.count(1).unwrap();
            out.le(1i32.to_le_bytes());
            out.align(4);
            out.le(77i64.to_le_bytes());
            out.count(1).unwrap();
            out.bytes(b"\0");
            out.bytes(&[3; 16]);
            out.le(2i32.to_le_bytes());
            out.bytes(b"library/unity default resources\0");
            if format >= 20 {
                out.count(1).unwrap();
                out.le((-1i32).to_le_bytes());
                out.bytes(&[0]);
                out.le(0i16.to_le_bytes());
                out.bytes(&[0xcd; 32]);
                tree(&mut out, "Ref");
                if format >= 21 && self.trees {
                    out.bytes(b"Class\0Name.Space\0Assembly\0");
                }
            }
            out.bytes(b"info\0");

            let metadata_size = out.out.len() - header_size;
            out.bytes(self.junk[0]);
            out.align(16);
            let data_offset = out.out.len();
            out.bytes(&data);
            let mut out = out.out;
            let file_size = out.len();
            set_header(&mut out, format, metadata_size, file_size, data_offset);
            out[16] = u8::from(endian == Endian::Big);
            out
        }
    }

    fn set_header(out: &mut [u8], format: u32, metadata: usize, file: usize, data: usize) {
        let mut put = |at: usize, bytes: &[u8]| out[at..at + bytes.len()].copy_from_slice(bytes);
        put(8, &format.to_be_bytes());
        if format >= 22 {
            put(20, &(metadata as u32).to_be_bytes());
            put(24, &(file as u64).to_be_bytes());
            put(32, &(data as u64).to_be_bytes());
        } else {
            put(0, &(metadata as u32).to_be_bytes());
            put(4, &(file as u32).to_be_bytes());
            put(12, &(data as u32).to_be_bytes());
        }
    }

    fn parse(input: &[u8]) -> Result<SerializedFile<'_>> {
        SerializedFile::parse(input, &Limits::default())
    }

    #[test]
    fn round_trips_every_format_and_byte_order() {
        for format in 17..=22 {
            for endian in [Endian::Little, Endian::Big] {
                for (align, trees) in [(8, true), (16, true), (8, false)] {
                    let input = Sample {
                        format,
                        endian,
                        align,
                        trees,
                        ..SAMPLE
                    }
                    .build();
                    let file = parse(&input).unwrap();
                    assert_eq!(file.write().unwrap(), input);
                    assert_eq!((file.format(), file.endian()), (format, endian));
                    assert_eq!(file.target(), BuildTarget::Windows);
                    assert_eq!(file.user_information, "info");
                    assert_eq!(file.externals[0].path, "library/unity default resources");
                    assert_eq!(file.script_types[0].path_id, 77);
                    assert_eq!(file.ref_types.len(), usize::from(format >= 20));

                    let object = file.object(-5).unwrap();
                    assert_eq!(object.data, text(endian, "first object"));
                    assert_eq!(file.object_type(object).unwrap().class_id, 49);
                    let value = file.read_object(object, &Limits::default());
                    if trees {
                        let value = value.unwrap();
                        assert_eq!(value.get("m_Name").unwrap().as_str(), Some("first object"));
                    } else {
                        assert!(matches!(value, Err(Error::Unsupported(_))));
                    }
                }
            }
        }
    }

    #[test]
    fn unusual_layouts_are_preserved() {
        for junk in [
            [&b"\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"[..], b"", b""],
            [b"", b"junk", b""],
            [b"", b"\0\0\0\0\0\0\0\0\0", b"tail"],
        ] {
            for align in [1, 4, 8, 16] {
                let input = Sample {
                    align,
                    junk,
                    ..SAMPLE
                }
                .build();
                assert_eq!(parse(&input).unwrap().write().unwrap(), input);
            }
        }
    }

    #[test]
    fn splitting_large_objects_keeps_offsets_padding_and_tail() {
        let input = Sample {
            align: 16,
            junk: [b"x", b"gap", b"tail"],
            ..SAMPLE
        }
        .build();
        let mut file = parse(&input).unwrap();
        file.replace_bytes(9, vec![47; 100_011]).unwrap();
        file.replace_bytes(-5, vec![66; 80_033]).unwrap();
        let input = file.write().unwrap();
        let mut file = parse(&input).unwrap();
        file.replace_bytes(1, vec![1; 35]).unwrap();
        let chunks = file.write_parts().unwrap();
        let pieces: Vec<_> = chunks.chunks().collect();
        assert!(
            pieces
                .iter()
                .any(|piece| std::ptr::eq(*piece, file.object(9).unwrap().data.as_ref()))
        );
        assert_eq!(pieces.concat(), file.write().unwrap());
        assert_eq!(chunks.len(), file.write().unwrap().len());
    }

    #[test]
    fn replacing_objects_moves_the_rest() {
        for (align, junk) in [(8, SAMPLE.junk), (16, SAMPLE.junk), (8, [b"x", b"y", b"z"])] {
            let input = Sample {
                align,
                junk,
                ..SAMPLE
            }
            .build();
            let mut file = parse(&input).unwrap();
            let limits = Limits::default();
            let mut value = file.read_object(file.object(9).unwrap(), &limits).unwrap();
            *value.field_mut("m_Name").unwrap() = Value::String(vec![b'n'; 101]);
            file.replace_object(9, &value).unwrap();
            file.replace_bytes(1, vec![1, 2, 3]).unwrap();
            assert!(file.replace_bytes(2, Vec::new()).is_err());
            file.unity_version.push_str("-longer");
            file.raw_target = 13;

            let output = file.write().unwrap();
            let again = parse(&output).unwrap();
            assert_eq!(again.target(), BuildTarget::Android);
            assert_eq!(again.unity_version, "2019.4.28f1-longer");
            assert_eq!(
                again.read_object(&again.objects[2], &limits).unwrap(),
                value
            );
            assert_eq!(&*again.objects[1].data, [1, 2, 3]);
            assert_eq!(again.objects[0].data, file.objects[0].data);
            for object in &again.objects {
                let start = object.data.as_ptr() as usize - output.as_ptr() as usize;
                let data_offset = u32::from_be_bytes(output[12..16].try_into().unwrap());
                assert!((start - data_offset as usize).is_multiple_of(align));
            }
            assert_eq!(again.write().unwrap(), output);
        }
    }

    #[test]
    fn every_truncation_is_an_error() {
        for format in [17, 21, 22] {
            let input = Sample { format, ..SAMPLE }.build();
            let file = parse(&input).unwrap();
            let header_size = if format >= 22 { 48 } else { 20 };
            let mut metadata = EndianWriter::new(Endian::Little);
            file.write_metadata(&mut metadata, &[0; 3]).unwrap();
            for len in 0..input.len() {
                assert!(parse(&input[..len]).is_err());
                if len < header_size {
                    continue;
                }
                // Correct the header, so that truncation is found further in.
                let mut cut = input[..len].to_vec();
                let metadata = metadata.out.len().min(len - header_size);
                let data = (header_size + metadata).next_multiple_of(16).min(len);
                set_header(&mut cut, format, metadata, len, data);
                assert!(parse(&cut).is_err(), "format {format}, {len} bytes");
            }
        }
    }

    #[test]
    fn damaged_files_fail_or_round_trip() {
        let limits = Limits::default();
        let mut parsed = 0;
        for format in [17, 22] {
            for endian in [Endian::Little, Endian::Big] {
                let input = Sample {
                    format,
                    endian,
                    ..SAMPLE
                }
                .build();
                for at in 0..input.len() {
                    for flip in [1, 2, 4, 0x40, 0x80, 0xff] {
                        let mut bad = input.clone();
                        bad[at] ^= flip;
                        let Ok(file) = parse(&bad) else { continue };
                        parsed += 1;
                        assert_eq!(file.write().unwrap(), bad, "byte {at} ^ {flip:#x}");
                        for object in &file.objects {
                            if let Ok(value) = file.read_object(object, &limits) {
                                let tree = file.object_tree(object).unwrap();
                                let bytes = write_value(tree, &value, endian).unwrap();
                                assert_eq!(bytes, *object.data);
                            }
                        }
                    }
                }
            }
        }
        assert!(parsed > 1000);
    }

    #[test]
    fn rejects_overlapping_and_duplicate_objects() {
        let input = SAMPLE.build();
        let mut entry = 77i64.to_le_bytes().to_vec();
        entry.splice(0..0, 1i32.to_le_bytes());
        // The table's three 20-byte entries end just before the script count.
        let scripts = input.windows(12).position(|bytes| bytes == entry).unwrap();
        let table = scripts - 4 - 60;

        let mut duplicate = input.clone();
        duplicate.copy_within(table..table + 8, table + 20);
        let mut overlap = input.clone();
        overlap.copy_within(table + 48..table + 52, table + 8);
        for bad in [duplicate, overlap] {
            assert!(matches!(parse(&bad), Err(Error::Malformed(_))));
        }
    }

    #[test]
    fn rejects_other_formats() {
        for format in [0, 16, 23] {
            let mut input = SAMPLE.build();
            input[8..12].copy_from_slice(&u32::to_be_bytes(format));
            assert!(matches!(parse(&input), Err(Error::Unsupported(_))));
        }
    }

    #[test]
    fn can_add_remove_objects_and_add_type() {
        let input = SAMPLE.build();
        let mut file = parse(&input).unwrap();
        let tree = SerializedFile::build_type_tree(&[(0, "int", "Base", 4, 0, 0, 1)]).unwrap();
        let ty = file
            .add_type(SerializedType {
                class_id: 114,
                is_stripped: false,
                script_type_index: -1,
                script_id: Some([7; 16]),
                type_hash: [9; 16],
                tree: Some(tree),
                dependencies: vec![],
                ref_name: None,
            })
            .unwrap();
        file.add_value(9002, ty, &Value::I32(7)).unwrap();
        assert!(file.add_object(9002, ty, vec![]).is_err());
        assert!(file.add_object(9003, usize::MAX, vec![]).is_err());
        file.add_value(9003, ty, &Value::I32(-7)).unwrap();
        file.replace_typed_value(9003, ty, &Value::I32(8)).unwrap();
        assert!(SerializedFile::build_type_tree(&[(2, "int", "Base", 4, 0, 0, 1)]).is_err());
        assert!(file.remove_object(9002));
        assert!(!file.remove_object(9002));
        let output = file.write().unwrap();
        let parsed = parse(&output).unwrap();
        assert_eq!(parsed.types.len(), file.types.len());
        assert_eq!(parsed.script_types.len(), file.script_types.len());
        assert_eq!(
            parsed
                .read_object(parsed.object(9003).unwrap(), &Limits::default())
                .unwrap(),
            Value::I32(8)
        );
    }
}
