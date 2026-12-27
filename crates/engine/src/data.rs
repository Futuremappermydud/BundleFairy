//! Moves everything but shaders between Windows and Android: textures, and the
//! resource files that hold them, sounds and videos.

use std::{borrow::Cow, collections::BTreeMap};

use bundle_fairy_core::{Error, Fidelity, Limits, Pipeline, Platform, ReportEntry, Result};
use bundle_fairy_texture::{
    Layout, Source, Target, bc6h_to_rgba_half, rgba_half_size, to_bc, to_etc2, to_rgba, to_rgba8,
    uncrunch, unpack_bgr565_volume,
};
use bundle_fairy_unity::{Bundle, FileParts, SerializedFile, Value};

use crate::shader_object::{integer, set_integer};

pub(crate) mod layers;

const TEXTURE_2D: i32 = 28;
const RENDER_TEXTURE: i32 = 84;
const CUBEMAP: i32 = 89;
const TEXTURE_3D: i32 = 117;
const TEXTURE_ARRAY: i32 = 187;
const CUBEMAP_ARRAY: i32 = 188;
const B5G6R5_UNORM_PACK16: i64 = 69;
const RGBA32_SFLOAT: i64 = 52;
const RGBA8_SNORM: i64 = 12;
const RGBA16_SFLOAT: i64 = 48;
const VIDEO: i32 = 329;
const ASSET_BUNDLE: i32 = 142;

// Unity's texture formats.
const ALPHA8: i64 = 1;
const RGB24: i64 = 3;
const RGBA32: i64 = 4;
const ARGB32: i64 = 5;
const DXT1: i64 = 10;
const DXT3: i64 = 11;
const DXT5: i64 = 12;
const RGBA_HALF: i64 = 17;
const BC6H: i64 = 24;
const BC7: i64 = 25;
const BC4: i64 = 26;
const BC5: i64 = 27;
const DXT1_CRUNCHED: i64 = 28;
const DXT5_CRUNCHED: i64 = 29;
const ETC1: i64 = 34;
const EAC_R: i64 = 41;
const EAC_RG: i64 = 43;
const ETC2_RGB: i64 = 45;
const ETC2_RGBA1: i64 = 46;
const ETC2_RGBA8: i64 = 47;
const R8: i64 = 63;
/// Formats that both platforms read.
const PORTABLE: [i64; 4] = [ALPHA8, RGB24, RGBA32, R8];

/// Alignment of each piece of data in a resource file.
const RESOURCE_ALIGN: usize = 16;

/// Checks that a finished file has only formats supported on its target.
pub fn check(
    file: &SerializedFile,
    bundle: &Bundle,
    target: Platform,
    limits: &Limits,
) -> Result<()> {
    let compressed: &[i64] = match target {
        Platform::Android => &[ETC1, EAC_R, EAC_RG, ETC2_RGB, ETC2_RGBA1, ETC2_RGBA8],
        Platform::Windows => &[DXT1, DXT3, DXT5, BC4, BC5, BC6H, BC7, ARGB32],
    };
    for object in &file.objects {
        let class = file.object_type(object)?.class_id;
        let value = file.read_fields(object, limits, |field| {
            stream_field(field) || matches!(field, "m_TextureFormat" | "m_Format")
        })?;
        let streamed = Stream::of(&value)?
            .map(|stream| stream.read(bundle))
            .transpose()?;
        if [TEXTURE_2D, CUBEMAP].contains(&class) {
            let format = integer(&value, "m_TextureFormat")?;
            if format == RGBA_HALF {
                let value = file.read_object(object, limits)?;
                check_hdr(
                    &value,
                    class,
                    texture_bytes(&value, streamed)?,
                    format,
                    limits,
                )?;
            } else if !PORTABLE.contains(&format) && !compressed.contains(&format) {
                return Err(Error::Malformed("converted texture did not verify".into()));
            }
        } else if class == TEXTURE_3D && integer(&value, "m_Format")? == RGBA32_SFLOAT {
            check_float_volume(&file.read_object(object, limits)?, streamed, limits)?;
        } else if matches!(class, TEXTURE_3D | TEXTURE_ARRAY | CUBEMAP_ARRAY)
            && !matches!(integer(&value, "m_Format")?, 1..=8)
        {
            return Err(Error::Malformed(
                "converted GraphicsFormat did not verify".into(),
            ));
        }
    }
    Ok(())
}

/// Resource files built again, as their contents move when sizes change.
#[derive(Default)]
pub struct Resources<'a> {
    pub files: BTreeMap<String, FileParts<'a>>,
    total: u64,
    /// The BiRP profile keeps data channels exact even when its extra
    /// allowance for expanding DXT images has been spent.
    birp_budget: Option<usize>,
}

impl<'a> Resources<'a> {
    pub fn for_android(pipeline: Pipeline) -> Self {
        Self {
            // Shared by inline and streamed textures across all serialized files.
            birp_budget: (pipeline == Pipeline::BuiltIn).then_some(16 << 20),
            ..Self::default()
        }
    }

    /// Returns the offset of the data in the new file.
    fn push(&mut self, path: &str, data: Cow<'a, [u8]>, limits: &Limits) -> Result<u64> {
        let file = self.files.entry(path.to_owned()).or_default();
        // Several objects may share data, so the input's size is no bound.
        self.total = self
            .total
            .saturating_add((data.len() + RESOURCE_ALIGN) as u64);
        limits.check_unpacked(self.total)?;
        let padding = file.len().next_multiple_of(RESOURCE_ALIGN) - file.len();
        let zeros = [0; RESOURCE_ALIGN].get(..padding).unwrap_or_default();
        file.push(Cow::Borrowed(zeros));
        let offset = file.len() as u64;
        file.push(data);
        Ok(offset)
    }
}

/// The names Unity gives a reference to a resource file: the field that holds
/// it, then its path, offset and size. Textures and meshes use the first,
/// sounds the second and videos the third.
const STREAMS: [(&str, [&str; 3]); 3] = [
    ("m_StreamData", ["path", "offset", "size"]),
    ("m_Resource", ["m_Source", "m_Offset", "m_Size"]),
    ("m_ExternalResources", ["m_Source", "m_Offset", "m_Size"]),
];

fn stream_field(name: &str) -> bool {
    STREAMS.iter().any(|(field, _)| *field == name)
}

