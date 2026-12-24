use bundle_fairy_core::{Error, Result};

use crate::reader::Reader;

/// Byte order of a serialized file's metadata and objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
}

/// Reads numbers in either byte order. Anything that could not be written back
/// exactly, such as non-zero padding, is an error.
pub(crate) struct EndianReader<'a> {
    pub inner: Reader<'a>,
    pub endian: Endian,
}

impl<'a> EndianReader<'a> {
    pub fn new(data: &'a [u8], endian: Endian) -> Self {
        Self {
            inner: Reader::new(data),
            endian,
        }
    }

    pub fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        self.inner.take(len)
    }

    /// The next `N` bytes, in little-endian order.
    pub fn le<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut bytes = self.inner.array()?;
        if self.endian == Endian::Big {
            bytes.reverse();
        }
        Ok(bytes)
    }

    pub fn u8(&mut self) -> Result<u8> {
        self.le().map(u8::from_le_bytes)
    }

    pub fn u16(&mut self) -> Result<u16> {
        self.le().map(u16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Result<u32> {
        self.le().map(u32::from_le_bytes)
    }

    pub fn i32(&mut self) -> Result<i32> {
        self.le().map(i32::from_le_bytes)
    }

    pub fn u64(&mut self) -> Result<u64> {
        self.le().map(u64::from_le_bytes)
    }

    pub fn i64(&mut self) -> Result<i64> {
        self.le().map(i64::from_le_bytes)
    }

    pub fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(Error::Malformed(format!("{other} is not a bool"))),
        }
    }

    /// A signed 32-bit element count.
    pub fn count(&mut self) -> Result<usize> {
        let count = self.i32()?;
        usize::try_from(count).map_err(|_| Error::Malformed(format!("negative count {count}")))
    }

    pub fn cstr(&mut self) -> Result<String> {
        let rest = self.inner.rest();
        let len = rest
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(|| Error::Malformed("unterminated string".into()))?;
        let text = std::str::from_utf8(self.take(len)?)
            .map_err(|_| Error::Malformed("metadata string is not UTF-8".into()))?;
        self.take(1)?;
        Ok(text.to_owned())
    }

    pub fn align(&mut self, to: usize) -> Result<()> {
        let pos = self.inner.pos();
        let padding = self.take(pos.next_multiple_of(to) - pos)?;
        if padding.iter().any(|byte| *byte != 0) {
            return Err(Error::Unsupported(format!(
                "non-zero alignment padding at byte {pos}"
            )));
        }
        Ok(())
    }
}

pub(crate) struct EndianWriter {
    pub out: Vec<u8>,
    pub endian: Endian,
}

impl EndianWriter {
    pub fn new(endian: Endian) -> Self {
        Self {
            out: Vec::new(),
            endian,
        }
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    /// Writes a number given as little-endian bytes.
    pub fn le<const N: usize>(&mut self, mut bytes: [u8; N]) {
        if self.endian == Endian::Big {
            bytes.reverse();
        }
        self.bytes(&bytes);
    }

    pub fn count(&mut self, count: usize) -> Result<()> {
        let count = i32::try_from(count)
            .map_err(|_| Error::LimitExceeded(format!("{count} elements in one array")))?;
        self.le(count.to_le_bytes());
        Ok(())
    }

    pub fn cstr(&mut self, text: &str) -> Result<()> {
        if text.contains('\0') {
            return Err(Error::Malformed("metadata string contains NUL".into()));
        }
        self.bytes(text.as_bytes());
        self.bytes(&[0]);
        Ok(())
    }

    pub fn align(&mut self, to: usize) {
        self.out.resize(self.out.len().next_multiple_of(to), 0);
    }
}
