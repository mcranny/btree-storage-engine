use crate::format::{
    MAX_KEYS, MAX_VALUE_SIZE, NODE_MAGIC, PAGE_SIZE, PageId, decode_optional_page,
    encode_optional_page, get_i64, get_u16, get_u64, put_i64, put_u16, put_u64,
};
use crate::{Error, Result};

const HEADER_SIZE: usize = 32;
const CELL_SIZE: usize = 272;
const CHILDREN_OFFSET: usize = HEADER_SIZE + (MAX_KEYS * CELL_SIZE);

/// Whether a B-tree node stores child page references.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeKind {
    /// A terminal node containing records and no children.
    Leaf,
    /// A node containing records and exactly one more child than record.
    Internal,
}

impl NodeKind {
    const fn tag(self) -> u8 {
        match self {
            Self::Leaf => 1,
            Self::Internal => 2,
        }
    }

    fn from_tag(tag: u8) -> Result<Self> {
        match tag {
            1 => Ok(Self::Leaf),
            2 => Ok(Self::Internal),
            other => Err(Error::Corrupt(format!("unknown node type {other}"))),
        }
    }
}

/// One key/value record stored in a B-tree node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    key: i64,
    value: Vec<u8>,
}

impl Entry {
    /// Creates a record, rejecting values that cannot fit in a v1 page slot.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ValueTooLarge`] when the value exceeds 256 bytes.
    pub fn new(key: i64, value: impl Into<Vec<u8>>) -> Result<Self> {
        let value = value.into();
        if value.len() > MAX_VALUE_SIZE {
            return Err(Error::ValueTooLarge {
                actual: value.len(),
                maximum: MAX_VALUE_SIZE,
            });
        }
        Ok(Self { key, value })
    }

    /// Returns the signed 64-bit key.
    #[must_use]
    pub const fn key(&self) -> i64 {
        self.key
    }

    /// Returns the record value without copying it.
    #[must_use]
    pub fn value(&self) -> &[u8] {
        &self.value
    }
}

/// In-memory representation of one encoded B-tree page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Node {
    kind: NodeKind,
    parent: Option<PageId>,
    entries: Vec<Entry>,
    children: Vec<PageId>,
}

impl Node {
    /// Creates an empty node of the requested kind.
    #[must_use]
    pub const fn empty(kind: NodeKind) -> Self {
        Self {
            kind,
            parent: None,
            entries: Vec::new(),
            children: Vec::new(),
        }
    }

    /// Creates and validates a node from its logical fields.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidNode`] when entries are not strictly ordered,
    /// capacity is exceeded, or the child count does not match the node kind.
    pub fn new(
        kind: NodeKind,
        parent: Option<PageId>,
        entries: Vec<Entry>,
        children: Vec<PageId>,
    ) -> Result<Self> {
        let node = Self {
            kind,
            parent,
            entries,
            children,
        };
        node.validate()?;
        Ok(node)
    }

    /// Returns the node type.
    #[must_use]
    pub const fn kind(&self) -> NodeKind {
        self.kind
    }

    /// Returns the parent page, or `None` for a root node.
    #[must_use]
    pub const fn parent(&self) -> Option<PageId> {
        self.parent
    }

    /// Returns records in strictly increasing key order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Returns child page references. Leaves always return an empty slice.
    #[must_use]
    pub fn children(&self) -> &[PageId] {
        &self.children
    }

    pub(crate) fn encode(&self) -> Result<[u8; PAGE_SIZE]> {
        self.validate()?;
        let mut page = [0_u8; PAGE_SIZE];
        page[0..4].copy_from_slice(&NODE_MAGIC);
        page[4] = self.kind.tag();
        put_u16(
            &mut page,
            6,
            u16::try_from(self.entries.len()).expect("MAX_KEYS fits in u16"),
        );
        put_u64(&mut page, 8, encode_optional_page(self.parent));

        for (index, entry) in self.entries.iter().enumerate() {
            let offset = HEADER_SIZE + (index * CELL_SIZE);
            put_i64(&mut page, offset, entry.key);
            put_u16(
                &mut page,
                offset + 8,
                u16::try_from(entry.value.len()).expect("MAX_VALUE_SIZE fits in u16"),
            );
            page[offset + 16..offset + 16 + entry.value.len()].copy_from_slice(&entry.value);
        }

        for (index, child) in self.children.iter().enumerate() {
            put_u64(&mut page, CHILDREN_OFFSET + (index * 8), child.get());
        }
        Ok(page)
    }

