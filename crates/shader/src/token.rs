//! Helpers for reading and writing packed 32-bit tokens.

use bundle_fairy_core::{Error, Result};

/// Declares an enum with fixed token values. Unknown values are `Unsupported`.
macro_rules! token_enum {
    ($(#[$meta:meta])* $name:ident, $what:literal {
        $($(#[$note:meta])* $variant:ident = $value:literal $text:literal,)*
    }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $($(#[$note])* $variant = $value,)*
        }

        impl $name {
            pub(crate) fn from_token(value: u32) -> bundle_fairy_core::Result<Self> {
                match value {
                    $($value => Ok(Self::$variant),)*
                    _ => Err(bundle_fairy_core::Error::Unsupported(format!(
                        concat!($what, " {}"),
                        value
                    ))),
                }
            }

            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.name())
            }
        }
    };
}
pub(crate) use token_enum;

/// Takes a token apart, so that bits nobody asked for are noticed.
pub(crate) struct Unpack(pub u32);

impl Unpack {
    pub fn take(&mut self, shift: u32, width: u32) -> u32 {
        let mask = mask(width) << shift;
        let value = (self.0 & mask) >> shift;
        self.0 &= !mask;
        value
    }

    pub fn flag(&mut self, shift: u32) -> bool {
        self.take(shift, 1) != 0
    }

    /// Fails if any bit was set but never taken.
    pub fn finish(self, what: &str) -> Result<()> {
        if self.0 != 0 {
            return Err(Error::Unsupported(format!(
                "{what} with reserved bits {:#x}",
                self.0
            )));
        }
        Ok(())
    }
}

/// Builds a token from fields, refusing values that do not fit.
#[derive(Clone, Copy)]
pub(crate) struct Pack(pub u32);

impl Pack {
    pub fn put(&mut self, shift: u32, width: u32, value: u32) -> Result<()> {
        if value > mask(width) {
            return Err(invalid(format!("{value} does not fit in {width} bits")));
        }
        self.0 |= value << shift;
        Ok(())
    }
}

/// `width` is always a literal below 32.
fn mask(width: u32) -> u32 {
    (1 << width) - 1
}

/// Error for an in-memory shader that cannot be written.
pub(crate) fn invalid(what: impl std::fmt::Display) -> Error {
    Error::Unsupported(format!("cannot encode shader: {what}"))
}

pub(crate) fn u32_at(input: &[u8], offset: usize) -> Option<u32> {
    let bytes = input.get(offset..)?.first_chunk::<4>()?;
    Some(u32::from_le_bytes(*bytes))
}
