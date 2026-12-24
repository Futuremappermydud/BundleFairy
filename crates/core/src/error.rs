use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// The input is damaged or is not what it claims to be.
    #[error("malformed input: {0}")]
    Malformed(String),
    /// The input is valid, but BundleFairy cannot handle it yet.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// Handling the input would exceed a configured [`crate::Limits`] value.
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    #[error("unknown target profile: {0}")]
    UnknownProfile(String),
}