    pub(crate) fn decode(page: &[u8; PAGE_SIZE]) -> Result<Self> {
        if page[0..4] != NODE_MAGIC {
            return Err(Error::Corrupt("invalid node magic".into()));
        }
        let kind = NodeKind::from_tag(page[4])?;
        let key_count = usize::from(get_u16(page, 6));
        if key_count > MAX_KEYS {
            return Err(Error::Corrupt(format!(
                "node has {key_count} keys; maximum is {MAX_KEYS}"
            )));
        }

        let mut entries = Vec::with_capacity(key_count);
        for index in 0..key_count {
            let offset = HEADER_SIZE + (index * CELL_SIZE);
            let value_len = usize::from(get_u16(page, offset + 8));
            if value_len > MAX_VALUE_SIZE {
                return Err(Error::Corrupt(format!(
                    "record value has invalid length {value_len}"
                )));
            }
            entries.push(Entry {
                key: get_i64(page, offset),
                value: page[offset + 16..offset + 16 + value_len].to_vec(),
            });
        }

        let child_count = if kind == NodeKind::Internal {
            key_count + 1
        } else {
            0
        };
        let children = (0..child_count)
            .map(|index| PageId::new(get_u64(page, CHILDREN_OFFSET + (index * 8))))
            .collect();
        let node = Self {
            kind,
            parent: decode_optional_page(get_u64(page, 8)),
            entries,
            children,
        };
        node.validate().map_err(|error| match error {
            Error::InvalidNode(message) => Error::Corrupt(message),
            other => other,
        })?;
        Ok(node)
    }

    fn validate(&self) -> Result<()> {
        if self.entries.len() > MAX_KEYS {
            return Err(Error::InvalidNode(format!(
                "{} entries exceeds maximum {MAX_KEYS}",
                self.entries.len()
            )));
        }
        if self
            .entries
            .windows(2)
            .any(|pair| pair[0].key >= pair[1].key)
        {
            return Err(Error::InvalidNode(
                "entries must have strictly increasing keys".into(),
            ));
        }
        let expected_children = match self.kind {
            NodeKind::Leaf => 0,
            NodeKind::Internal => self.entries.len() + 1,
        };
        if self.children.len() != expected_children {
            return Err(Error::InvalidNode(format!(
                "{:?} node with {} entries has {} children; expected {expected_children}",
                self.kind,
                self.entries.len(),
                self.children.len()
            )));
        }
        if self.children.iter().any(|child| child.get() == 0) {
            return Err(Error::InvalidNode(
                "metadata page cannot be a B-tree child".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_round_trips_binary_values() {
        let expected = Node::new(
            NodeKind::Leaf,
            Some(PageId::new(9)),
            vec![
                Entry::new(-4, vec![0, 1, 0, 255]).unwrap(),
                Entry::new(12, b"twelve".to_vec()).unwrap(),
            ],
            vec![],
        )
        .unwrap();
        assert_eq!(Node::decode(&expected.encode().unwrap()).unwrap(), expected);
    }

    #[test]
    fn internal_node_round_trips() {
        let expected = Node::new(
            NodeKind::Internal,
            None,
            vec![Entry::new(10, b"ten".to_vec()).unwrap()],
            vec![PageId::new(2), PageId::new(3)],
        )
        .unwrap();
        assert_eq!(Node::decode(&expected.encode().unwrap()).unwrap(), expected);
    }

    #[test]
    fn oversized_value_is_rejected() {
        assert!(matches!(
            Entry::new(1, vec![0; MAX_VALUE_SIZE + 1]),
            Err(Error::ValueTooLarge { .. })
        ));
    }

    #[test]
    fn unordered_entries_are_rejected() {
        let result = Node::new(
            NodeKind::Leaf,
            None,
            vec![
                Entry::new(2, vec![]).unwrap(),
                Entry::new(1, vec![]).unwrap(),
            ],
            vec![],
        );
        assert!(matches!(result, Err(Error::InvalidNode(_))));
    }
}
