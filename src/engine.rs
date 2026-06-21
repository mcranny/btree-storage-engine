use std::path::Path;

use crate::format::{MAX_KEYS, MIN_DEGREE};
use crate::{Entry, Node, NodeKind, PageId, Pager, Result};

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

    /// Inserts or replaces one key/value record.
    ///
    /// Values may contain arbitrary bytes up to 256 bytes. Supplying an
    /// existing key replaces its value without increasing the record count.
    /// The operation splits full nodes before descending, including replacing
    /// a full root with a new internal root when necessary.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ValueTooLarge`] for values over 256 bytes, or an
    /// I/O, corruption, or structural error if the tree cannot be updated.
    pub fn put(&mut self, key: i64, value: impl Into<Vec<u8>>) -> Result<()> {
        let entry = Entry::new(key, value)?;
        let Some(root_id) = self.pager.root() else {
            let root_id = self.pager.allocate_page()?;
            let root = Node::new(NodeKind::Leaf, None, vec![entry], vec![])?;
            self.pager.write_node(root_id, &root)?;
            self.pager.set_root(Some(root_id))?;
            return Ok(());
        };

        let root = self.pager.read_node(root_id)?;
        if root.entries().len() == MAX_KEYS {
            let new_root_id = self.pager.allocate_page()?;
            let old_root = Self::copy_node(&root, Some(new_root_id), None, None)?;
            self.pager.write_node(root_id, &old_root)?;
            let new_root = Node::new(NodeKind::Internal, None, vec![], vec![root_id])?;
            let new_root = self.split_child(new_root_id, &new_root, 0)?;
            self.pager.set_root(Some(new_root_id))?;
            self.insert_from_node(new_root_id, new_root, entry)
        } else {
            self.insert_from_node(root_id, root, entry)
        }
    }

    /// Returns all records with keys in the inclusive interval `start..=end`.
    ///
    /// Results are ordered by key. An empty tree, an inverted interval, or an
    /// interval containing no records returns an empty vector.
    ///
    /// # Errors
    ///
    /// Returns an I/O or corruption error when a traversed page cannot be read.
    pub fn range(&mut self, start: i64, end: i64) -> Result<Vec<(i64, Vec<u8>)>> {
        if start > end {
            return Ok(Vec::new());
        }
        let Some(root_id) = self.pager.root() else {
            return Ok(Vec::new());
        };
        let mut records = Vec::new();
        self.scan_range(root_id, start, end, &mut records)?;
        Ok(records)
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

    fn insert_non_full(&mut self, page_id: PageId, entry: Entry) -> Result<()> {
        let node = self.pager.read_node(page_id)?;
        self.insert_from_node(page_id, node, entry)
    }

    fn scan_range(
        &mut self,
        page_id: PageId,
        start: i64,
        end: i64,
        records: &mut Vec<(i64, Vec<u8>)>,
    ) -> Result<()> {
        let node = self.pager.read_node(page_id)?;
        for (index, entry) in node.entries().iter().enumerate() {
            if entry.key() > start && node.kind() == NodeKind::Internal {
                self.scan_range(node.children()[index], start, end, records)?;
            }
            if entry.key() > end {
                return Ok(());
            }
            if entry.key() >= start {
                records.push((entry.key(), entry.value().to_vec()));
            }
        }
        if node.kind() == NodeKind::Internal
            && node.entries().last().is_none_or(|entry| entry.key() < end)
        {
            self.scan_range(
                *node.children().last().expect("internal node has a child"),
                start,
                end,
                records,
            )?;
        }
        Ok(())
    }

    fn insert_from_node(&mut self, page_id: PageId, node: Node, entry: Entry) -> Result<()> {
        match node
            .entries()
            .binary_search_by_key(&entry.key(), Entry::key)
        {
            Ok(index) => {
                let replacement =
                    Self::copy_node(&node, node.parent(), Some((index, entry)), None)?;
                self.pager.write_node(page_id, &replacement)
            }
            Err(index) if node.kind() == NodeKind::Leaf => {
                let mut entries = node.entries().to_vec();
                entries.insert(index, entry);
                let updated = Node::new(NodeKind::Leaf, node.parent(), entries, vec![])?;
                self.pager.write_node(page_id, &updated)
            }
            Err(mut index) => {
                let child_id = node.children()[index];
                let child = self.pager.read_node(child_id)?;
                let mut parent = node;
                if child.entries().len() == MAX_KEYS {
                    parent = self.split_child(page_id, &parent, index)?;
                    match entry.key().cmp(&parent.entries()[index].key()) {
                        std::cmp::Ordering::Equal => {
                            let replacement = Self::copy_node(
                                &parent,
                                parent.parent(),
                                Some((index, entry)),
                                None,
                            )?;
                            return self.pager.write_node(page_id, &replacement);
                        }
                        std::cmp::Ordering::Greater => index += 1,
                        std::cmp::Ordering::Less => {}
                    }
                }
                self.insert_non_full(parent.children()[index], entry)
            }
        }
    }

    fn split_child(
        &mut self,
        parent_id: PageId,
        parent: &Node,
        child_index: usize,
    ) -> Result<Node> {
        let child_id = parent.children()[child_index];
        let child = self.pager.read_node(child_id)?;

        let mut left_entries = child.entries().to_vec();
        let right_entries = left_entries.split_off(MIN_DEGREE);
        let median = left_entries
            .pop()
            .expect("a full node always contains a median entry");

        let mut left_children = child.children().to_vec();
        let right_children = if child.kind() == NodeKind::Internal {
            left_children.split_off(MIN_DEGREE)
        } else {
            vec![]
        };
        let right_id = self.pager.allocate_page()?;
        let left = Node::new(child.kind(), Some(parent_id), left_entries, left_children)?;
        let right = Node::new(child.kind(), Some(parent_id), right_entries, right_children)?;

        if right.kind() == NodeKind::Internal {
            self.reparent_children(&right, right_id)?;
        }

        let mut parent_entries = parent.entries().to_vec();
        parent_entries.insert(child_index, median);
        let mut parent_children = parent.children().to_vec();
        parent_children.insert(child_index + 1, right_id);
        let updated_parent = Node::new(
            NodeKind::Internal,
            parent.parent(),
            parent_entries,
            parent_children,
        )?;

        self.pager.write_node(child_id, &left)?;
        self.pager.write_node(right_id, &right)?;
        self.pager.write_node(parent_id, &updated_parent)?;
        Ok(updated_parent)
    }

    fn reparent_children(&mut self, node: &Node, new_parent: PageId) -> Result<()> {
        for child_id in node.children() {
            let child = self.pager.read_node(*child_id)?;
            let updated = Self::copy_node(&child, Some(new_parent), None, None)?;
            self.pager.write_node(*child_id, &updated)?;
        }
        Ok(())
    }

    fn copy_node(
        node: &Node,
        parent: Option<PageId>,
        replacement: Option<(usize, Entry)>,
        children: Option<Vec<PageId>>,
    ) -> Result<Node> {
        let mut entries = node.entries().to_vec();
        if let Some((index, entry)) = replacement {
            entries[index] = entry;
        }
        Node::new(
            node.kind(),
            parent,
            entries,
            children.unwrap_or_else(|| node.children().to_vec()),
        )
    }
}
