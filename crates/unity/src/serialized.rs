use bundle_fairy_core::{Error, Result};

use crate::reader::Reader;

/// Unity's `BuildTarget`, limited to the ones we meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildTarget {
    Windows,
    Android,
    Other(i32),
}

impl BuildTarget {
    /// The number that Unity stores for Android.
    pub const ANDROID: i32 = 13;

    pub fn from_raw(raw: i32) -> Self {
        match raw {
            5 | 19 => Self::Windows,
            Self::ANDROID => Self::Android,
            other => Self::Other(other),
        }
    }
}

/// The leading metadata of a serialized file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerializedHeader {
    pub format: u32,
    pub unity_version: String,
    pub target: BuildTarget,
}

impl SerializedHeader {
    pub fn parse(input: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(input);
        reader.take(8)?; // Metadata and file size; zero from format 22 on.
        let format = reader.u32_be()?;
        if !(17..=22).contains(&format) {
            return Err(Error::Unsupported(format!("serialized format {format}")));
        }
        reader.take(4)?; // Data offset.
        let [big_endian, ..] = reader.array::<4>()?;
        if format >= 22 {
            reader.take(28)?; // 64-bit replacements for the fields above.
        }
        let unity_version = reader.cstr()?;
        let target = reader.array::<4>()?;
        let target = if big_endian != 0 {
            i32::from_be_bytes(target)
        } else {
            i32::from_le_bytes(target)
        };
        Ok(Self {
            format,
            unity_version,
            target: BuildTarget::from_raw(target),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_header_layouts() {
        for (format, extra) in [(21u32, 0), (22, 28)] {
            let mut input = vec![0; 8];
            input.extend(format.to_be_bytes());
            input.extend([0; 8]);
            input.extend(vec![0; extra]);
            input.extend(b"2021.3.16f1\0");
            input.extend(13i32.to_le_bytes());
            let header = SerializedHeader::parse(&input).unwrap();
            assert_eq!(header.unity_version, "2021.3.16f1");
            assert_eq!(header.target, BuildTarget::Android);
        }
    }
}
