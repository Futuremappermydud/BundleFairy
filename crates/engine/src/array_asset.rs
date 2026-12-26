//! Inline RGBA8 arrays for bundles that use the Unity 2019.4 player layout.

use bundle_fairy_core::{Error, Result};
use bundle_fairy_unity::{Endian, SerializedFile, SerializedType, Value, write_value};

const ARRAY: i32 = 187;
const HASH: [u8; 16] = [
    0x5b, 0xe4, 0x81, 0x5b, 0x23, 0x52, 0x65, 0x0c, 0x28, 0xa1, 0x00, 0xf9, 0x9f, 0xb2, 0x76, 0x9d,
];

// Built-in Texture2DArray v2. In format 21 the StreamingInfo offset is u32.
// Do not use this tree for newer layouts with a 64-bit offset.
type Row = (u8, &'static str, &'static str, i32, u32, u8, u16);
const ROWS: &[Row] = &[
    (0, "Texture2DArray", "Base", -1, 0x8000, 0, 2),
    (1, "string", "m_Name", -1, 0x88001, 0, 1),
    (2, "Array", "Array", -1, 0x84001, 1, 1),
    (3, "int", "size", 4, 0x80001, 0, 1),
    (3, "char", "data", 1, 0x80001, 0, 1),
    (1, "int", "m_ForcedFallbackFormat", 4, 0, 0, 1),
    (1, "bool", "m_DownscaleFallback", 1, 0x4000, 0, 1),
    (1, "int", "m_ColorSpace", 4, 0x10, 0, 1),
    (1, "int", "m_Format", 4, 0x10, 0, 1),
    (1, "int", "m_Width", 4, 0x10, 0, 1),
    (1, "int", "m_Height", 4, 0x10, 0, 1),
    (1, "int", "m_Depth", 4, 0x10, 0, 1),
    (1, "int", "m_MipCount", 4, 0x10, 0, 1),
    (1, "unsigned int", "m_DataSize", 4, 0x10, 0, 1),
    (1, "GLTextureSettings", "m_TextureSettings", 24, 0, 0, 2),
    (2, "int", "m_FilterMode", 4, 0, 0, 1),
    (2, "int", "m_Aniso", 4, 0, 0, 1),
    (2, "float", "m_MipBias", 4, 0, 0, 1),
    (2, "int", "m_WrapU", 4, 0, 0, 1),
    (2, "int", "m_WrapV", 4, 0, 0, 1),
    (2, "int", "m_WrapW", 4, 0, 0, 1),
    (1, "bool", "m_IsReadable", 1, 0x4000, 0, 1),
    (1, "TypelessData", "image data", -1, 0x4001, 1, 1),
    (2, "int", "size", 4, 0x1, 0, 1),
    (2, "UInt8", "data", 1, 0x1, 0, 1),
    (1, "StreamingInfo", "m_StreamData", -1, 0x8000, 0, 1),
    (2, "unsigned int", "offset", 4, 0, 0, 1),
    (2, "unsigned int", "size", 4, 0, 0, 1),
    (2, "string", "path", -1, 0x8000, 0, 1),
    (3, "Array", "Array", -1, 0x4001, 1, 1),
    (4, "int", "size", 4, 0x1, 0, 1),
    (4, "char", "data", 1, 0x1, 0, 1),
];

fn unsupported() -> Error {
    Error::Unsupported("unverified Texture2DArray layout".into())
}

fn existing_type(file: &SerializedFile<'_>) -> Result<Option<usize>> {
    if file.format() != 21 || file.unity_version != "2019.4.28f1" || file.endian() != Endian::Little
    {
        return Err(unsupported());
    }
    let mut index = None;
    for (i, kind) in file
        .types
        .iter()
        .enumerate()
        .filter(|(_, k)| k.class_id == ARRAY)
    {
        let nodes = kind.tree.as_ref().ok_or_else(unsupported)?.nodes();
        // String offsets can differ between otherwise identical type trees.
        if kind.type_hash != HASH
            || kind.is_stripped
            || kind.script_type_index != -1
            || kind.script_id.is_some()
            || !kind.dependencies.is_empty()
            || kind.ref_name.is_some()
            || nodes.len() != ROWS.len()
            || nodes.iter().zip(ROWS).enumerate().any(|(j, (node, row))| {
                node.index != j as i32
                    || node.ref_type_hash != 0
                    || (
                        node.level,
                        node.type_name.as_ref(),
                        node.name.as_ref(),
                        node.byte_size,
                        node.meta_flags,
                        node.type_flags,
                        node.version,
                    ) != *row
            })
        {
            return Err(unsupported());
        }
        index.get_or_insert(i);
    }
    Ok(index)
}

