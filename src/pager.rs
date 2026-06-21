use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::format::{
    FREE_MAGIC, MetaPage, PAGE_SIZE, PageId, decode_optional_page, encode_optional_page, get_u64,
    put_u64,
};
use crate::{Error, Node, Result};

const DEFAULT_BUFFER_POOL_CAPACITY: usize = 64;

#[derive(Debug)]
struct CacheFrame {
    page: [u8; PAGE_SIZE],
    dirty: bool,
    last_used: u64,
}

/// Owns the database file and performs checked fixed-size page I/O.
///
/// The pager keeps a bounded least-recently-used cache of raw pages. Reads are
/// served from cached frames when possible, writes mark frames dirty, and
/// eviction or [`Pager::flush`] writes dirty pages back to the database file.
#[derive(Debug)]
pub struct Pager {
    file: File,
    metadata: MetaPage,
    cache: HashMap<PageId, CacheFrame>,
    cache_capacity: usize,
    access_clock: u64,
}

impl Pager {
    /// Opens an existing database or creates a new empty database.
    ///
    /// Existing files must contain a complete number of 4096-byte pages and a
    /// supported metadata header. Empty existing files are initialized.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the file cannot be accessed, or a format error
    /// when an existing file has invalid metadata or incomplete pages.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_cache_capacity(path, DEFAULT_BUFFER_POOL_CAPACITY)
    }

    fn open_with_cache_capacity(path: impl AsRef<Path>, cache_capacity: usize) -> Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let length = file.metadata()?.len();
        let metadata = if length == 0 {
            let metadata = MetaPage::empty();
            file.write_all(&metadata.encode())?;
            file.sync_all()?;
            metadata
        } else {
            if length % PAGE_SIZE as u64 != 0 {
                return Err(Error::Corrupt(format!(
                    "file length {length} is not a multiple of page size {PAGE_SIZE}"
                )));
            }

            let mut page = [0_u8; PAGE_SIZE];
            file.seek(SeekFrom::Start(0))?;
            file.read_exact(&mut page)?;
            let metadata = MetaPage::decode(&page)?;
            let actual_pages = length / PAGE_SIZE as u64;
            if metadata.page_count != actual_pages {
                return Err(Error::Corrupt(format!(
                    "metadata records {} pages but file contains {actual_pages}",
                    metadata.page_count
                )));
            }
            metadata
        };

        Ok(Self {
            file,
            metadata,
            cache: HashMap::new(),
            cache_capacity: cache_capacity.max(1),
            access_clock: 0,
        })
    }

    /// Returns the root page ID, or `None` for a tree with no root yet.
    #[must_use]
    pub const fn root(&self) -> Option<PageId> {
        self.metadata.root
    }

    /// Changes the root reference stored in database metadata.
    ///
    /// The page must already exist and cannot be metadata page zero.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPageId`] when `root` is not an allocated page.
    pub fn set_root(&mut self, root: Option<PageId>) -> Result<()> {
        if let Some(root) = root {
            self.validate_data_page(root)?;
        }
        self.metadata.root = root;
        Ok(())
    }

    /// Returns the number of pages in the file, including metadata and free pages.
    #[must_use]
    pub const fn page_count(&self) -> u64 {
        self.metadata.page_count
    }

    /// Allocates a data page, preferring a page previously released to the free list.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if a dirty victim cannot be written, or a format
    /// error if the persisted free list is corrupt.
    pub fn allocate_page(&mut self) -> Result<PageId> {
        if let Some(page_id) = self.metadata.free_list_head {
            let page = self.read_raw(page_id)?;
            if page[0..4] != FREE_MAGIC {
                return Err(Error::Corrupt(format!(
                    "free-list page {} lacks free-page marker",
                    page_id.get()
                )));
            }
            self.metadata.free_list_head = decode_optional_page(get_u64(&page, 8));
            self.write_raw(page_id, &[0_u8; PAGE_SIZE])?;
            return Ok(page_id);
        }

        let page_id = PageId::new(self.metadata.page_count);
        self.metadata.page_count += 1;
        self.cache_page(page_id, &[0_u8; PAGE_SIZE], true)?;
        Ok(page_id)
    }

    /// Releases an unused data page for reuse by a later allocation.
    ///
    /// Releasing page zero, the current root, or a page already on the free list
    /// is rejected. The B-tree layer must remove all references before release.
    ///
    /// # Errors
    ///
    /// Returns an invalid-page or format error when the page cannot be safely
    /// released, or an I/O error when a dirty victim cannot be written.
    pub fn release_page(&mut self, page_id: PageId) -> Result<()> {
        self.validate_data_page(page_id)?;
        if self.metadata.root == Some(page_id) {
            return Err(Error::InvalidNode("cannot release the root page".into()));
        }
        let current = self.read_raw(page_id)?;
        if current[0..4] == FREE_MAGIC {
            return Err(Error::Corrupt(format!(
                "page {} is already free",
                page_id.get()
            )));
        }
        let mut free_page = [0_u8; PAGE_SIZE];
        free_page[0..4].copy_from_slice(&FREE_MAGIC);
        put_u64(
            &mut free_page,
            8,
            encode_optional_page(self.metadata.free_list_head),
        );
        self.write_raw(page_id, &free_page)?;
        self.metadata.free_list_head = Some(page_id);
        Ok(())
    }

    /// Reads and decodes one B-tree node page.
    ///
    /// # Errors
    ///
    /// Returns an invalid-page, I/O, or corrupt-node error.
    pub fn read_node(&mut self, page_id: PageId) -> Result<Node> {
        Node::decode(&self.read_raw(page_id)?)
    }

    /// Validates and caches one B-tree node page for write-back.
    ///
    /// # Errors
    ///
    /// Returns an invalid-node, invalid-page, or eviction I/O error.
    pub fn write_node(&mut self, page_id: PageId, node: &Node) -> Result<()> {
        self.write_raw(page_id, &node.encode()?)
    }

    /// Writes every dirty frame and metadata, then synchronizes the file.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when data cannot be written or synchronized.
    pub fn flush(&mut self) -> Result<()> {
        self.flush_dirty_pages()?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&self.metadata.encode())?;
        self.file.sync_all()?;
        Ok(())
    }

    fn validate_data_page(&self, page_id: PageId) -> Result<()> {
        if page_id.get() == 0 || page_id.get() >= self.metadata.page_count {
            return Err(Error::InvalidPageId(page_id.get()));
        }
        Ok(())
    }

    fn read_raw(&mut self, page_id: PageId) -> Result<[u8; PAGE_SIZE]> {
        self.validate_data_page(page_id)?;
        self.access_clock = self.access_clock.wrapping_add(1);
        if let Some(frame) = self.cache.get_mut(&page_id) {
            frame.last_used = self.access_clock;
            return Ok(frame.page);
        }

        let mut page = [0_u8; PAGE_SIZE];
        self.file
            .seek(SeekFrom::Start(page_id.get() * PAGE_SIZE as u64))?;
        self.file.read_exact(&mut page)?;
        self.cache_page(page_id, &page, false)?;
        Ok(page)
    }

    fn write_raw(&mut self, page_id: PageId, page: &[u8; PAGE_SIZE]) -> Result<()> {
        self.validate_data_page(page_id)?;
        self.cache_page(page_id, page, true)
    }

    fn cache_page(&mut self, page_id: PageId, page: &[u8; PAGE_SIZE], dirty: bool) -> Result<()> {
        self.access_clock = self.access_clock.wrapping_add(1);
        if let Some(frame) = self.cache.get_mut(&page_id) {
            frame.page = *page;
            frame.dirty |= dirty;
            frame.last_used = self.access_clock;
            return Ok(());
        }

        if self.cache.len() == self.cache_capacity {
            self.evict_lru()?;
        }
        self.cache.insert(
            page_id,
            CacheFrame {
                page: *page,
                dirty,
                last_used: self.access_clock,
            },
        );
        Ok(())
    }

    fn evict_lru(&mut self) -> Result<()> {
        let page_id = self
            .cache
            .iter()
            .min_by_key(|(_, frame)| frame.last_used)
            .map(|(&page_id, _)| page_id)
            .expect("a full cache contains a frame");
        let frame = self
            .cache
            .remove(&page_id)
            .expect("selected frame is present");
        if frame.dirty {
            self.write_disk(page_id, &frame.page)?;
        }
        Ok(())
    }

    fn flush_dirty_pages(&mut self) -> Result<()> {
        let dirty_pages = self
            .cache
            .iter()
            .filter(|(_, frame)| frame.dirty)
            .map(|(&page_id, frame)| (page_id, frame.page))
            .collect::<Vec<_>>();
        for (page_id, page) in dirty_pages {
            self.write_disk(page_id, &page)?;
            self.cache
                .get_mut(&page_id)
                .expect("dirty frame remains cached")
                .dirty = false;
        }
        Ok(())
    }

    fn write_disk(&mut self, page_id: PageId, page: &[u8; PAGE_SIZE]) -> Result<()> {
        self.file
            .seek(SeekFrom::Start(page_id.get() * PAGE_SIZE as u64))?;
        self.file.write_all(page)?;
        Ok(())
    }
}

