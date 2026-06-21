use std::path::Path;

use crate::format::{MAX_KEYS, MIN_DEGREE};
use crate::{Entry, Node, NodeKind, PageId, Pager, Result};

/// When committed mutations are synchronized to stable storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Durability {
    /// Synchronize the WAL before checkpointing every mutation.
    Immediate,
    /// Defer synchronization until [`Engine::close`] for bulk and test workloads.
    Deferred,
}

/// A single-process handle to a disk-backed B-tree database.
///
/// The engine supports point lookup, insertion, deletion, inclusive range
/// scans, and clean close/reopen persistence.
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
        Self::open_with_durability(path, Durability::Immediate)
    }

    /// Opens a database with an explicit synchronization policy.
    ///
    /// Deferred durability preserves logical transaction boundaries but only
    /// guarantees persistence after a successful [`Engine::close`].
    ///
    /// # Errors
    ///
    /// Returns the same I/O and format errors as [`Engine::open`].
    pub fn open_with_durability(path: impl AsRef<Path>, durability: Durability) -> Result<Self> {
        Ok(Self {
            pager: Pager::open_with_durability(path, durability == Durability::Immediate)?,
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
        self.pager.begin_transaction()?;
        match self.put_entry(entry) {
            Ok(()) => self.pager.commit_transaction(),
            Err(error) => {
                self.pager.rollback_transaction();
                Err(error)
            }
        }
    }

    fn put_entry(&mut self, entry: Entry) -> Result<()> {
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

    /// Deletes the record associated with `key`.
    ///
    /// Returns `true` when a record was removed and `false` when the key was
    /// absent. Before descending through a minimally occupied node, deletion
    /// borrows from a sibling or merges nodes so every visited child has enough
    /// records to complete the operation. An empty root is contracted and its
    /// page is returned to the persistent free list.
    ///
    /// # Errors
    ///
    /// Returns an I/O, corruption, or structural error if the tree cannot be
    /// read or rebalanced.
    pub fn delete(&mut self, key: i64) -> Result<bool> {
        if self.pager.root().is_none() {
            return Ok(false);
        }
        self.pager.begin_transaction()?;
        match self.delete_key(key) {
            Ok(removed) => {
                self.pager.commit_transaction()?;
                Ok(removed)
            }
            Err(error) => {
                self.pager.rollback_transaction();
                Err(error)
            }
        }
    }

    fn delete_key(&mut self, key: i64) -> Result<bool> {
        let Some(root_id) = self.pager.root() else {
            return Ok(false);
        };

        let removed = self.delete_from_node(root_id, key)?;
        let root = self.pager.read_node(root_id)?;
        if root.entries().is_empty() {
            if root.kind() == NodeKind::Leaf {
                self.pager.set_root(None)?;
            } else {
                let new_root_id = root.children()[0];
                let new_root = self.pager.read_node(new_root_id)?;
                let new_root = Self::copy_node(&new_root, None, None, None)?;
                self.pager.write_node(new_root_id, &new_root)?;
                self.pager.set_root(Some(new_root_id))?;
            }
            self.pager.release_page(root_id)?;
        }
        Ok(removed)
    }

    /// Flushes database metadata and all prior page writes.
    ///
    /// Dropping an engine also attempts a best-effort flush, but callers should
    /// use this method when they need I/O failures to be reported.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when data cannot be written or synchronized.
    pub fn close(self) -> Result<()> {
        self.pager.close()
    }

    fn insert_non_full(&mut self, page_id: PageId, entry: Entry) -> Result<()> {
        let node = self.pager.read_node(page_id)?;
        self.insert_from_node(page_id, node, entry)
    }

    fn delete_from_node(&mut self, page_id: PageId, key: i64) -> Result<bool> {
        let node = self.pager.read_node(page_id)?;
        match node.entries().binary_search_by_key(&key, Entry::key) {
            Ok(index) if node.kind() == NodeKind::Leaf => {
                let mut entries = node.entries().to_vec();
                entries.remove(index);
                let updated = Node::new(NodeKind::Leaf, node.parent(), entries, vec![])?;
                self.pager.write_node(page_id, &updated)?;
                Ok(true)
            }
            Ok(index) => self.delete_internal_entry(page_id, &node, index),
            Err(_) if node.kind() == NodeKind::Leaf => Ok(false),
            Err(index) => {
                let child_id = self.prepare_child_for_delete(page_id, &node, index)?;
                self.delete_from_node(child_id, key)
            }
        }
    }

    fn delete_internal_entry(
        &mut self,
        page_id: PageId,
        node: &Node,
        index: usize,
    ) -> Result<bool> {
        let left_id = node.children()[index];
        let right_id = node.children()[index + 1];
        let left = self.pager.read_node(left_id)?;
        if left.entries().len() >= MIN_DEGREE {
            let predecessor = self.extreme_entry(left_id, false)?;
            let updated = Self::copy_node(
                node,
                node.parent(),
                Some((index, predecessor.clone())),
                None,
            )?;
            self.pager.write_node(page_id, &updated)?;
            return self.delete_from_node(left_id, predecessor.key());
        }

        let right = self.pager.read_node(right_id)?;
        if right.entries().len() >= MIN_DEGREE {
            let successor = self.extreme_entry(right_id, true)?;
            let updated =
                Self::copy_node(node, node.parent(), Some((index, successor.clone())), None)?;
            self.pager.write_node(page_id, &updated)?;
            return self.delete_from_node(right_id, successor.key());
        }

        let key = node.entries()[index].key();
        let merged_id = self.merge_children(page_id, node, index)?;
        self.delete_from_node(merged_id, key)
    }

    fn extreme_entry(&mut self, mut page_id: PageId, minimum: bool) -> Result<Entry> {
        loop {
            let node = self.pager.read_node(page_id)?;
            if node.kind() == NodeKind::Leaf {
                let entry = if minimum {
                    node.entries().first()
                } else {
                    node.entries().last()
                };
                return entry.cloned().ok_or_else(|| {
                    crate::Error::InvalidNode("non-root leaf is empty during deletion".into())
                });
            }
            page_id = if minimum {
                node.children()[0]
            } else {
                *node.children().last().expect("internal node has a child")
            };
        }
    }

    fn prepare_child_for_delete(
        &mut self,
        parent_id: PageId,
        parent: &Node,
        child_index: usize,
    ) -> Result<PageId> {
        let child_id = parent.children()[child_index];
        let child = self.pager.read_node(child_id)?;
        if child.entries().len() >= MIN_DEGREE {
            return Ok(child_id);
        }

        if child_index > 0 {
            let left = self.pager.read_node(parent.children()[child_index - 1])?;
            if left.entries().len() >= MIN_DEGREE {
                self.borrow_from_left(parent_id, parent, child_index)?;
                return Ok(child_id);
            }
        }
        if child_index + 1 < parent.children().len() {
            let right = self.pager.read_node(parent.children()[child_index + 1])?;
            if right.entries().len() >= MIN_DEGREE {
                self.borrow_from_right(parent_id, parent, child_index)?;
                return Ok(child_id);
            }
        }

        if child_index + 1 < parent.children().len() {
            self.merge_children(parent_id, parent, child_index)
        } else {
            self.merge_children(parent_id, parent, child_index - 1)
        }
    }

    fn borrow_from_left(
        &mut self,
        parent_id: PageId,
        parent: &Node,
        child_index: usize,
    ) -> Result<()> {
        let left_id = parent.children()[child_index - 1];
        let child_id = parent.children()[child_index];
        let left = self.pager.read_node(left_id)?;
        let child = self.pager.read_node(child_id)?;

        let mut left_entries = left.entries().to_vec();
        let borrowed = left_entries.pop().expect("lending sibling is nonempty");
        let mut child_entries = child.entries().to_vec();
        child_entries.insert(0, parent.entries()[child_index - 1].clone());
        let mut parent_entries = parent.entries().to_vec();
        parent_entries[child_index - 1] = borrowed;

        let mut left_children = left.children().to_vec();
        let mut child_children = child.children().to_vec();
        if child.kind() == NodeKind::Internal {
            let moved_child = left_children.pop().expect("internal sibling has a child");
            child_children.insert(0, moved_child);
        }

        let left = Node::new(left.kind(), left.parent(), left_entries, left_children)?;
        let child = Node::new(child.kind(), child.parent(), child_entries, child_children)?;
        let parent = Node::new(
            NodeKind::Internal,
            parent.parent(),
            parent_entries,
            parent.children().to_vec(),
        )?;
        if child.kind() == NodeKind::Internal {
            let moved_id = child.children()[0];
            self.reparent_child(moved_id, child_id)?;
        }
        self.pager.write_node(left_id, &left)?;
        self.pager.write_node(child_id, &child)?;
        self.pager.write_node(parent_id, &parent)
    }

    fn borrow_from_right(
        &mut self,
        parent_id: PageId,
        parent: &Node,
        child_index: usize,
    ) -> Result<()> {
        let child_id = parent.children()[child_index];
        let right_id = parent.children()[child_index + 1];
        let child = self.pager.read_node(child_id)?;
        let right = self.pager.read_node(right_id)?;

        let mut right_entries = right.entries().to_vec();
        let borrowed = right_entries.remove(0);
        let mut child_entries = child.entries().to_vec();
        child_entries.push(parent.entries()[child_index].clone());
        let mut parent_entries = parent.entries().to_vec();
        parent_entries[child_index] = borrowed;

        let mut child_children = child.children().to_vec();
        let mut right_children = right.children().to_vec();
        if child.kind() == NodeKind::Internal {
            let moved_child = right_children.remove(0);
            child_children.push(moved_child);
        }

        let child = Node::new(child.kind(), child.parent(), child_entries, child_children)?;
        let right = Node::new(right.kind(), right.parent(), right_entries, right_children)?;
        let parent = Node::new(
            NodeKind::Internal,
            parent.parent(),
            parent_entries,
            parent.children().to_vec(),
        )?;
        if child.kind() == NodeKind::Internal {
            let moved_id = *child.children().last().expect("internal node has a child");
            self.reparent_child(moved_id, child_id)?;
        }
        self.pager.write_node(child_id, &child)?;
        self.pager.write_node(right_id, &right)?;
        self.pager.write_node(parent_id, &parent)
    }

    fn merge_children(
        &mut self,
        parent_id: PageId,
        parent: &Node,
        left_index: usize,
    ) -> Result<PageId> {
        let left_id = parent.children()[left_index];
        let right_id = parent.children()[left_index + 1];
        let left = self.pager.read_node(left_id)?;
        let right = self.pager.read_node(right_id)?;

        let mut entries = left.entries().to_vec();
        entries.push(parent.entries()[left_index].clone());
        entries.extend_from_slice(right.entries());
        let mut children = left.children().to_vec();
        children.extend_from_slice(right.children());
        let merged = Node::new(left.kind(), left.parent(), entries, children)?;

        let mut parent_entries = parent.entries().to_vec();
        parent_entries.remove(left_index);
        let mut parent_children = parent.children().to_vec();
        parent_children.remove(left_index + 1);
        let updated_parent = Node::new(
            NodeKind::Internal,
            parent.parent(),
            parent_entries,
            parent_children,
        )?;

        if merged.kind() == NodeKind::Internal {
            self.reparent_children(&merged, left_id)?;
        }
        self.pager.write_node(left_id, &merged)?;
        self.pager.write_node(parent_id, &updated_parent)?;
        self.pager.release_page(right_id)?;
        Ok(left_id)
    }

    fn reparent_child(&mut self, child_id: PageId, new_parent: PageId) -> Result<()> {
        let child = self.pager.read_node(child_id)?;
        let updated = Self::copy_node(&child, Some(new_parent), None, None)?;
        self.pager.write_node(child_id, &updated)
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
