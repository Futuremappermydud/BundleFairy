//! Input, output and patch-constant signatures.

use std::{collections::HashMap, fmt};

use bundle_fairy_core::{Error, Result};

use super::names::{Reader, record};
use crate::{
    sm5::{ComponentMask, MinPrecision},
    token::{Unpack, invalid, token_enum},
};

token_enum! {
    /// System meaning of a signature element. These are `D3D_NAME` values and
    /// differ from the names used in declarations.
    SignatureSemantic, "signature system value" {
        None = 0 "NONE",
        Position = 1 "POS",
        ClipDistance = 2 "CLIPDST",
        CullDistance = 3 "CULLDST",
        RenderTargetArrayIndex = 4 "RTINDEX",
        ViewportArrayIndex = 5 "VPINDEX",
        VertexId = 6 "VERTID",
        PrimitiveId = 7 "PRIMID",
        InstanceId = 8 "INSTID",
        IsFrontFace = 9 "FFACE",
        SampleIndex = 10 "SAMPLE",
        QuadEdgeTessFactor = 11 "QUADEDGE",
        QuadInsideTessFactor = 12 "QUADINT",
        TriEdgeTessFactor = 13 "TRIEDGE",
        TriInsideTessFactor = 14 "TRIINT",
        LineDetailTessFactor = 15 "LINEDET",
        LineDensityTessFactor = 16 "LINEDEN",
        Target = 64 "TARGET",
        Depth = 65 "DEPTH",
        Coverage = 66 "COVERAGE",
        DepthGreaterEqual = 67 "DEPTHGE",
        DepthLessEqual = 68 "DEPTHLE",
        StencilRef = 69 "STENCILREF",
        InnerCoverage = 70 "INNERCOV",
    }
}

token_enum! {
    ComponentType, "signature component type" {
        Unknown = 0 "unknown",
        Uint = 1 "uint",
        Int = 2 "int",
        Float = 3 "float",
    }
}

/// The record layout, which follows from the chunk tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureLayout {
    /// `ISGN`, `OSGN` and `PCSG`.
    Basic,
    /// `OSG5`: adds a geometry shader stream.
    Stream,
    /// `ISG1`, `OSG1` and `PSG1`: adds a stream and a minimum precision.
    StreamPrecision,
}

impl SignatureLayout {
    /// `None` if the chunk is not a signature.
    pub fn from_tag(tag: [u8; 4]) -> Option<Self> {
        match &tag {
            b"ISGN" | b"OSGN" | b"PCSG" => Some(Self::Basic),
            b"OSG5" => Some(Self::Stream),
            b"ISG1" | b"OSG1" | b"PSG1" => Some(Self::StreamPrecision),
            _ => None,
        }
    }

