use std::path::Path;

use crate::{Pager, Result};

/// A single-process handle to a disk-backed B-tree database.
///
/// The current milestone supports opening, point lookup, and explicit close.
/// Mutation and range operations are added in subsequent V1 checkpoints.
#[derive(Debug)]
pub struct Engine {
    pager: Pager,
}

impl Engine {
    /// Opens an existing database or creates a new empty database.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the file cannot be opened or initialized, and
    /// a format error when an existing file is malformed or unsupported.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            pager: Pager::open(path)?,
        })
    }

    /// Returns a copy of the value associated with `key`.
    ///
    /// Missing keys and lookups in an empty tree return `Ok(None)`. This method
    /// traverses one root-to-leaf path and validates every page it reads.
    ///
    /// # Errors
    ///
    /// Returns an I/O or corruption error when a referenced node cannot be
    /// read or decoded.
    pub fn get(&mut self, key: i64) -> Result<Option<Vec<u8>>> {
        let Some(mut page_id) = self.pager.root() else {
            return Ok(None);
        };

        loop {
            let node = self.pager.read_node(page_id)?;
            match node.entries().binary_search_by_key(&key, crate::Entry::key) {
                Ok(index) => return Ok(Some(node.entries()[index].value().to_vec())),
                Err(_) if node.children().is_empty() => return Ok(None),
                Err(index) => page_id = node.children()[index],
            }
        }
    }

    /// Flushes database metadata and all prior page writes.
    ///
    /// Dropping an engine also attempts a best-effort flush, but callers should
    /// use this method when they need I/O failures to be reported.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when data cannot be written or synchronized.
    pub fn close(mut self) -> Result<()> {
        self.pager.flush()
    }
}
