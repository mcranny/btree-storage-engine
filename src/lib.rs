//! Page-oriented storage primitives for a small disk-backed B-tree.
//!
//! The crate is intentionally incomplete while the storage foundation is being
//! validated. The public database API will be added after page encoding and
//! allocation are stable.

mod engine;
mod error;
mod format;
mod node;
mod pager;

pub use engine::Engine;
pub use error::{Error, Result};
pub use format::{MAX_VALUE_SIZE, MIN_DEGREE, PAGE_SIZE, PageId};
pub use node::{Entry, Node, NodeKind};
pub use pager::Pager;
