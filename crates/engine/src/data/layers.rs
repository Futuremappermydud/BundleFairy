//! Read an original Texture2D as one array layer. Keep all authored mip
//! levels in Unity order. Transfer encoding and sampling belong to the array.

use super::{
    BC7, Bundle, DXT1, DXT1_CRUNCHED, DXT3, DXT5, DXT5_CRUNCHED, Limits, RGB24, RGBA32, Source,
    Stream, TEXTURE_2D, Value, compressed, crunch_payload, integer, size, texture_bytes,
    texture_layout, to_rgba8,
};
use bundle_fairy_texture::{uncrunch, volume_texels};

/// Decline ambiguous or unsupported input so the original textures can stay in use.
pub(crate) fn decode(bundle: &Bundle, value: &Value, limits: &Limits) -> Option<Vec<u8>> {
    let stream = Stream::of(value).ok()?;
    let data = match stream {
        Some(stream) => {
            if stream.field != "m_StreamData" || !texture_bytes(value, None).ok()?.is_empty() {
                return None;
            }
            stream.read(bundle).ok()?
        }
        None => texture_bytes(value, None).ok()?,
    };
    decode_data(value, data, limits)
}

fn decode_data(value: &Value, data: &[u8], limits: &Limits) -> Option<Vec<u8>> {
    let layout = texture_layout(value).ok()?;
    if layout.images != 1
        || integer(value, "m_TextureDimension").ok()? != 2
        || size(value, "m_CompleteImageSize").ok()? as usize != data.len()
        || value
            .get("m_MipsStripped")
            .is_some_and(|n| n.as_i64() != Some(0))
        || value
            .get("m_IsPreProcessed")
            .is_some_and(|b| b.as_bool() != Some(false))
    {
        return None;
    }
    let count = volume_texels([layout.width, layout.height, 1], layout.mips).ok()?;
    let bytes = count.checked_mul(4)?;
    limits.check_unpacked(bytes).ok()?;
    let format = integer(value, "m_TextureFormat").ok()?;
    let decoded = match format {
        RGBA32 if data.len() as u64 == bytes => data.to_vec(),
        RGB24 if data.len() as u64 == count * 3 => {
            let mut out = Vec::with_capacity(bytes as usize);
            for &[r, g, b] in data.as_chunks::<3>().0 {
                out.extend([r, g, b, 255]);
            }
            out
        }
        DXT1 | DXT3 | DXT5 | BC7 => {
            // Match the palette used for a standalone PC texture.
            let source = if format == DXT1 && data.len() > 1024 {
                Source::Bc1Pc
            } else {
                compressed(format)?
            };
            to_rgba8(data, source, layout, limits).ok()?.data
        }
        DXT1_CRUNCHED | DXT5_CRUNCHED => {
            let payload = crunch_payload(value, TEXTURE_2D, data, format, limits).ok()?;
            let (source, blocks) = uncrunch(payload, layout, limits).ok()?;
            to_rgba8(&blocks, source, layout, limits).ok()?.data
        }
        _ => return None,
    };
    (decoded.len() as u64 == bytes).then_some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture(format: i64, mips: i32, bytes: usize) -> Value {
        Value::Struct(vec![
            ("m_TextureFormat".into(), Value::I32(format as i32)),
            ("m_TextureDimension".into(), Value::I32(2)),
            ("m_Width".into(), Value::I32(3)),
            ("m_Height".into(), Value::I32(1)),
            ("m_ImageCount".into(), Value::I32(1)),
            ("m_MipCount".into(), Value::I32(mips)),
            ("m_CompleteImageSize".into(), Value::U32(bytes as u32)),
        ])
    }

    #[test]
    fn keeps_npot_mips_in_storage_order_without_gamma_conversion() {
        let rgb = [0, 64, 128, 1, 2, 3, 7, 9, 11, 12, 31, 200];
        let rgba = [
            0, 64, 128, 255, 1, 2, 3, 255, 7, 9, 11, 255, 12, 31, 200, 255,
        ];
        let limits = Limits::default();
        let src = texture(RGB24, 2, rgb.len());
        assert_eq!(decode_data(&src, &rgb, &limits), Some(rgba.to_vec()));
        let src = texture(RGBA32, 2, rgba.len());
        let mut translucent = rgba;
        translucent[3] = 13;
        assert_eq!(
            decode_data(&src, &translucent, &limits),
            Some(translucent.to_vec())
        );
        let too_small = Limits {
            max_unpacked_bytes: 15,
            ..limits
        };
        assert!(decode_data(&src, &rgba, &too_small).is_none());
    }

    #[test]
    fn checks_blocks_for_each_mip_including_the_tail() {
        for (format, block) in [(DXT1, 8), (DXT3, 16), (DXT5, 16), (BC7, 16)] {
            let limits = Limits::default();
            let full = vec![1; 2 * block];
            let src = texture(format, 2, full.len());
            assert_eq!(decode_data(&src, &full, &limits).map(|v| v.len()), Some(16));
            for len in [block, full.len() + 1] {
                let src = texture(format, 2, len);
                assert!(decode_data(&src, &vec![1; len], &limits).is_none());
            }
        }
    }

    #[test]
    fn declines_inconsistent_or_unsupported_layers() {
        let invalid = [
            texture(RGBA32, 3, 16),
            texture(RGBA32, 2, 15),
            texture(RGB24, 2, 16),
            texture(DXT1_CRUNCHED, 2, 16),
            texture(DXT5_CRUNCHED, 1, 16),
            texture(super::super::RGBA_HALF, 2, 16),
        ];
        for src in invalid {
            assert!(decode_data(&src, &[0; 16], &Limits::default()).is_none());
        }
    }
}
