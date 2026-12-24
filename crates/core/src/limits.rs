use crate::{Error, Result};

/// Resource bounds for one conversion. Assets are untrusted input everywhere.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_input_bytes: u64,
    /// Total decompressed bytes for each bundle or archive.
    pub max_unpacked_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input_bytes: 256 << 20,
            max_unpacked_bytes: 1 << 30,
        }
    }
}

impl Limits {
    pub fn check_input(&self, len: usize) -> Result<()> {
        check("input size", len as u64, self.max_input_bytes)
    }

    pub fn check_unpacked(&self, len: u64) -> Result<()> {
        check("unpacked size", len, self.max_unpacked_bytes)
    }
}

fn check(what: &str, actual: u64, max: u64) -> Result<()> {
    if actual > max {
        return Err(Error::LimitExceeded(format!("{what} {actual} > {max}")));
    }
    Ok(())
}
