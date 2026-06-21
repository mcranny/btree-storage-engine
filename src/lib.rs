//! A small, page-oriented, disk-backed B-tree key-value engine.
//!
//! [`Engine`] stores signed 64-bit keys and byte-string values, with point
//! lookup, overwrite, rebalancing deletion, inclusive range scans, and clean
//! close/reopen persistence.

mod engine;
mod error;
mod format;
mod node;
mod pager;

pub use engine::{Durability, Engine};
pub use error::{Error, Result};
pub use format::{MAX_KEYS, MAX_VALUE_SIZE, MIN_DEGREE, PAGE_SIZE, PageId};
pub use node::{Entry, Node, NodeKind};
pub use pager::Pager;
