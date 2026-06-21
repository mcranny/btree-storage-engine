use std::fmt::{self, Display, Formatter};
use std::io;

/// Errors returned by storage and file-format operations.
#[derive(Debug)]
pub enum Error {
    /// An operating-system or filesystem operation failed.
    Io(io::Error),
    /// The database contents violate the documented on-disk format.
    Corrupt(String),
    /// The database uses a file-format version this crate cannot read.
    UnsupportedVersion(u16),
    /// A supplied value is larger than the fixed-size on-page value slot.
    ValueTooLarge { actual: usize, maximum: usize },
    /// A node violates a structural invariant required by its page encoding.
    InvalidNode(String),
    /// A caller referenced a page outside the database file.
    InvalidPageId(u64),
    /// One atomic operation dirtied more pages than the buffer pool can hold.
    TransactionTooLarge { pages: usize, maximum: usize },
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Corrupt(message) => write!(f, "corrupt database: {message}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported database format version {version}")
            }
            Self::ValueTooLarge { actual, maximum } => {
                write!(f, "value is {actual} bytes; maximum is {maximum} bytes")
            }
            Self::InvalidNode(message) => write!(f, "invalid node: {message}"),
            Self::InvalidPageId(page_id) => write!(f, "invalid page id {page_id}"),
            Self::TransactionTooLarge { pages, maximum } => write!(
                f,
                "transaction requires {pages} dirty pages; buffer pool holds {maximum}"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Result type used throughout the storage engine.
pub type Result<T> = std::result::Result<T, Error>;
