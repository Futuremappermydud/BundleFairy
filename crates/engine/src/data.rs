//! Moves everything but shaders between Windows and Android: textures, and the
//! resource files that hold them, sounds and videos.

use std::{borrow::Cow, collections::BTreeMap};

use bundle_fairy_core::{Error, Fidelity, Limits, Platform, ReportEntry, Result};
use bundle_fairy_texture::{
    Astc, Layout, Source, Target, to_bc, to_etc2, to_rgba, to_rgba8, uncrunch,
};
use bundle_fairy_unity::{Bundle, FileParts, SerializedFile, Value};

use crate::shader::object::{integer, set_integer};

const TEXTURE_2D: i32 = 28;
const CUBEMAP: i32 = 89;
const TEXTURE_3D: i32 = 117;
const TEXTURE_ARRAY: i32 = 187;
const CUBEMAP_ARRAY: i32 = 188;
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
const ASTC: [(i64, Astc); 6] = [
    (48, Astc::X4),
    (49, Astc::X5),
    (50, Astc::X6),
    (51, Astc::X8),
    (52, Astc::X10),
    (53, Astc::X12),
];
/// Formats that both platforms read.
const PORTABLE: [i64; 4] = [ALPHA8, RGB24, RGBA32, R8];
/// 3D textures and texture arrays have one of Unity's `GraphicsFormat`s instead.
/// Both platforms read these: RGB and RGBA in sRGB, one to four linear channels
/// of 8 bits, and four floats.
const PORTABLE_LAYERS: [i64; 7] = [3, 4, 5, 6, 7, 8, 52];
/// The `GraphicsFormat`s of a texture format, in sRGB and linear. The last four
/// are only linear.
const GRAPHICS_FORMATS: [(i64, i64, i64); 11] = [
    (RGBA32, 4, 8),
    (DXT1, 96, 97),
    (DXT3, 98, 99),
    (DXT5, 100, 101),
    (BC7, 108, 109),
    (ETC2_RGB, 119, 120),
    (ETC2_RGBA8, 123, 124),
    (BC4, 102, 102),
    (BC5, 104, 104),
    (EAC_R, 125, 125),
    (EAC_RG, 127, 127),
];

/// Textures of at most this many bytes are unpacked for Quest, to at most eight
/// times the size. Some are lookup tables or masks, where the error of a second
/// compression can move a texel past a threshold.
const SMALL: usize = 1024;

/// Alignment of each piece of data in a resource file.
const RESOURCE_ALIGN: usize = 16;

/// Checks that a finished file only has data that `target` can use.
pub fn check(
    file: &SerializedFile,
    bundle: &Bundle,
    target: Platform,
    limits: &Limits,
) -> Result<()> {
    let compressed = compressed_for(target);
    for object in &file.objects {
        let class = file.object_type(object)?.class_id;
        let value = file.read_fields(object, limits, |field| {
            stream_field(field) || field == "m_TextureFormat" || field == "m_Format"
        })?;
        if let Some(stream) = Stream::of(&value)? {
            stream.read(bundle)?;
        }
        if [TEXTURE_2D, CUBEMAP].contains(&class) {
            let format = integer(&value, "m_TextureFormat")?;
            let is_astc = target == Platform::Android && astc(format).is_some();
            if !PORTABLE.contains(&format) && !compressed.contains(&format) && !is_astc {
                return Err(Error::Malformed("converted texture did not verify".into()));
            }
        }
        if [TEXTURE_3D, TEXTURE_ARRAY].contains(&class) {
            check_layers(file, class, &value, target)?;
        }
    }
    Ok(())
}

/// The compressed formats that a converted texture can have.
fn compressed_for(target: Platform) -> &'static [i64] {
    match target {
        Platform::Android => &[EAC_R, EAC_RG, ETC2_RGB, ETC2_RGBA8],
        Platform::Windows => &[DXT1, DXT5, BC4, BC5, BC6H, BC7],
    }
}

