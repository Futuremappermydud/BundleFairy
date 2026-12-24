use bundle_fairy_core::{Error, Result};

/// A cursor over the 32-bit tokens of a program or of one instruction.
pub(super) struct Tokens<'a> {
    words: &'a [u32],
}

impl<'a> Tokens<'a> {
    pub fn new(words: &'a [u32]) -> Self {
        Self { words }
    }

    pub fn next(&mut self) -> Result<u32> {
        let (first, rest) = self.words.split_first().ok_or_else(truncated)?;
        self.words = rest;
        Ok(*first)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u32; N]> {
        let (first, rest) = self.words.split_first_chunk().ok_or_else(truncated)?;
        self.words = rest;
        Ok(*first)
    }

    /// The next `len` tokens, as a cursor of their own.
    pub fn split(&mut self, len: usize) -> Result<Tokens<'a>> {
        let (first, rest) = self.words.split_at_checked(len).ok_or_else(truncated)?;
        self.words = rest;
        Ok(Tokens::new(first))
    }

    pub fn rest(self) -> &'a [u32] {
        self.words
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

fn truncated() -> Error {
    Error::Malformed("truncated shader program".into())
}