/// Where an object keeps data outside the serialized file.
struct Stream {
    field: &'static str,
    names: [&'static str; 3],
    /// Name of the file in the bundle.
    path: String,
    offset: u64,
    size: u64,
}

impl Stream {
    /// Returns `None` if the object holds all of its data itself.
    fn of(value: &Value) -> Result<Option<Self>> {
        let mut known = STREAMS.iter();
        let found = known.find_map(|(field, names)| Some((*field, *names, value.get(field)?)));
        let Some((field, names, stream)) = found else {
            return Ok(None);
        };
        // Another class could use the same name for something else.
        if names.iter().any(|name| stream.get(name).is_none()) {
            return Ok(None);
        }
        let [path, offset, size] = names;
        let number = |name| {
            let value = stream.field(name)?.as_u64();
            value.ok_or_else(|| Error::Malformed(format!("stream {name}")))
        };
        let (offset, size) = (number(offset)?, number(size)?);
        if size == 0 {
            return Ok(None);
        }
        // As in `archive:/CAB-0123/CAB-0123.resS`.
        let path = stream.field(path)?.as_str().unwrap_or_default();
        let name = path.rsplit('/').next().unwrap_or_default();
        Ok(Some(Self {
            field,
            names,
            path: name.to_owned(),
            offset,
            size,
        }))
    }

    fn read<'a>(&self, bundle: &'a Bundle) -> Result<&'a [u8]> {
        let file = bundle.files.iter().find(|file| file.path == self.path);
        let file = file
            .ok_or_else(|| Error::Unsupported(format!("data outside the bundle: {}", self.path)))?;
        let end = self.offset.checked_add(self.size);
        let range = usize::try_from(self.offset)
            .ok()
            .zip(end.and_then(|end| usize::try_from(end).ok()));
        range
            .and_then(|(start, end)| bundle.contents(file).get(start..end))
            .ok_or_else(|| Error::Malformed(format!("data is outside {}", self.path)))
    }
}

/// GLES may support sampling signed normalized textures without supporting
/// them as color attachments. Unity can fail to allocate RGBA8 SNorm before
/// generating the first mip. Half floats keep all four channels and the sign.
fn adapt_render_texture(value: &mut Value, entries: &mut Vec<ReportEntry>) -> Result<bool> {
    // Older layouts use RenderTextureFormat instead of GraphicsFormat.
    // The same numeric value can represent an unrelated format there.
    if value.get("m_DepthFormat").is_none()
        || value.get("m_ColorFormat").is_none()
        || integer(value, "m_ColorFormat")? != RGBA8_SNORM
    {
        return Ok(false);
    }
    set_integer(value.field_mut("m_ColorFormat")?, RGBA16_SFLOAT)?;
    entries.push(ReportEntry {
        kind: "render_texture".into(),
        name: value.field("m_Name")?.as_str().unwrap_or_default().to_owned(),
        fidelity: Fidelity::Translated,
        note: Some(
            "RGBA8 SNorm to RGBA16 SFloat for GLES rendering. Signed values are preserved, but writes no longer clamp to [-1, 1]."
                .into(),
        ),
    });
    Ok(true)
}

/// Converts textures for `target`, and moves everything else that is in the
/// same files. `name` replaces the name that the bundle gives itself.
pub fn convert<'a>(
    file: &mut SerializedFile,
    bundle: &'a Bundle,
    resources: &mut Resources<'a>,
    name: Option<&str>,
    target: Platform,
    limits: &Limits,
    entries: &mut Vec<ReportEntry>,
) -> Result<()> {
    for index in 0..file.objects.len() {
        let object = file
            .objects
            .get(index)
            .ok_or_else(|| Error::Malformed("missing object".into()))?;
        let class = file.object_type(object)?.class_id;
        // Most objects need only their stream reference. Avoid building a
        // Value for every vertex in a mesh or every field of a shader.
        let edit = matches!(
            class,
            TEXTURE_2D | CUBEMAP | TEXTURE_3D | TEXTURE_ARRAY | CUBEMAP_ARRAY | VIDEO
        ) || (class == RENDER_TEXTURE && resources.birp_budget.is_some())
            || (class == ASSET_BUNDLE && name.is_some());
        let mut value = if edit {
            file.read_object(object, limits)?
        } else {
            file.read_fields(object, limits, stream_field)?
        };
        let mut changed = false;
        if class == RENDER_TEXTURE && target == Platform::Android && resources.birp_budget.is_some()
        {
            changed = adapt_render_texture(&mut value, entries)?;
        }
        if class == ASSET_BUNDLE
            && let Some(name) = name
        {
            for field in ["m_Name", "m_AssetBundleName"] {
                *value.field_mut(field)? = Value::String(name.as_bytes().to_vec());
            }
            changed = true;
        }

        let stream = Stream::of(&value)?;
        let streamed = stream
            .as_ref()
            .map(|stream| stream.read(bundle))
            .transpose()?;
        let mut converted = None;
        if [TEXTURE_2D, CUBEMAP].contains(&class) {
            let data = texture_bytes(&value, streamed)?;
            converted = convert_texture(
                &value,
                class,
                data,
                target,
                limits,
                resources.birp_budget.as_mut(),
            )?;
            let fidelity = if converted.is_some() {
                Fidelity::Translated
            } else {
                Fidelity::Exact
            };
            let note = converted.as_ref().map(|item| item.note.into());
            entries.push(ReportEntry {
                kind: "texture".into(),
                name: value
                    .field("m_Name")?
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                fidelity,
                note,
            });
        }
        if class == VIDEO {
            entries.push(ReportEntry {
                kind: "video".into(),
                name: value
                    .field("m_Name")?
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                fidelity: Fidelity::Exact,
                note: Some("the same video; whether the device can play it is not checked".into()),
            });
        }
        let data = if let Some(converted) = converted {
            set_integer(value.field_mut("m_TextureFormat")?, converted.format)?;
            set_integer(
                value.field_mut("m_CompleteImageSize")?,
                converted.image_size,
            )?;
            changed = true;
            Some(converted.data)
        } else if matches!(class, TEXTURE_3D | TEXTURE_ARRAY | CUBEMAP_ARRAY) {
            let data = convert_array(&mut value, class, streamed, target, limits)?;
            changed |= data.is_some();
            let note = match (class, data.is_some()) {
                (TEXTURE_3D, true) => "expanded B5G6R5 volume and mip chain to RGBA8 UNorm",
                (_, true) => "decoded BC array layers and mip chains to RGBA8",
                (_, false) => "preserved uncompressed array or volume texture",
            };
            entries.push(ReportEntry {
                kind: "texture".into(),
                name: value
                    .field("m_Name")?
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                fidelity: if data.is_some() {
                    Fidelity::Translated
                } else {
                    Fidelity::Exact
                },
                note: Some(note.into()),
            });
            data
        } else {
            None
        };
        if let (Some(stream), Some(old)) = (&stream, streamed) {
            let data = data.map_or(Cow::Borrowed(old), Cow::Owned);
            let length = data.len();
            let offset = resources.push(&stream.path, data, limits)?;
            if !edit {
                if offset == stream.offset {
                    continue;
                }
                value = file.read_object(object, limits)?;
            }
            let place = value.field_mut(stream.field)?;
            let [_, offset_name, size_name] = stream.names;
            let too_large = |_| Error::Unsupported("resource file is too large".into());
            let offset = i64::try_from(offset).map_err(too_large)?;
            set_integer(place.field_mut(offset_name)?, offset)?;
            let size = i64::try_from(length).map_err(too_large)?;
            set_integer(place.field_mut(size_name)?, size)?;
            changed = true;
        } else if let Some(data) = data {
            *value.field_mut("image data")? = Value::Bytes(data);
        }
        if changed {
            file.replace_object(object.path_id, &value)?;
        }
    }
    Ok(())
}