/// Refuses a 3D texture or texture array that `target` cannot read.
fn check_layers(file: &SerializedFile, class: i32, value: &Value, target: Platform) -> Result<()> {
    // Before 2019 the field held another enumeration, with other numbers.
    let year = file.unity_version.split('.').next();
    let is_known = year
        .and_then(|year| year.parse::<u32>().ok())
        .is_some_and(|year| year >= 2019);
    let format = integer(value, "m_Format")?;
    let is_native = class == TEXTURE_ARRAY
        && graphics_format(format)
            .is_some_and(|(format, _)| compressed_for(target).contains(&format));
    if is_known && (PORTABLE_LAYERS.contains(&format) || is_native) {
        return Ok(());
    }
    Err(Error::Unsupported(format!(
        "texture of class {class} in format {format} of Unity {}",
        file.unity_version
    )))
}

/// The texture format behind a `GraphicsFormat`, and whether it is in sRGB.
fn graphics_format(format: i64) -> Option<(i64, bool)> {
    let mut known = GRAPHICS_FORMATS.iter();
    known.find_map(|&(texture, srgb, linear)| {
        [srgb, linear]
            .contains(&format)
            .then_some((texture, format != linear))
    })
}

/// Resource files built again, as their contents move when sizes change.
#[derive(Default)]
pub struct Resources<'a> {
    pub files: BTreeMap<String, FileParts<'a>>,
    total: u64,
}

