use crate::{Error, Result};

/// Size in bytes of every page in a database file.
pub const PAGE_SIZE: usize = 4096;
/// Largest value accepted by the v1 fixed-slot file format.
pub const MAX_VALUE_SIZE: usize = 256;
/// Maximum number of records held by a v1 B-tree node.
pub const MAX_KEYS: usize = 13;
/// Minimum B-tree degree implied by [`MAX_KEYS`].
pub const MIN_DEGREE: usize = 7;

pub(crate) const FORMAT_VERSION: u16 = 1;
pub(crate) const META_MAGIC: [u8; 8] = *b"BTREEDB\0";
pub(crate) const NODE_MAGIC: [u8; 4] = *b"NODE";
pub(crate) const FREE_MAGIC: [u8; 4] = *b"FREE";
pub(crate) const NONE_PAGE_ID: u64 = u64::MAX;

/// Stable identifier for a page within a database file.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PageId(u64);

impl PageId {
    /// Creates a page identifier from its on-disk integer representation.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the integer stored in page references on disk.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MetaPage {
    pub root: Option<PageId>,
    pub page_count: u64,
    pub free_list_head: Option<PageId>,
}

impl MetaPage {
    pub const fn empty() -> Self {
        Self {
            root: None,
            page_count: 1,
            free_list_head: None,
        }
    }

    pub fn encode(self) -> [u8; PAGE_SIZE] {
        let mut page = [0_u8; PAGE_SIZE];
        page[0..8].copy_from_slice(&META_MAGIC);
        put_u16(&mut page, 8, FORMAT_VERSION);
        put_u16(
            &mut page,
            10,
            u16::try_from(PAGE_SIZE).expect("page size fits in file-format field"),
        );
        put_u64(&mut page, 16, encode_optional_page(self.root));
        put_u64(&mut page, 24, self.page_count);
        put_u64(&mut page, 32, encode_optional_page(self.free_list_head));
        page
    }

    pub fn decode(page: &[u8; PAGE_SIZE]) -> Result<Self> {
        if page[0..8] != META_MAGIC {
            return Err(Error::Corrupt("invalid metadata magic".into()));
        }

        let version = get_u16(page, 8);
        if version != FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(version));
        }

        let page_size = usize::from(get_u16(page, 10));
        if page_size != PAGE_SIZE {
            return Err(Error::Corrupt(format!(
                "file declares {page_size}-byte pages; expected {PAGE_SIZE}"
            )));
        }

        let page_count = get_u64(page, 24);
        if page_count == 0 {
            return Err(Error::Corrupt("page count cannot be zero".into()));
        }

        let metadata = Self {
            root: decode_optional_page(get_u64(page, 16)),
            page_count,
            free_list_head: decode_optional_page(get_u64(page, 32)),
        };
        metadata.validate_references()?;
        Ok(metadata)
    }

    fn validate_references(self) -> Result<()> {
        for (name, page_id) in [("root", self.root), ("free-list head", self.free_list_head)] {
            if let Some(page_id) = page_id
                && (page_id.get() == 0 || page_id.get() >= self.page_count)
            {
                return Err(Error::Corrupt(format!(
                    "{name} page {} is outside page count {}",
                    page_id.get(),
                    self.page_count
                )));
            }
        }
        Ok(())
    }
}

pub(crate) const fn encode_optional_page(page_id: Option<PageId>) -> u64 {
    match page_id {
        Some(page_id) => page_id.get(),
        None => NONE_PAGE_ID,
    }
}

pub(crate) const fn decode_optional_page(value: u64) -> Option<PageId> {
    if value == NONE_PAGE_ID {
        None
    } else {
        Some(PageId::new(value))
    }
}

pub(crate) fn get_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(
        bytes[offset..offset + 2]
            .try_into()
            .expect("fixed-width slice"),
    )
}

pub(crate) fn get_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("fixed-width slice"),
    )
}

pub(crate) fn get_i64(bytes: &[u8], offset: usize) -> i64 {
    i64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("fixed-width slice"),
    )
}

pub(crate) fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn put_i64(bytes: &mut [u8], offset: usize, value: i64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_round_trips() {
        let expected = MetaPage {
            root: Some(PageId::new(4)),
            page_count: 8,
            free_list_head: Some(PageId::new(6)),
        };
        assert_eq!(MetaPage::decode(&expected.encode()).unwrap(), expected);
    }

    #[test]
    fn metadata_rejects_out_of_range_root() {
        let mut page = MetaPage::empty().encode();
        put_u64(&mut page, 16, 1);
        assert!(matches!(MetaPage::decode(&page), Err(Error::Corrupt(_))));
    }
}