fn fields<const N: usize>(items: [(&str, Value); N]) -> Value {
    Value::Struct(
        items
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}

/// The caller supplies matching RGBA8 layers, each in largest-to-smallest mip order.
pub(crate) fn create(
    file: &mut SerializedFile<'_>,
    id: i64,
    name: &str,
    template: &Value,
    layers: u32,
    rgba: Vec<u8>,
) -> Result<()> {
    let existing = existing_type(file)?;
    if id == 0 || file.object(id).is_some() {
        return Err(Error::Malformed("invalid texture array path ID".into()));
    }
    let copy = |field: &str| template.get(field).cloned().ok_or_else(unsupported);
    let dimension = |key: &str| match template.get(key) {
        Some(Value::I32(n)) if *n > 0 => Ok(*n as u32),
        _ => Err(Error::Malformed(format!("invalid texture {key}"))),
    };
    let width = dimension("m_Width")?;
    let height = dimension("m_Height")?;
    let mips = dimension("m_MipCount")?;
    // Only the 2D slice shrinks. Every mip retains every layer.
    let texels = bundle_fairy_texture::volume_texels([width, height, 1], mips)?;
    let expected = texels.checked_mul(4 * u64::from(layers));
    if layers == 0 || expected != Some(rgba.len() as u64) {
        return Err(Error::Malformed(
            "inconsistent RGBA8 texture array size".into(),
        ));
    }
    // The inline byte array has a signed length even though m_DataSize is unsigned.
    let size = i32::try_from(rgba.len())
        .map_err(|_| Error::Unsupported("texture array too large".into()))?;
    let color = copy("m_ColorSpace")?;
    let format = match color {
        Value::I32(1) => 4, // R8G8B8A8_SRGB
        Value::I32(0) => 8, // R8G8B8A8_UNorm
        _ => return Err(Error::Unsupported("unknown texture color space".into())),
    };
    let value = fields([
        ("m_Name", Value::String(name.as_bytes().to_vec())),
        ("m_ForcedFallbackFormat", copy("m_ForcedFallbackFormat")?),
        ("m_DownscaleFallback", copy("m_DownscaleFallback")?),
        ("m_ColorSpace", color),
        ("m_Format", Value::I32(format)),
        ("m_Width", Value::I32(width as i32)),
        ("m_Height", Value::I32(height as i32)),
        ("m_Depth", Value::I32(layers as i32)),
        ("m_MipCount", Value::I32(mips as i32)),
        ("m_DataSize", Value::U32(size as u32)),
        ("m_TextureSettings", copy("m_TextureSettings")?),
        ("m_IsReadable", copy("m_IsReadable")?),
        ("image data", Value::Bytes(rgba)),
        (
            "m_StreamData",
            fields([
                ("offset", Value::U32(0)),
                ("size", Value::U32(0)),
                ("path", Value::String(Vec::new())),
            ]),
        ),
    ]);
    if let Some(index) = existing {
        return file.add_value(id, index, &value);
    }
    // Encode before appending a type so invalid sampler metadata cannot leave a partial edit.
    let tree = SerializedFile::build_type_tree(ROWS)?;
    let data = write_value(&tree, &value, file.endian())?;
    let index = file
        .add_type(SerializedType {
            class_id: ARRAY,
            type_hash: HASH,
            script_id: None,
            script_type_index: -1,
            is_stripped: false,
            tree: Some(tree),
            dependencies: Vec::new(),
            ref_name: None,
        })
        .map_err(|_| unsupported())?;
    file.add_object(id, index, data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bundle_fairy_core::Limits;

    fn empty() -> Result<SerializedFile<'static>> {
        // Empty format-21 Windows file with type trees enabled. Five empty tables.
        const FILE: &[u8] = b"\0\0\0\x26\0\0\0\x40\0\0\0\x15\0\0\0\x40\0\0\0\0\
            2019.4.28f1\0\x13\0\0\0\x01\
            \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
            \0\0\0\0\0\0";
        SerializedFile::parse(FILE, &Limits::default())
    }

    fn template(color: i32) -> Value {
        fields([
            ("m_Width", Value::I32(3)),
            ("m_Height", Value::I32(2)),
            ("m_MipCount", Value::I32(2)),
            ("m_ColorSpace", Value::I32(color)),
            ("m_DownscaleFallback", Value::Bool(false)),
            ("m_ForcedFallbackFormat", Value::I32(4)),
            ("m_IsReadable", Value::Bool(false)),
            (
                "m_TextureSettings",
                fields([
                    ("m_FilterMode", Value::I32(2)),
                    ("m_Aniso", Value::I32(4)),
                    ("m_MipBias", Value::F32(-0.5)),
                    ("m_WrapU", Value::I32(0)),
                    ("m_WrapV", Value::I32(1)),
                    ("m_WrapW", Value::I32(2)),
                ]),
            ),
        ])
    }

    #[test]
    fn writes_inline_layers_and_reuses_the_type() -> Result<()> {
        let mut file = empty()?;
        // 3x2 + 1x1 at four bytes per texel, twice.
        let bytes: Vec<u8> = (0..56).collect();
        for (id, color) in [(7, 1), (-2, 0)] {
            create(&mut file, id, "array", &template(color), 2, bytes.clone())?;
        }
        let encoded = file.write()?;
        let limits = Limits::default();
        let saved = SerializedFile::parse(&encoded, &limits)?;
        assert_eq!(saved.types.len(), 1);
        assert_eq!(existing_type(&saved)?, Some(0));
        for (id, format) in [(7, 4), (-2, 8)] {
            let object = saved.object(id).ok_or_else(unsupported)?;
            let value = saved.read_object(object, &limits)?;
            assert_eq!(value.field("m_Format")?, &Value::I32(format));
            assert_eq!(value.field("m_Depth")?, &Value::I32(2));
            assert_eq!(value.field("m_MipCount")?, &Value::I32(2));
            assert_eq!(value.field("m_DataSize")?, &Value::U32(56));
            assert_eq!(
                value.field("image data")?.as_bytes(),
                Some(bytes.as_slice())
            );
            assert_eq!(
                value.field("m_TextureSettings")?,
                template(1).field("m_TextureSettings")?
            );
            let stream = value.field("m_StreamData")?;
            assert_eq!(stream.field("offset")?, &Value::U32(0));
            assert_eq!(stream.field("size")?, &Value::U32(0));
            assert_eq!(stream.field("path")?.as_str(), Some(""));
        }
        Ok(())
    }

    #[test]
    fn rejects_incompatible_layouts_and_partial_data_before_editing() -> Result<()> {
        let mut file = empty()?;
        let input = template(1);
        for (layers, len) in [(0, 0), (1, 27), (2, 52), (2, 57), (u32::MAX, 4)] {
            assert!(create(&mut file, 1, "array", &input, layers, vec![0; len]).is_err());
        }
        assert!(matches!(
            create(&mut file, 1, "array", &template(2), 1, vec![0; 28]),
            Err(Error::Unsupported(_))
        ));
        file.unity_version = "2021.3.0f1".into();
        assert!(matches!(
            create(&mut file, 1, "array", &input, 1, vec![0; 28]),
            Err(Error::Unsupported(_))
        ));
        assert!(file.types.is_empty() && file.objects.is_empty());
        let mut file = empty()?;
        create(&mut file, 1, "array", &input, 1, vec![0; 28])?;
        assert!(create(&mut file, 1, "array", &input, 1, vec![0; 28]).is_err());
        // The hash alone cannot establish that a tree contains the verified fields.
        file.types.first_mut().ok_or_else(unsupported)?.tree = Some(
            SerializedFile::build_type_tree(&[(0, "int", "Base", 4, 0, 0, 1)])?,
        );
        assert!(matches!(
            create(&mut file, 2, "array", &input, 1, vec![0; 28]),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(file.types.len(), 1);
        assert_eq!(file.objects.len(), 1);
        Ok(())
    }
}