impl<'a> Resources<'a> {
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
        if class == CUBEMAP_ARRAY {
            return Err(Error::Unsupported(format!("texture of class {class}")));
        }
        // Most objects need only their stream reference. Avoid building a
        // Value for every vertex in a mesh or every field of a shader.
        let edit = [TEXTURE_2D, CUBEMAP, VIDEO].contains(&class)
            || [TEXTURE_3D, TEXTURE_ARRAY].contains(&class)
            || (class == ASSET_BUNDLE && name.is_some());
        let mut value = if edit {
            file.read_object(object, limits)?
        } else {
            file.read_fields(object, limits, stream_field)?
        };
        let mut changed = false;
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
        if [TEXTURE_2D, CUBEMAP, TEXTURE_3D, TEXTURE_ARRAY].contains(&class) {
            let data = match streamed {
                Some(data) => data,
                None => value.field("image data")?.as_bytes().unwrap_or_default(),
            };
            converted = match class {
                TEXTURE_3D => None,
                TEXTURE_ARRAY => convert_array(&value, data, target, limits)?,
                _ => {
                    let format = integer(&value, "m_TextureFormat")?;
                    convert_texture(&value, (format, "m_ImageCount"), data, target, limits)?
                }
            };
            entries.push(ReportEntry {
                kind: "texture".into(),
                name: value
                    .field("m_Name")?
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                fidelity: match converted {
                    Some(Texture {
                        loses_range: true, ..
                    }) => Fidelity::Fallback,
                    Some(_) => Fidelity::Translated,
                    None => Fidelity::Exact,
                },
                note: converted.as_ref().map(|item| item.note.into()),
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
        if let Some(converted) = &converted {
            let (format, size) = match class {
                TEXTURE_ARRAY => ("m_Format", "m_DataSize"),
                _ => ("m_TextureFormat", "m_CompleteImageSize"),
            };
            set_integer(value.field_mut(format)?, converted.format)?;
            set_integer(value.field_mut(size)?, converted.image_size)?;
            changed = true;
        }
        if [TEXTURE_3D, TEXTURE_ARRAY].contains(&class) {
            check_layers(file, class, &value, target)?;
        }
        let data = converted.map(|item| item.data);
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
        R8 => {
            let pixels = data.iter().take(count as usize);
            pixels.map(|&r| [r, 0, 0, 255]).collect()
        }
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
        _ => Source::Astc(astc(format)?),
    })
}

fn astc(format: i64) -> Option<Astc> {
    let known = ASTC.iter().find(|(number, _)| *number == format);
    known.map(|(_, size)| *size)
}

struct Texture {
    data: Vec<u8>,
    format: i64,
    /// Size of one image, such as a face of a cube map.
    image_size: i64,
    note: &'static str,
    /// Values above one are cut off.
    loses_range: bool,
}

/// Converts all layers of a texture array. Unlike the images of other textures,
/// they have one size for all of them together.
fn convert_array(
    value: &Value,
    data: &[u8],
    platform: Platform,
    limits: &Limits,
) -> Result<Option<Texture>> {
    let Some((format, is_srgb)) = graphics_format(integer(value, "m_Format")?) else {
        return Ok(None);
    };
    let Some(texture) = convert_texture(value, (format, "m_Depth"), data, platform, limits)? else {
        return Ok(None);
    };
    let mut known = GRAPHICS_FORMATS.iter();
    let found = known.find(|(format, ..)| *format == texture.format);
    let format = found.map(|&(_, srgb, linear)| if is_srgb { srgb } else { linear });
    let size = i64::try_from(texture.data.len()).ok();
    let (Some(format), Some(image_size)) = (format, size) else {
        return Err(Error::Unsupported("texture array".into()));
    };
    Ok(Some(Texture {
        format,
        image_size,
        ..texture
    }))
}

/// Converts a texture in `format`, with as many images as the field `count`
/// says. Returns `None` for a format that `platform` has too.
fn convert_texture(
    value: &Value,
    (format, count): (i64, &str),
    data: &[u8],
    platform: Platform,
    limits: &Limits,
) -> Result<Option<Texture>> {
    let is_native = match platform {
        Platform::Windows => [DXT1, DXT3, DXT5, BC4, BC5, BC6H, BC7, ARGB32].contains(&format),
        Platform::Android => {
            [ETC1, EAC_R, EAC_RG, ETC2_RGB, ETC2_RGBA1, ETC2_RGBA8].contains(&format)
                || astc(format).is_some()
        }
    };
    if PORTABLE.contains(&format) || is_native || data.is_empty() {
        return Ok(None);
    }
    let images = size(value, count)?;
    let one_image = |data: Vec<u8>, format, note| -> Result<Option<Texture>> {
        let image_size = i64::try_from(data.len() / images as usize);
        Ok(Some(Texture {
            data,
            format,
            image_size: image_size
                .map_err(|_| Error::Unsupported("texture is too large".into()))?,
            note,
            loses_range: false,
        }))
    };
    if format == ARGB32 {
        let mut data = data.to_vec();
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.rotate_left(1);
        }
        return one_image(data, RGBA32, "from ARGB32 to RGBA32");
    }
    let layout = Layout {
        width: size(value, "m_Width")?,
        height: size(value, "m_Height")?,
        mips: size(value, "m_MipCount")?,
        images,
    };
    let unpacked;
    let (source, data) = if [DXT1_CRUNCHED, DXT5_CRUNCHED].contains(&format) {
        let (source, blocks) = uncrunch(data, layout, limits)?;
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
        Platform::Android if [DXT1, DXT5].contains(&format) && data.len() <= SMALL => {
            to_rgba8(data, source, layout, limits)?
        }
        Platform::Android => to_etc2(data, source, layout, limits)?,
        Platform::Windows if is_whole => to_bc(data, source, layout, limits)?,
        Platform::Windows => to_rgba8(data, source, layout, limits)?,
    };
    let (new, note) = match (output.target, format) {
        (Target::Etc2Rgb, BC6H) => (ETC2_RGB, "from BC6H to ETC2; values above 1 are cut off"),
        (Target::Etc2Rgb, _) => (ETC2_RGB, "from DXT or BC7 to ETC2"),
        (Target::Etc2Rgba, _) => (ETC2_RGBA8, "from DXT or BC7 to ETC2 with alpha"),
        (Target::EacR, _) => (EAC_R, "from BC4 to EAC"),
        (Target::EacRg, _) => (EAC_RG, "from BC5 to EAC"),
        (Target::Bc1, 48..) => (DXT1, "from ASTC to DXT1"),
        (Target::Bc3, 48..) => (DXT5, "from ASTC to DXT5"),
        (Target::Rgba8, DXT1 | DXT5) => (RGBA32, "from DXT to RGBA32, as it is small"),
        (Target::Rgba8, 48..) => (RGBA32, "from ASTC to RGBA32, because of its size"),
        (Target::Bc1, _) => (DXT1, "from ETC to DXT1"),
        (Target::Bc3, _) => (DXT5, "from ETC to DXT5"),
        (Target::Bc4, _) => (BC4, "from EAC to BC4"),
        (Target::Bc5, _) => (BC5, "from EAC to BC5"),
        (Target::Rgba8, _) => (RGBA32, "from ETC to RGBA32, because of its size"),
    };
    let texture = one_image(output.data, new, note)?;
    Ok(texture.map(|texture| Texture {
        loses_range: format == BC6H,
        ..texture
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(fields: Vec<(&str, Value)>) -> Value {
        let fields = fields.into_iter();
        Value::Struct(fields.map(|(name, value)| (name.into(), value)).collect())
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
        let format = (format, "m_ImageCount");
        convert_texture(&value, format, data, platform, &Limits::default()).unwrap()
    }

    #[test]
    fn keeps_dark_texels_in_the_mips_of_small_textures() {
        let mut value = texture(DXT1, 8, 8);
        set_integer(value.field_mut("m_MipCount").unwrap(), 2).unwrap();
        let mut bytes = [0xff; 40];
        // Four white blocks, and then a smaller level that is white except for
        // two texels.
        bytes[32..].copy_from_slice(&[255, 255, 65, 8, 0, 4, 4, 0]);
        let format = (DXT1, "m_ImageCount");
        let limits = Limits::default();
        let small = convert_texture(&value, format, &bytes, Platform::Android, &limits);
        let small = small.unwrap().unwrap();
        assert_eq!((small.format, small.image_size), (RGBA32, 320));
        for (i, pixel) in small.data[256..].as_chunks::<4>().0.iter().enumerate() {
            let level = if i == 5 || i == 9 { 8 } else { 255 };
            assert_eq!(*pixel, [level, level, level, 255]);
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
            for format in PORTABLE {
                assert!(converted(format, [4, 4], &[7; 64], platform).is_none());
            }
        }
        assert!(converted(ETC2_RGB, [4, 4], &[7; 8], Platform::Android).is_none());
        assert!(converted(DXT5, [4, 4], &[7; 16], Platform::Windows).is_none());
    }

    /// A texture array with two layers of 64 by 64 pixels, without its data.
    fn array(format: i32) -> Value {
        fields(vec![
            ("m_Format", Value::I32(format)),
            ("m_Width", Value::I32(64)),
            ("m_Height", Value::I32(64)),
            ("m_Depth", Value::I32(2)),
            ("m_MipCount", Value::I32(2)),
        ])
    }

    #[test]
    fn converts_every_layer_of_a_texture_array() {
        let limits = Limits::default();
        let white = [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0];
        let black = [0; 8];
        // Each layer has all its levels before the next one starts.
        let layer = |first: [u8; 8], second: [u8; 8]| [first.repeat(256), second.repeat(64)];
        let data = [layer(white, black), layer(black, white)].concat().concat();
        let size = 2 * 320 * 8;
        for (platform, from, to) in [
            (Platform::Android, 96, 119),
            (Platform::Android, 97, 120),
            (Platform::Windows, 119, 96),
            (Platform::Windows, 120, 97),
        ] {
            let texture = convert_array(&array(from), &data, platform, &limits);
            let texture = texture.unwrap().unwrap();
            assert_eq!((texture.format, texture.image_size), (to, size), "{from}");
            assert_eq!(texture.data.len() as i64, size);
        }
        let texture = convert_array(&array(96), &data, Platform::Android, &limits);
        let texture = texture.unwrap().unwrap();
        let colors = [0, 256, 320, 576].map(|block| {
            let block = &texture.data[8 * block..];
            to_rgba(block, Source::Etc2Rgb, 1, 1, &limits).unwrap()[0][0]
        });
        assert_eq!(colors, [255, 0, 0, 255]);
        // Data that ends early.
        let cut = convert_array(&array(96), &data[..5000], Platform::Android, &limits);
        assert!(matches!(cut, Err(Error::Malformed(_))));
        for format in PORTABLE_LAYERS {
            let value = array(format as i32);
            let texture = convert_array(&value, &data, Platform::Android, &limits);
            assert!(texture.unwrap().is_none(), "{format}");
        }
    }

    #[test]
    fn refuses_layers_that_the_target_cannot_read() {
        let file = |version: &str| {
            let metadata = [
                version.as_bytes(),
                &[0],
                &19i32.to_le_bytes(),
                &[1],
                &[0; 21],
            ];
            let metadata = metadata.concat();
            let size = 20 + metadata.len() as u32;
            let header = [metadata.len() as u32, size, 21, size];
            let header = header.into_iter().flat_map(u32::to_be_bytes);
            header.chain([0; 4]).chain(metadata).collect::<Vec<_>>()
        };
        let (new, old) = (file("2019.4.28f1"), file("2018.4.0f1"));
        let limits = Limits::default();
        let new = SerializedFile::parse(&new, &limits).unwrap();
        let old = SerializedFile::parse(&old, &limits).unwrap();
        let check = |file: &SerializedFile, class, format, target| {
            check_layers(file, class, &array(format), target).is_ok()
        };
        let (pc, quest) = (Platform::Windows, Platform::Android);
        for class in [TEXTURE_3D, TEXTURE_ARRAY] {
            for target in [pc, quest] {
                for format in PORTABLE_LAYERS {
                    assert!(check(&new, class, format as i32, target), "{format}");
                    assert!(!check(&old, class, format as i32, target), "{format}");
                }
                // Signed bytes, and 16 bits a pixel.
                assert!(!check(&new, class, 12, target) && !check(&new, class, 69, target));
            }
        }
        // DXT1 and ETC2 arrays. 3D textures are not converted.
        assert!(check(&new, TEXTURE_ARRAY, 96, pc) && !check(&new, TEXTURE_ARRAY, 96, quest));
        assert!(check(&new, TEXTURE_ARRAY, 119, quest) && !check(&new, TEXTURE_ARRAY, 119, pc));
        assert!(!check(&new, TEXTURE_3D, 96, pc) && !check(&new, TEXTURE_3D, 96, quest));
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
        let red = read(R8, &[7, 9, 1, 1, 1]);
        assert_eq!(red.unwrap().0, [[7, 0, 0, 255], [9, 0, 0, 255]]);
        assert!(read(R8, &[0]).is_err());
        for format in [RGB24, RGBA32, ARGB32] {
            assert!(read(format, &[0; 5]).is_err(), "the second pixel is cut");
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
    fn converts_astc() {
        // One colour with half its alpha, for blocks of each size.
        let block = |alpha: u8| {
            let start = [0xfc, 0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
            [start, [0, 0, 0, 0, 0, 0, 0, alpha]].concat()
        };
        for (format, side) in [(48, 4), (49, 5), (50, 6), (51, 8), (52, 10), (53, 12)] {
            for (alpha, expected, bytes) in [(255, DXT1, 8), (127, DXT5, 16)] {
                let data = block(alpha).repeat((8usize).div_ceil(side).pow(2));
                let texture = converted(format, [8, 8], &data, Platform::Windows).unwrap();
                assert_eq!((texture.format, texture.data.len()), (expected, 4 * bytes));
                assert!(
                    texture.note.starts_with("from ASTC to DXT"),
                    "{}",
                    texture.note
                );
                assert!(!texture.loses_range);
            }
            // Quest has the format too.
            assert!(converted(format, [8, 8], &block(255), Platform::Android).is_none());
        }
        let odd = converted(50, [6, 6], &block(255), Platform::Windows).unwrap();
        assert_eq!((odd.format, odd.data.len()), (RGBA32, 6 * 6 * 4));
        assert_eq!(odd.note, "from ASTC to RGBA32, because of its size");
    }

    #[test]
    fn reports_lost_range() {
        let texture = converted(BC6H, [4, 4], &[0; 16], Platform::Android).unwrap();
        assert!(texture.loses_range);
    }
}
