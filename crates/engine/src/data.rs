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
/// 3D textures, texture arrays and cube map arrays. Some map bundles have the
/// first two.
const OTHER_TEXTURES: [i32; 3] = [117, 187, 188];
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
const ASTC: [(i64, Astc); 6] = [
    (48, Astc::X4),
    (49, Astc::X5),
    (50, Astc::X6),
    (51, Astc::X8),
    (52, Astc::X10),
    (53, Astc::X12),
];
/// Formats that both platforms read.
const PORTABLE: [i64; 3] = [ALPHA8, RGB24, RGBA32];

/// Alignment of each piece of data in a resource file.
const RESOURCE_ALIGN: usize = 16;

/// Checks that a finished file only has data that `target` can use.
pub fn check(
    file: &SerializedFile,
    bundle: &Bundle,
    target: Platform,
    limits: &Limits,
) -> Result<()> {
    let compressed: &[i64] = match target {
        Platform::Android => &[EAC_R, EAC_RG, ETC2_RGB, ETC2_RGBA8],
        Platform::Windows => &[DXT1, DXT5, BC4, BC5, BC6H, BC7],
    };
    for object in &file.objects {
        let class = file.object_type(object)?.class_id;
        let value = file.read_fields(object, limits, |field| {
            stream_field(field) || field == "m_TextureFormat"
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
    }
    Ok(())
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
        if OTHER_TEXTURES.contains(&class) {
            return Err(Error::Unsupported(format!("texture of class {class}")));
        }
        // Most objects need only their stream reference. Avoid building a
        // Value for every vertex in a mesh or every field of a shader.
        let edit = [TEXTURE_2D, CUBEMAP, VIDEO].contains(&class)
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
        if [TEXTURE_2D, CUBEMAP].contains(&class) {
            let data = match streamed {
                Some(data) => data,
                None => value.field("image data")?.as_bytes().unwrap_or_default(),
            };
            converted = convert_texture(&value, data, target, limits)?;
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
            set_integer(value.field_mut("m_TextureFormat")?, converted.format)?;
            set_integer(
                value.field_mut("m_CompleteImageSize")?,
                converted.image_size,
            )?;
            changed = true;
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

/// Returns `None` for a format that `platform` has too.
fn convert_texture(
    value: &Value,
    data: &[u8],
    platform: Platform,
    limits: &Limits,
) -> Result<Option<Texture>> {
    let format = integer(value, "m_TextureFormat")?;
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
    let images = size(value, "m_ImageCount")?;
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
        convert_texture(&value, data, platform, &Limits::default()).unwrap()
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