fn texture_bytes<'a>(value: &'a Value, streamed: Option<&'a [u8]>) -> Result<&'a [u8]> {
    match streamed {
        Some(data) => Ok(data),
        None => Ok(value.field("image data")?.as_bytes().unwrap_or_default()),
    }
}

/// Keep signed values and precision for data sampled by geometry programs.
fn check_float_volume(value: &Value, streamed: Option<&[u8]>, limits: &Limits) -> Result<()> {
    let dimensions = [
        size(value, "m_Width")?,
        size(value, "m_Height")?,
        size(value, "m_Depth")?,
    ];
    let count = bundle_fairy_texture::volume_texels(dimensions, size(value, "m_MipCount")?)?;
    let bytes = texture_bytes(value, streamed)?.len();
    if count.checked_mul(16) != Some(bytes as u64) || size(value, "m_DataSize")? as usize != bytes {
        return Err(Error::Malformed(
            "inconsistent RGBA float volume size".into(),
        ));
    }
    limits.check_unpacked(bytes as u64)
}

/// Texture2DArray stores a full mip chain per layer. Its GraphicsFormat
/// encodes the transfer function, and m_DataSize covers all layers combined.
fn convert_array(
    value: &mut Value,
    class: i32,
    streamed: Option<&[u8]>,
    target: Platform,
    limits: &Limits,
) -> Result<Option<Vec<u8>>> {
    let format = integer(value, "m_Format")?;
    let source = match (class, target, format) {
        (_, _, 1..=8) => return Ok(None),
        (TEXTURE_3D, _, RGBA32_SFLOAT) => {
            check_float_volume(value, streamed, limits)?;
            return Ok(None);
        }
        (TEXTURE_3D, Platform::Android, B5G6R5_UNORM_PACK16) => None,
        (TEXTURE_ARRAY, Platform::Android, 96 | 97) => Some(Source::Bc1),
        (TEXTURE_ARRAY, Platform::Android, 100 | 101) => Some(Source::Bc3),
        (TEXTURE_ARRAY, Platform::Android, 108 | 109) => Some(Source::Bc7),
        _ => {
            return Err(Error::Unsupported(format!(
                "texture class {class}, GraphicsFormat {format}"
            )));
        }
    };
    let width = size(value, "m_Width")?;
    let height = size(value, "m_Height")?;
    let depth = size(value, "m_Depth")?;
    let mips = size(value, "m_MipCount")?;
    let data = texture_bytes(value, streamed)?;
    if size(value, "m_DataSize")? as usize != data.len() {
        return Err(Error::Malformed("inconsistent texture data size".into()));
    }
    // Avoid a second lossy encoding of vertex offset and normal map arrays.
    let decoded = if let Some(source) = source {
        if mips > width.max(height).ilog2() + 1 {
            return Err(Error::Malformed("inconsistent texture array layout".into()));
        }
        let layout = Layout {
            width,
            height,
            images: depth,
            mips,
        };
        to_rgba8(data, source, layout, limits)?.data
    } else {
        unpack_bgr565_volume(data, [width, height, depth], mips, limits)?
    };
    let bytes = i64::try_from(decoded.len())
        .map_err(|_| Error::Unsupported("texture array is too large".into()))?;
    let rgba8 = if matches!(format, 96 | 100 | 108) {
        4
    } else {
        8
    }; // sRGB or UNorm
    set_integer(value.field_mut("m_Format")?, rgba8)?;
    set_integer(value.field_mut("m_DataSize")?, bytes)?;
    Ok(Some(decoded))
}

/// Validate the CRN metadata and return the encoded mip chain without any
/// padding reserved for other cube faces. The decoder reads every face.
fn crunch_payload<'a>(
    value: &Value,
    class: i32,
    data: &'a [u8],
    format: i64,
    limits: &Limits,
) -> Result<&'a [u8]> {
    const MIP_TABLE: usize = 70;
    let invalid = || Error::Malformed("inconsistent Unity Crunch texture".into());
    // A Unity cubemap stores all six faces in one CRN stream and reserves
    // m_CompleteImageSize bytes per face. Never interpret the padding as mips.
    let faces = if class == CUBEMAP { 6u8 } else { 1 };
    let payload = size(value, "m_CompleteImageSize")? as usize;
    if size(value, "m_ImageCount")? != u32::from(faces)
        || payload.checked_mul(usize::from(faces)) != Some(data.len())
    {
        return Err(invalid());
    }
    let data = data.get(..payload).ok_or_else(invalid)?;
    let word = |i| {
        data.get(i..)
            .and_then(|bytes: &[u8]| bytes.first_chunk::<2>())
            .copied()
            .map(u16::from_be_bytes)
            .ok_or_else(invalid)
    };
    let dword = |i| {
        data.get(i..)
            .and_then(|bytes: &[u8]| bytes.first_chunk::<4>())
            .copied()
            .map(u32::from_be_bytes)
            .ok_or_else(invalid)
    };
    let width = size(value, "m_Width")?;
    let height = size(value, "m_Height")?;
    let mips = size(value, "m_MipCount")?;
    let header = usize::from(word(2)?);
    let codec = if format == DXT1_CRUNCHED { 0 } else { 2 };
    if !data.starts_with(b"Hx")
        || (class == CUBEMAP && width != height)
        || dword(6)? as usize != data.len()
        || u32::from(word(12)?) != width
        || u32::from(word(14)?) != height
        || mips > width.max(height).ilog2() + 1
        || data.get(16..19) != Some(&[mips as u8, faces, codec])
        || header != MIP_TABLE + 4 * mips as usize
    {
        return Err(invalid());
    }
    let mut next = data.len();
    let mut decoded = 0u64;
    for mip in (0..mips).rev() {
        let offset = dword(MIP_TABLE + mip as usize * 4)? as usize;
        if offset < header || offset >= next {
            return Err(invalid());
        }
        next = offset;
        decoded += u64::from((width >> mip).max(1)) * u64::from((height >> mip).max(1)) * 4;
    }
    limits.check_unpacked(decoded * u64::from(faces))?;
    Ok(data)
}