impl Drop for Pager {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::{Entry, NodeKind};

    fn test_path(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "btree-pager-cache-{}-{name}-{nonce}.db",
            std::process::id()
        ))
    }

    fn leaf(key: i64) -> Node {
        Node::new(
            NodeKind::Leaf,
            None,
            vec![Entry::new(key, key.to_be_bytes().to_vec()).unwrap()],
            vec![],
        )
        .unwrap()
    }

    #[test]
    fn dirty_pages_survive_flush_and_reopen() {
        let path = test_path("flush");
        let mut pager = Pager::open_with_cache_capacity(&path, 2).unwrap();
        let page_id = pager.allocate_page().unwrap();
        pager.write_node(page_id, &leaf(7)).unwrap();
        assert!(pager.cache.get(&page_id).unwrap().dirty);
        pager.set_root(Some(page_id)).unwrap();
        pager.flush().unwrap();
        assert!(!pager.cache.get(&page_id).unwrap().dirty);
        drop(pager);

        let mut reopened = Pager::open(&path).unwrap();
        assert_eq!(reopened.read_node(page_id).unwrap(), leaf(7));
        drop(reopened);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn lru_eviction_writes_dirty_victim() {
        let path = test_path("eviction");
        let mut pager = Pager::open_with_cache_capacity(&path, 1).unwrap();
        let first = pager.allocate_page().unwrap();
        pager.write_node(first, &leaf(1)).unwrap();
        let second = pager.allocate_page().unwrap();
        pager.write_node(second, &leaf(2)).unwrap();
        assert_eq!(pager.cache.len(), 1);
        assert!(pager.cache.contains_key(&second));
        assert_eq!(pager.read_node(first).unwrap(), leaf(1));
        assert!(pager.cache.contains_key(&first));
        drop(pager);
        fs::remove_file(path).unwrap();
    }
}