    fn stride(self) -> usize {
        match self {
            Self::Basic => 24,
            Self::Stream => 28,
            Self::StreamPrecision => 32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    pub layout: SignatureLayout,
    pub elements: Vec<SignatureElement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureElement {
    pub name: String,
    pub index: u32,
    pub system: SignatureSemantic,
    pub component: ComponentType,
    /// `None` for values with no register, such as depth output.
    pub register: Option<u32>,
    pub mask: ComponentMask,
    /// For inputs, the components that are read. For outputs, those that are
    /// never written.
    pub usage: ComponentMask,
    /// Zero if the layout has no streams.
    pub stream: u32,
    /// `Default` if the layout has no precision.
    pub precision: MinPrecision,
}

/// Follows the element count. Always the size of these two fields.
const TABLE: u32 = 8;

impl Signature {
    pub fn decode(tag: [u8; 4], data: &[u8]) -> Result<Self> {
        let layout = SignatureLayout::from_tag(tag)
            .ok_or_else(|| Error::Unsupported(format!("signature chunk {}", tag.escape_ascii())))?;
        let mut reader = Reader::new(data);
        let [count, table] = reader.fields(0)?;
        if table != TABLE {
            return Err(Error::Unsupported(format!("signature table at {table}")));
        }
        let mut elements = Vec::new();
        for index in 0..count {
            let mut start = record(table as usize, index, layout.stride())?;
            let mut stream = 0;
            if layout != SignatureLayout::Basic {
                [stream] = reader.fields(start)?;
                start += 4;
            }
            let [name, index, system, component, register, masks] = reader.fields(start)?;
            let precision = match layout {
                SignatureLayout::StreamPrecision => {
                    let [precision] = reader.fields(start + 24)?;
                    MinPrecision::from_token(precision)?
                }
                _ => MinPrecision::Default,
            };
            let mut masks = Unpack(masks);
            let (mask, usage) = (masks.take(0, 4), masks.take(8, 4));
            masks.finish("signature mask")?;
            elements.push(SignatureElement {
                name: reader.string(name)?,
                index,
                system: SignatureSemantic::from_token(system)?,
                component: ComponentType::from_token(component)?,
                register: (register != u32::MAX).then_some(register),
                mask: ComponentMask::from_bits(mask),
                usage: ComponentMask::from_bits(usage),
                stream,
                precision,
            });
        }
        Ok(Self { layout, elements })
    }

    /// Writes the chunk data. Equal names share one string, as `fxc` does.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let too_large = || invalid("signature is too large");
        let names = self
            .elements
            .len()
            .checked_mul(self.layout.stride())
            .and_then(|size| size.checked_add(TABLE as usize))
            .ok_or_else(too_large)?;
        let mut strings = Vec::new();
        let mut known = HashMap::new();
        let count = u32::try_from(self.elements.len()).map_err(|_| too_large())?;
        let mut out = Vec::new();
        out.extend(count.to_le_bytes());
        out.extend(TABLE.to_le_bytes());
        for element in &self.elements {
            if element.name.contains('\0') || element.register == Some(u32::MAX) {
                return Err(invalid("bad signature name or register"));
            }
            let name = *known.entry(element.name.as_str()).or_insert_with(|| {
                let start = names + strings.len();
                strings.extend(element.name.as_bytes());
                strings.push(0);
                start
            });
            let name = u32::try_from(name).map_err(|_| too_large())?;
            if self.layout != SignatureLayout::Basic {
                out.extend(element.stream.to_le_bytes());
            } else if element.stream != 0 {
                return Err(invalid("signature layout has no streams"));
            }
            for field in [
                name,
                element.index,
                element.system as u32,
                element.component as u32,
                element.register.unwrap_or(u32::MAX),
                element.mask.bits() | element.usage.bits() << 8,
            ] {
                out.extend(field.to_le_bytes());
            }
            if self.layout == SignatureLayout::StreamPrecision {
                out.extend((element.precision as u32).to_le_bytes());
            } else if element.precision != MinPrecision::Default {
                return Err(invalid("signature layout has no precision"));
            }
        }
        out.append(&mut strings);
        out.resize(out.len().next_multiple_of(4), 0xab);
        Ok(out)
    }
}

impl fmt::Display for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for element in &self.elements {
            write!(f, "// {}{} ", element.name, element.index)?;
            match element.register {
                Some(register) => write!(f, "r{register}")?,
                None => write!(f, "no register")?,
            }
            write!(
                f,
                ".{} {} {} usage {}",
                element.mask, element.system, element.component, element.usage
            )?;
            if element.stream != 0 {
                write!(f, " stream {}", element.stream)?;
            }
            if element.precision != MinPrecision::Default {
                write!(f, " {}", element.precision)?;
            }
            writeln!(f)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(name: &str, index: u32) -> SignatureElement {
        SignatureElement {
            name: name.into(),
            index,
            system: SignatureSemantic::None,
            component: ComponentType::Float,
            register: Some(index),
            mask: ComponentMask::from_bits(0b0111),
            usage: ComponentMask::from_bits(0b0001),
            stream: 0,
            precision: MinPrecision::Default,
        }
    }

    #[test]
    fn encodes_the_documented_layout() {
        let signature = Signature {
            layout: SignatureLayout::Basic,
            elements: vec![element("UV", 0), element("UV", 1)],
        };
        let words: [u32; 14] = [2, 8, 56, 0, 0, 3, 0, 0x0107, 56, 1, 0, 3, 1, 0x0107];
        let mut expected: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        expected.extend(b"UV\0\xab");
        assert_eq!(signature.encode().unwrap(), expected);
        assert_eq!(Signature::decode(*b"ISGN", &expected).unwrap(), signature);
        assert!(signature.to_string().contains("UV1 r1.xyz NONE float"));
    }

    #[test]
    fn round_trips_every_layout_and_rejects_truncation() {
        for (tag, stream, precision) in [
            (*b"OSGN", 0, MinPrecision::Default),
            (*b"OSG5", 2, MinPrecision::Default),
            (*b"OSG1", 1, MinPrecision::Float16),
        ] {
            let signature = Signature {
                layout: SignatureLayout::from_tag(tag).unwrap(),
                elements: vec![
                    SignatureElement {
                        system: SignatureSemantic::Depth,
                        register: None,
                        stream,
                        precision,
                        ..element("SV_Depth", 0)
                    },
                    element("ABC", 3),
                ],
            };
            // "ABC" ends on a boundary, so no byte is padding.
            let data = signature.encode().unwrap();
            assert_eq!(Signature::decode(tag, &data).unwrap(), signature);
            let used = data.iter().rposition(|byte| *byte != 0xab).unwrap() + 1;
            for len in 0..used {
                assert!(Signature::decode(tag, &data[..len]).is_err());
            }
        }
    }

    #[test]
    fn rejects_unknown_values() {
        let good = Signature {
            layout: SignatureLayout::Basic,
            elements: vec![element("A", 0)],
        }
        .encode()
        .unwrap();
        // System value, component type and reserved mask bits.
        for offset in [16, 20, 30] {
            let mut bad = good.clone();
            bad[offset] = 0x7f;
            let result = Signature::decode(*b"ISGN", &bad);
            assert!(matches!(result, Err(Error::Unsupported(_))), "{offset}");
        }
        assert!(Signature::decode(*b"ABCD", &good).is_err());
    }
}