/// The largest image of a texture as RGBA, and its width and height.
pub fn pixels(value: &Value, bundle: &Bundle, limits: &Limits) -> Result<(Vec<[u8; 4]>, u32, u32)> {
    let data = match Stream::of(value)? {
        Some(stream) => stream.read(bundle)?,
        None => value.field("image data")?.as_bytes().unwrap_or_default(),
    };
    let (width, height) = (size(value, "m_Width")?, size(value, "m_Height")?);
    let count = u64::from(width) * u64::from(height);
    limits.check_unpacked(count.saturating_mul(4))?;
    let pixels = match integer(value, "m_TextureFormat")? {
        R8 => data
            .iter()
            .take(count as usize)
            .map(|&r| [r, 0, 0, 255])
            .collect(),
        RGB24 => {
            let pixels = data.as_chunks::<3>().0.iter().take(count as usize);
            pixels.map(|&[r, g, b]| [r, g, b, 255]).collect()
        }
        RGBA32 => {
            let pixels = data.as_chunks::<4>().0.iter().take(count as usize);
            pixels.copied().collect()
        }
        ARGB32 => {
            let pixels = data.as_chunks::<4>().0.iter().take(count as usize);
            pixels.map(|&[a, r, g, b]| [r, g, b, a]).collect()
        }
        DXT1_CRUNCHED | DXT5_CRUNCHED => {
            let layout = Layout {
                width,
                height,
                mips: size(value, "m_MipCount")?,
                images: size(value, "m_ImageCount")?,
            };
            let (source, blocks) = uncrunch(data, layout, limits)?;
            to_rgba(&blocks, source, width, height, limits)?
        }
        format => match compressed(format) {
            Some(source) => to_rgba(data, source, width, height, limits)?,
            None => return Err(Error::Unsupported(format!("texture format {format}"))),
        },
    };
    if pixels.len() as u64 != count {
        return Err(Error::Malformed("truncated texture".into()));
    }
    Ok((pixels, width, height))
}

/// A count that a texture must have at least one of.
fn size(value: &Value, name: &str) -> Result<u32> {
    let number = u32::try_from(integer(value, name)?).ok();
    number
        .filter(|number| *number > 0)
        .ok_or_else(|| Error::Malformed(format!("texture {name}")))
}

/// The block format behind one of Unity's, if we can read it.
fn compressed(format: i64) -> Option<Source> {
    Some(match format {
        DXT1 => Source::Bc1,
        DXT3 => Source::Bc2,
        DXT5 => Source::Bc3,
        BC4 => Source::Bc4,
        BC5 => Source::Bc5,
        BC6H => Source::Bc6h,
        BC7 => Source::Bc7,
        ETC1 => Source::Etc1,
        ETC2_RGB => Source::Etc2Rgb,
        ETC2_RGBA1 => Source::Etc2Rgba1,
        ETC2_RGBA8 => Source::Etc2Rgba8,
        EAC_R => Source::EacR,
        EAC_RG => Source::EacRg,
        _ => return None,
    })
}

struct Texture {
    data: Vec<u8>,
    format: i64,
    /// Size of one image, such as a face of a cube map.
    image_size: i64,
    note: &'static str,
}

fn check_hdr(
    value: &Value,
    class: i32,
    data: &[u8],
    format: i64,
    limits: &Limits,
) -> Result<Layout> {
    let layout = texture_layout(value)?;
    let faces = if class == CUBEMAP { 6 } else { 1 };
    if layout.images != faces
        || (class == CUBEMAP && layout.width != layout.height)
        || (size(value, "m_CompleteImageSize")? as usize).checked_mul(faces as usize)
            != Some(data.len())
        || (format == RGBA_HALF && rgba_half_size(layout, limits)? != data.len())
    {
        return Err(Error::Malformed("inconsistent HDR texture data".into()));
    }
    Ok(layout)
}

fn texture_layout(value: &Value) -> Result<Layout> {
    Ok(Layout {
        width: size(value, "m_Width")?,
        height: size(value, "m_Height")?,
        mips: size(value, "m_MipCount")?,
        images: size(value, "m_ImageCount")?,
    })
}

/// A single level of error in a displacement map can move a dependent
/// texture read by several texels. Avoid a second lossy encode where cheap.
fn preserve_dxt(class: i32, images: u32, format: i64, bytes: usize, budget: &mut usize) -> bool {
    let block = match format {
        DXT1 => 8,
        DXT5 => 16,
        _ => return false,
    };
    // Keep the original guarantee for tiny lookup tables and bitmap fonts.
    if bytes <= 1024 {
        return true;
    }
    if class != TEXTURE_2D || images != 1 {
        return false;
    }
    // Each block covers at most 16 RGBA pixels, replacing at least eight
    // bytes of ETC2. Include all mips and conservatively count edge padding.
    let blocks = bytes.div_ceil(block);
    let extra = blocks.saturating_mul(64 - 8);
    if blocks > (2 << 20) / 64 || extra > *budget {
        return false;
    }
    *budget -= extra;
    true
}

