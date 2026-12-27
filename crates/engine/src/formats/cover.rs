//! Cover pictures of assets.

use bundle_fairy_core::{Error, Limits, Result};
use bundle_fairy_unity::{Bundle, SerializedFile};

use super::scene::{Reference, reference};
use crate::data;

const TEXTURE_2D: i32 = 28;
const SPRITE: i32 = 213;

/// The texture that a cover refers to, itself or as a sprite. `None` if it is
/// not in this file.
pub fn texture(
    file: &SerializedFile<'_>,
    limits: &Limits,
    mut cover: Reference,
) -> Result<Option<Reference>> {
    if cover.path_id == 0 || cover.file_id != 0 {
        return Ok(None);
    }
    if let Some(object) = file.object(cover.path_id)
        && file.object_type(object)?.class_id == SPRITE
    {
        let sprite = file.read_object(object, limits)?;
        let render = sprite.field("m_RD")?;
        cover = reference(render.field("texture")?)?;
        // A sprite needs its atlas to resolve this field when it is packed.
        if cover.path_id == 0 || cover.file_id != 0 {
            return Ok(None);
        }
    }
    Ok(file
        .object(cover.path_id)
        .filter(|object| {
            file.object_type(object)
                .is_ok_and(|kind| kind.class_id == TEXTURE_2D)
        })
        .map(|_| cover))
}

/// Writes a texture as PNG.
pub fn png(
    bundle: &Bundle,
    file: &SerializedFile,
    cover: Reference,
    limits: &Limits,
) -> Result<Vec<u8>> {
    let object = file
        .object(cover.path_id)
        .ok_or_else(|| Error::Malformed("no cover texture".into()))?;
    let value = file.read_object(object, limits)?;
    let (pixels, width, height) = data::pixels(&value, bundle, limits)?;
    let mut bytes = Vec::with_capacity(pixels.len() * 4);
    // Unity stores the bottom row first.
    for row in pixels.chunks_exact(width as usize).rev() {
        bytes.extend_from_slice(row.as_flattened());
    }
    let mut output = Vec::new();
    let mut encoder = png::Encoder::new(&mut output, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let write = |encoder: png::Encoder<&mut Vec<u8>>| {
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&bytes)?;
        writer.finish()
    };
    write(encoder).map_err(|error| Error::Malformed(format!("cover image: {error}")))?;
    Ok(output)
}
