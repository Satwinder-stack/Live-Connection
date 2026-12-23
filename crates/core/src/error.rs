/// Errors produced by the core library.
///
/// Messages are safe to show to the user: they never contain secret material.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("could not read or write stored data: {0}")]
    Json(#[from] serde_json::Error),

    #[error("secure credential storage failed: {0}")]
    Secret(String),

    #[error("the operating system's random number generator failed")]
    Rng,

    /// Input from the user was rejected. The message explains why.
    #[error("{0}")]
    Invalid(String),

    #[error("the item no longer exists")]
    NotFound,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn invalid(msg: impl Into<String>) -> Self {
        Error::Invalid(msg.into())
    }
}