/// Returns `None` for a format that `platform` has too.
fn convert_texture(
    value: &Value,
    class: i32,
    data: &[u8],
    platform: Platform,
    limits: &Limits,
    birp_budget: Option<&mut usize>,
) -> Result<Option<Texture>> {
    let format = integer(value, "m_TextureFormat")?;
    let is_native = match platform {
        Platform::Windows => [DXT1, DXT3, DXT5, BC4, BC5, BC6H, BC7, ARGB32].contains(&format),
        Platform::Android => {
            [ETC1, EAC_R, EAC_RG, ETC2_RGB, ETC2_RGBA1, ETC2_RGBA8].contains(&format)
        }
    };
    if PORTABLE.contains(&format)
        || is_native
        || (data.is_empty() && !matches!(format, BC6H | RGBA_HALF | DXT1_CRUNCHED | DXT5_CRUNCHED))
    {
        return Ok(None);
    }
    let images = size(value, "m_ImageCount")?;
    let one_image = |data: Vec<u8>, format, note| -> Result<Option<Texture>> {
        let image_size = i64::try_from(data.len() / images as usize);
        Ok(Some(Texture {
            data,
            format,
            image_size: image_size
                .map_err(|_| Error::Unsupported("texture is too large".into()))?,
            note,
        }))
    };
    if matches!(format, BC6H | RGBA_HALF) {
        let layout = check_hdr(value, class, data, format, limits)?;
        if format == RGBA_HALF {
            return Ok(None);
        }
        let decoded = bc6h_to_rgba_half(data, layout, limits)?;
        return one_image(
            decoded,
            RGBA_HALF,
            "decoded unsigned BC6H to RGBAHalf with HDR range and all mips",
        );
    }
    if format == ARGB32 {
        let mut data = data.to_vec();
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.rotate_left(1);
        }
        return one_image(data, RGBA32, "from ARGB32 to RGBA32");
    }
    let layout = texture_layout(value)?;
    let unpacked;
    let (source, data) = if matches!(format, DXT1_CRUNCHED | DXT5_CRUNCHED) {
        let payload = crunch_payload(value, class, data, format, limits)?;
        let (source, blocks) = uncrunch(payload, layout, limits)?;
        unpacked = blocks;
        (source, unpacked.as_slice())
    } else {
        let source = compressed(format);
        let unknown = || Error::Unsupported(format!("texture format {format}"));
        (source.ok_or_else(unknown)?, data)
    };
    // Direct3D only takes block formats in whole blocks at the largest level.
    let is_whole = layout.width.is_multiple_of(4) && layout.height.is_multiple_of(4);
    let output = match platform {
        // Preserve both decoded channels of normal/data maps exactly.
        Platform::Android if birp_budget.is_some() && matches!(format, BC4 | BC5) => {
            to_rgba8(data, source, layout, limits)?
        }
        Platform::Android
            if birp_budget
                .is_some_and(|budget| preserve_dxt(class, images, format, data.len(), budget)) =>
        {
            let source = if format == DXT1 && data.len() > 1024 {
                Source::Bc1Pc
            } else {
                source
            };
            to_rgba8(data, source, layout, limits)?
        }
        Platform::Android => to_etc2(data, source, layout, limits)?,
        Platform::Windows if is_whole => to_bc(data, source, layout, limits)?,
        Platform::Windows => to_rgba8(data, source, layout, limits)?,
    };
    let (new, note) = match (output.target, format) {
        (Target::Etc2Rgb, DXT1_CRUNCHED | DXT5_CRUNCHED) => (
            ETC2_RGB,
            "from Unity DXT Crunch to ETC2 with all faces and mips",
        ),
        (Target::Etc2Rgba, DXT1_CRUNCHED | DXT5_CRUNCHED) => (
            ETC2_RGBA8,
            "from Unity DXT Crunch to ETC2 with alpha, all faces and mips",
        ),
        (Target::Etc2Rgb, _) => (ETC2_RGB, "from DXT or BC7 to ETC2"),
        (Target::Etc2Rgba, _) => (ETC2_RGBA8, "from DXT or BC7 to ETC2 with alpha"),
        (Target::EacR, _) => (EAC_R, "from BC4 to EAC"),
        (Target::EacRg, _) => (EAC_RG, "from BC5 to EAC"),
        (Target::Bc1, _) => (DXT1, "from ETC to DXT1"),
        (Target::Bc3, _) => (DXT5, "from ETC to DXT5"),
        (Target::Bc4, _) => (BC4, "from EAC to BC4"),
        (Target::Bc5, _) => (BC5, "from EAC to BC5"),
        (Target::Rgba8, BC4 | BC5) => (RGBA32, "decoded BC4/BC5 data channels to RGBA32"),
        (Target::Rgba8, DXT1) if data.len() > 1024 => (
            RGBA32,
            "decoded DXT1 mips to RGBA32 with reference PC palette interpolation",
        ),
        (Target::Rgba8, DXT1 | DXT5) => (RGBA32, "preserved small DXT texture mips as RGBA32"),
        (Target::Rgba8, _) => (RGBA32, "from ETC to RGBA32, because of its size"),
    };
    one_image(output.data, new, note)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(fields: Vec<(&str, Value)>) -> Value {
        let fields = fields.into_iter();
        Value::Struct(fields.map(|(name, value)| (name.into(), value)).collect())
    }

    #[test]
    fn signed_render_targets_retain_layout_and_mips() {
        let target = |format| {
            fields(vec![
                ("m_Name", Value::String(b"target".to_vec())),
                ("m_ColorFormat", Value::U32(format)),
                ("m_DepthFormat", Value::U32(2)),
                ("m_MipMap", Value::U8(1)),
                ("m_GenerateMips", Value::U8(1)),
            ])
        };
        let mut log = Vec::new();
        let mut color = target(12);
        assert!(adapt_render_texture(&mut color, &mut log).unwrap());
        assert_eq!(color, target(48));
        assert!(!adapt_render_texture(&mut color, &mut log).unwrap());
        for format in [0, 8, 28, 52] {
            let mut other = target(format);
            assert!(!adapt_render_texture(&mut other, &mut log).unwrap());
            assert_eq!(other, target(format));
        }
        let mut old = fields(vec![("m_ColorFormat", Value::I32(12))]);
        assert!(!adapt_render_texture(&mut old, &mut log).unwrap());
        assert_eq!(integer(&old, "m_ColorFormat").unwrap(), 12);
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].fidelity, Fidelity::Translated);
        assert_eq!(log[0].name, "target");
    }

    fn texture(format: i64, width: i32, height: i32) -> Value {
        fields(vec![
            ("m_TextureFormat", Value::I32(format as i32)),
            ("m_Width", Value::I32(width)),
            ("m_Height", Value::I32(height)),
            ("m_MipCount", Value::I32(1)),
            ("m_ImageCount", Value::I32(1)),
        ])
    }

    fn converted(format: i64, size: [i32; 2], data: &[u8], platform: Platform) -> Option<Texture> {
        let value = texture(format, size[0], size[1]);
        convert_texture(
            &value,
            TEXTURE_2D,
            data,
            platform,
            &Limits::default(),
            Some(&mut 0),
        )
        .unwrap()
    }

    #[test]
    fn birp_preserves_mips_until_the_shared_budget_runs_out() {
        let mut value = texture(DXT1, 64, 64);
        set_integer(value.field_mut("m_MipCount").unwrap(), 2).unwrap();
        let mut input = [0u8; 2048 + 512];
        input[2048..2056].copy_from_slice(&[0, 0, 255, 255, 0b11100100, 0, 0, 0]);
        let convert = |budget: Option<&mut usize>| {
            convert_texture(
                &value,
                TEXTURE_2D,
                &input,
                Platform::Android,
                &Limits::default(),
                budget,
            )
            .unwrap()
            .unwrap()
        };
        let mut budget = 7 * input.len();
        let out = convert(Some(&mut budget));
        assert_eq!(out.format, RGBA32);
        assert_eq!(out.image_size, (64 * 64 + 32 * 32) * 4);
        assert_eq!(&out.data[16384..16392], &[0, 0, 0, 255, 255, 255, 255, 255]);
        assert_eq!(&out.data[16396..16400], &[0; 4]);
        assert_eq!(budget, 0);
        let fallback = convert(Some(&mut budget));
        assert_eq!(fallback.format, ETC2_RGBA8);
        assert_eq!(
            fallback.data,
            convert(
                Resources::for_android(Pipeline::Universal)
                    .birp_budget
                    .as_mut()
            )
            .data
        );
    }

    #[test]
    fn dxt_expansion_is_bounded_and_only_for_single_2d_images() {
        let mut budget = Resources::for_android(Pipeline::BuiltIn)
            .birp_budget
            .unwrap();
        let initial = budget;
        assert!(!preserve_dxt(TEXTURE_2D, 1, DXT1, 262144 + 8, &mut budget));
        assert!(!preserve_dxt(TEXTURE_2D, 2, DXT1, 4096, &mut budget));
        assert!(!preserve_dxt(CUBEMAP, 6, DXT1, 4096, &mut budget));
        assert!(!preserve_dxt(TEXTURE_2D, 1, BC7, 4096, &mut budget));
        assert_eq!(budget, initial);
        let bytes = [255, 0, 1, 0, 0, 0, 0, 0, 0, 248, 0, 0, 0, 0, 0, 0].repeat(256);
        let out = convert_texture(
            &texture(DXT5, 64, 64),
            TEXTURE_2D,
            &bytes,
            Platform::Android,
            &Limits::default(),
            Some(&mut budget),
        )
        .unwrap()
        .unwrap();
        assert_eq!(out.format, RGBA32);
        assert_eq!(&out.data[..8], &[255, 0, 0, 0, 255, 0, 0, 255]);
        assert_eq!(initial - budget, 256 * 56);
        assert!(preserve_dxt(TEXTURE_2D, 1, DXT1, 1024, &mut 0));
    }

    #[test]
    fn birp_preserves_data_channels_while_other_profiles_use_eac() {
        let mut block = [0; 16];
        block[0] = 73;
        block[8] = 211;
        for (format, bytes, green, target) in [(BC4, 8, 0, EAC_R), (BC5, 16, 211, EAC_RG)] {
            let convert = |budget: Option<&mut usize>| {
                convert_texture(
                    &texture(format, 4, 4),
                    TEXTURE_2D,
                    &block[..bytes],
                    Platform::Android,
                    &Limits::default(),
                    budget,
                )
                .unwrap()
                .unwrap()
            };
            let exact = convert(Some(&mut 0));
            assert_eq!(exact.format, RGBA32);
            assert_eq!(exact.data, [73, green, 0, 255].repeat(16));
            let mobile = convert(None);
            assert_eq!((mobile.format, mobile.data.len()), (target, bytes));
        }
    }

    #[test]
    fn keeps_dark_lookup_texels_in_smaller_mips() {
        let mut value = texture(DXT1, 8, 8);
        set_integer(value.field_mut("m_MipCount").unwrap(), 2).unwrap();
        let mut bytes = [0xff; 40];
        // Four white blocks at mip zero. The last block selects RGB565(1,2,1)
        // at two positions in the lower mip and white everywhere else.
        bytes[32..].copy_from_slice(&[255, 255, 65, 8, 0, 4, 4, 0]);
        let out = convert_texture(
            &value,
            TEXTURE_2D,
            &bytes,
            Platform::Android,
            &Limits::default(),
            Some(&mut 0),
        )
        .unwrap()
        .unwrap();
        assert_eq!((out.format, out.image_size), (RGBA32, 320));
        for (i, pixel) in out.data[256..].chunks_exact(4).enumerate() {
            let level = if i == 5 || i == 9 { 8 } else { 255 };
            assert_eq!(pixel, [level, level, level, 255]);
        }
        let large = converted(DXT1, [64, 64], &[0; 2048], Platform::Android).unwrap();
        assert_eq!(large.format, ETC2_RGB);
    }

    #[test]
    fn finds_data_of_textures_and_sounds() {
        let path = || Value::String(b"archive:/CAB-1/CAB-1.resource".to_vec());
        let sound = fields(vec![(
            "m_Resource",
            fields(vec![
                ("m_Source", path()),
                ("m_Offset", Value::U64(16)),
                ("m_Size", Value::U64(8)),
            ]),
        )]);
        let stream = Stream::of(&sound).unwrap().unwrap();
        assert_eq!(
            (stream.path.as_str(), stream.offset),
            ("CAB-1.resource", 16)
        );
        let other = fields(vec![("m_Resource", Value::I32(1))]);
        assert!(Stream::of(&other).unwrap().is_none());
    }

    #[test]
    fn keeps_formats_that_both_platforms_have() {
        for platform in [Platform::Windows, Platform::Android] {
            for (format, channels) in [(ALPHA8, 1), (RGB24, 3), (RGBA32, 4), (R8, 1)] {
                assert!(converted(format, [4, 4], &vec![7; 16 * channels], platform).is_none());
            }
        }
        assert!(converted(ETC2_RGB, [4, 4], &[7; 8], Platform::Android).is_none());
        assert!(converted(DXT5, [4, 4], &[7; 16], Platform::Windows).is_none());
    }

    /// A bundle without files.
    fn empty_bundle() -> Bundle {
        let mut bytes = [Bundle::MAGIC, &[0, 0, 0, 6], b"5.x.x\0", b"2019.3.15f1\0"].concat();
        let size = bytes.len() as u64 + 44;
        bytes.extend(size.to_be_bytes());
        // The packed and unpacked size of the lists of blocks and files, and the
        // flag that both are there.
        bytes.extend([24u32, 24, 0x40].into_iter().flat_map(u32::to_be_bytes));
        bytes.extend([0; 24]);
        Bundle::parse(&bytes, &Limits::default()).unwrap()
    }

    #[test]
    fn reads_pixels_without_compression() {
        let bundle = empty_bundle();
        let read = |format, data: &[u8]| {
            let mut value = texture(format, 2, 1);
            if let Value::Struct(fields) = &mut value {
                fields.push(("image data".into(), Value::Bytes(data.to_vec())));
            }
            pixels(&value, &bundle, &Limits::default())
        };
        // Smaller levels can follow the first one.
        let (rgb, width, height) = read(RGB24, &[1, 2, 3, 5, 6, 7, 9, 9, 9, 9]).unwrap();
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgb, [[1, 2, 3, 255], [5, 6, 7, 255]]);
        let colors = [[1, 2, 3, 4], [5, 6, 7, 8]];
        let rgba = read(RGBA32, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 9, 9, 9, 9]);
        assert_eq!(rgba.unwrap().0, colors);
        let argb = read(ARGB32, &[4, 1, 2, 3, 8, 5, 6, 7, 9, 9, 9, 9, 9]);
        assert_eq!(argb.unwrap().0, colors);
        for format in [RGB24, RGBA32, ARGB32] {
            assert!(read(format, &[0; 5]).is_err(), "the second pixel is cut");
        }
    }

    #[test]
    fn array_preserves_layer_order_mips_and_transfer_function() {
        let array = |format| {
            fields(vec![
                ("m_Format", Value::I32(format)),
                ("m_Width", Value::I32(4)),
                ("m_Height", Value::I32(4)),
                ("m_Depth", Value::I32(2)),
                ("m_MipCount", Value::I32(2)),
                ("m_DataSize", Value::U32(32)),
            ])
        };
        let mut data = Vec::new();
        for color in [0xf800_u16, 0x07e0, 0x001f, 0xffff] {
            data.extend(color.to_le_bytes());
            data.extend([0; 6]);
        }
        let decode = |value: &mut Value, class, data: &[u8]| {
            convert_array(
                value,
                class,
                Some(data),
                Platform::Android,
                &Limits::default(),
            )
        };
        for (format, expected) in [(96, 4), (97, 8)] {
            let mut value = array(format);
            let pixels = decode(&mut value, TEXTURE_ARRAY, &data).unwrap().unwrap();
            assert_eq!(integer(&value, "m_Format").unwrap(), expected);
            assert_eq!(integer(&value, "m_DataSize").unwrap(), 160);
            assert_eq!(
                pixels,
                [
                    [255, 0, 0, 255].repeat(16),
                    [0, 255, 0, 255].repeat(4),
                    [0, 0, 255, 255].repeat(16),
                    [255, 255, 255, 255].repeat(4),
                ]
                .concat()
            );
        }
        assert!(decode(&mut array(96), TEXTURE_3D, &data).is_err());
        assert!(decode(&mut array(98), TEXTURE_ARRAY, &data).is_err());
        assert!(decode(&mut array(96), TEXTURE_ARRAY, &data[1..]).is_err());
        assert!(decode(&mut array(109), TEXTURE_ARRAY, &data).is_err());
    }

    #[test]
    fn float_volume_preserves_exact_values_and_checks_shrinking_mips() {
        // Two slices, then one. Include negative and out-of-UNorm-range data.
        let bytes = [-1.0f32, 2.5, 0.0, 1.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>()
            .repeat(3);
        let mut value = fields(vec![
            ("m_Format", Value::I32(52)),
            ("m_Width", Value::I32(1)),
            ("m_Height", Value::I32(1)),
            ("m_Depth", Value::I32(2)),
            ("m_MipCount", Value::I32(2)),
            ("m_DataSize", Value::U32(48)),
            ("image data", Value::Bytes(bytes)),
        ]);
        let original = value.clone();
        let convert = |v: &mut Value| {
            convert_array(v, TEXTURE_3D, None, Platform::Android, &Limits::default())
        };
        assert!(convert(&mut value).unwrap().is_none());
        assert_eq!(value, original);
        *value.field_mut("m_Depth").unwrap() = Value::I32(3);
        assert!(convert(&mut value).is_err());
        *value.field_mut("m_Depth").unwrap() = Value::I32(2);
        *value.field_mut("m_DataSize").unwrap() = Value::U32(32);
        assert!(convert(&mut value).is_err());
    }

    #[test]
    fn packed_volume_shrinks_depth_and_keeps_rgb_order() {
        let data: Vec<_> = [31u16, 63 << 5, 31 << 11, 0, 0xffff, 16, 32 << 5]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut value = fields(vec![
            ("m_Format", Value::I32(69)),
            ("m_Width", Value::I32(1)),
            ("m_Height", Value::I32(1)),
            ("m_Depth", Value::I32(4)),
            ("m_MipCount", Value::I32(3)),
            ("m_DataSize", Value::U32(14)),
            ("image data", Value::Bytes(data.clone())),
        ]);
        let limits = Limits::default();
        assert!(
            convert_array(&mut value, TEXTURE_ARRAY, None, Platform::Android, &limits).is_err()
        );
        let pixels = convert_array(&mut value, TEXTURE_3D, None, Platform::Android, &limits)
            .unwrap()
            .unwrap();
        assert_eq!(integer(&value, "m_Format").unwrap(), 8);
        assert_eq!(integer(&value, "m_DataSize").unwrap(), 28);
        assert_eq!(
            pixels,
            [
                [255, 0, 0, 255],
                [0, 255, 0, 255],
                [0, 0, 255, 255],
                [0, 0, 0, 255],
                [255, 255, 255, 255],
                [132, 0, 0, 255],
                [0, 130, 0, 255],
            ]
            .concat()
        );
        assert!(unpack_bgr565_volume(&data, [1, 1, 4], 4, &limits).is_err());
        assert!(unpack_bgr565_volume(&data, [1, 1, 5], 3, &limits).is_err());
        assert!(unpack_bgr565_volume(&data, [u32::MAX; 3], 1, &limits).is_err());
        let small = Limits {
            max_unpacked_bytes: 27,
            ..limits
        };
        assert!(matches!(
            unpack_bgr565_volume(&data, [1, 1, 4], 3, &small),
            Err(Error::LimitExceeded(_))
        ));
    }

    #[test]
    fn crunch_requires_a_matching_header_and_complete_mip_chain() {
        for (format, codec) in [(DXT1_CRUNCHED, 0), (DXT5_CRUNCHED, 2)] {
            let mut value = texture(format, 4, 4);
            *value.field_mut("m_MipCount").unwrap() = Value::I32(2);
            if let Value::Struct(fields) = &mut value {
                fields.push(("m_CompleteImageSize".into(), Value::I32(86)));
            }
            let mut data = vec![
                b'H', b'x', 0, 78, 0, 0, 0, 0, 0, 86, 0, 0, 0, 4, 0, 4, 2, 1, codec,
            ];
            data.resize(70, 0);
            data.extend([0, 0, 0, 78, 0, 0, 0, 82]);
            data.resize(86, 0);
            let validate = |data: &[u8]| {
                crunch_payload(&value, TEXTURE_2D, data, format, &Limits::default())
                    .map(<[u8]>::len)
            };
            assert_eq!(validate(&data).unwrap(), data.len());
            // A well-sized header cannot validate damaged entropy tables.
            // The Android converter must decode the chain before accepting it.
            assert!(
                convert_texture(
                    &value,
                    TEXTURE_2D,
                    &data,
                    Platform::Android,
                    &Limits::default(),
                    Some(&mut 0)
                )
                .is_err()
            );
            assert!(validate(&[]).is_err());
            for index in [0, 3, 9, 13, 15, 16, 17, 18, 73, 77] {
                let mut corrupt = data.clone();
                corrupt[index] = 255;
                assert!(validate(&corrupt).is_err());
            }
            let small = Limits {
                max_unpacked_bytes: 64,
                ..Limits::default()
            };
            assert!(matches!(
                crunch_payload(&value, TEXTURE_2D, &data, format, &small),
                Err(Error::LimitExceeded(_))
            ));
            *value.field_mut("m_ImageCount").unwrap() = Value::I32(6);
            data.resize(86 * 6, 0xcd);
            let cube = |data: &[u8]| {
                crunch_payload(&value, CUBEMAP, data, format, &Limits::default()).map(<[u8]>::len)
            };
            assert!(cube(&data).is_err());
            data[17] = 6;
            assert_eq!(cube(&data).unwrap(), 86);
            assert!(cube(&data[1..]).is_err());
            let small = Limits {
                max_unpacked_bytes: 479,
                ..Limits::default()
            };
            assert!(matches!(
                crunch_payload(&value, CUBEMAP, &data, format, &small),
                Err(Error::LimitExceeded(_))
            ));
            data[77] = 87; // a second mip pointing into padding
            assert!(cube(&data).is_err());
        }
    }

    #[test]
    fn reorders_argb() {
        let texture = converted(ARGB32, [1, 1], &[4, 1, 2, 3], Platform::Android).unwrap();
        assert_eq!((texture.format, texture.data), (RGBA32, vec![1, 2, 3, 4]));
    }

    #[test]
    fn unpacks_sizes_that_direct3d_refuses() {
        let whole = converted(ETC1, [8, 4], &[0; 16], Platform::Windows).unwrap();
        assert_eq!((whole.format, whole.data.len()), (DXT1, 16));
        let odd = converted(ETC1, [6, 4], &[0; 16], Platform::Windows).unwrap();
        assert_eq!((odd.format, odd.data.len()), (RGBA32, 6 * 4 * 4));
    }

    #[test]
    fn converts_hdr_cubemaps_and_verifies_per_face_size() {
        let mut value = fields(vec![
            ("m_TextureFormat", Value::I32(24)),
            ("m_Width", Value::I32(4)),
            ("m_Height", Value::I32(4)),
            ("m_MipCount", Value::I32(3)),
            ("m_ImageCount", Value::I32(6)),
            ("m_CompleteImageSize", Value::I32(48)),
        ]);
        let input = [0; 48 * 6];
        let limits = Limits::default();
        let convert = |v: &Value, class, data: &[u8]| {
            convert_texture(v, class, data, Platform::Android, &limits, Some(&mut 0))
        };
        assert!(convert(&value, TEXTURE_2D, &input).is_err());
        assert!(convert(&value, CUBEMAP, &input[1..]).is_err());
        let output = convert(&value, CUBEMAP, &input).unwrap().unwrap();
        assert_eq!((output.format, output.image_size), (17, (16 + 4 + 1) * 8));
        assert_eq!(output.data.len(), output.image_size as usize * 6);
        assert!(output.note.contains("RGBAHalf"));
        set_integer(value.field_mut("m_TextureFormat").unwrap(), output.format).unwrap();
        assert!(convert(&value, CUBEMAP, &output.data).is_err());
        set_integer(
            value.field_mut("m_CompleteImageSize").unwrap(),
            output.image_size,
        )
        .unwrap();
        assert!(convert(&value, CUBEMAP, &output.data).unwrap().is_none());
        assert!(convert(&value, CUBEMAP, &input).is_err());
    }

    #[test]
    fn leaves_windows_bc6h_and_android_bc7_on_their_own_paths() {
        assert!(converted(BC6H, [4, 4], &[0; 16], Platform::Windows).is_none());
        let out = converted(BC7, [4, 4], &[0; 16], Platform::Android).unwrap();
        assert!(matches!(out.format, ETC2_RGB | ETC2_RGBA8));
    }
}
