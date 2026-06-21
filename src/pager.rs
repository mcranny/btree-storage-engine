use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::format::{
    FREE_MAGIC, MetaPage, PAGE_SIZE, PageId, decode_optional_page, encode_optional_page, get_u64,
    put_u64,
};
use crate::{Error, Node, Result};

const DEFAULT_BUFFER_POOL_CAPACITY: usize = 64;
const WAL_MAGIC: [u8; 8] = *b"BTWAL001";
const WAL_COMMIT_MAGIC: [u8; 8] = *b"COMMIT01";
const WAL_HEADER_SIZE: usize = 16;
const WAL_RECORD_SIZE: usize = 8 + PAGE_SIZE;
const WAL_TRAILER_SIZE: usize = 4 + WAL_COMMIT_MAGIC.len();

#[derive(Debug)]
struct CacheFrame {
    page: [u8; PAGE_SIZE],
    dirty: bool,
    last_used: u64,
}

#[derive(Debug)]
struct Transaction {
    metadata_before: MetaPage,
}

fn wal_path(path: &Path) -> PathBuf {
    let mut path = path.as_os_str().to_os_string();
    path.push(".wal");
    PathBuf::from(path)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Owns the database file and performs checked fixed-size page I/O.
///
/// The pager keeps a bounded least-recently-used cache of raw pages. Reads are
/// served from cached frames when possible, writes mark frames dirty, and
/// eviction or [`Pager::flush`] writes dirty pages back to the database file.
#[derive(Debug)]
pub struct Pager {
    file: File,
    wal: File,
    wal_path: PathBuf,
    metadata: MetaPage,
    cache: HashMap<PageId, CacheFrame>,
    cache_capacity: usize,
    access_clock: u64,
    transaction: Option<Transaction>,
    sync_on_commit: bool,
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
        Self::open_with_options(path, DEFAULT_BUFFER_POOL_CAPACITY, true)
    }

    pub(crate) fn open_with_durability(
        path: impl AsRef<Path>,
        sync_on_commit: bool,
    ) -> Result<Self> {
        Self::open_with_options(path, DEFAULT_BUFFER_POOL_CAPACITY, sync_on_commit)
    }

    fn open_with_options(
        path: impl AsRef<Path>,
        cache_capacity: usize,
        sync_on_commit: bool,
    ) -> Result<Self> {
        let path = path.as_ref();
        let wal_path = wal_path(path);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let mut wal = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&wal_path)?;
        Self::recover_wal(&mut file, &mut wal)?;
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
            wal,
            wal_path,
            metadata,
            cache: HashMap::new(),
            cache_capacity: cache_capacity.max(1),
            access_clock: 0,
            transaction: None,
            sync_on_commit,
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

    pub(crate) fn begin_transaction(&mut self) -> Result<()> {
        if self.transaction.is_some() {
            return Err(Error::InvalidNode(
                "nested pager transactions are not supported".into(),
            ));
        }
        if self.cache.values().any(|frame| frame.dirty) {
            self.flush()?;
        }
        self.transaction = Some(Transaction {
            metadata_before: self.metadata,
        });
        Ok(())
    }

    pub(crate) fn commit_transaction(&mut self) -> Result<()> {
        if self.transaction.is_none() {
            return Err(Error::InvalidNode(
                "cannot commit without an active transaction".into(),
            ));
        }
        self.write_wal(self.sync_on_commit)?;
        self.transaction = None;
        self.checkpoint(self.sync_on_commit)?;
        Self::clear_wal(&mut self.wal, self.sync_on_commit)
    }

    pub(crate) fn rollback_transaction(&mut self) {
        if let Some(transaction) = self.transaction.take() {
            self.metadata = transaction.metadata_before;
            self.cache.clear();
        }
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
        if self.transaction.is_some() {
            return Err(Error::InvalidNode(
                "cannot flush an uncommitted transaction".into(),
            ));
        }
        self.checkpoint(true)
    }

    /// Flushes the database and removes its empty WAL sidecar.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when synchronization or sidecar cleanup fails.
    pub fn close(mut self) -> Result<()> {
        self.flush()?;
        Self::clear_wal(&mut self.wal, true)?;
        let wal_path = self.wal_path.clone();
        drop(self);
        std::fs::remove_file(wal_path)?;
        Ok(())
    }

    fn checkpoint(&mut self, synchronize: bool) -> Result<()> {
        self.flush_dirty_pages()?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&self.metadata.encode())?;
        self.file
            .set_len(self.metadata.page_count * PAGE_SIZE as u64)?;
        if synchronize {
            self.file.sync_all()?;
        }
        Ok(())
    }

    fn write_wal(&mut self, synchronize: bool) -> Result<()> {
        let mut dirty_pages = self
            .cache
            .iter()
            .filter(|(_, frame)| frame.dirty)
            .map(|(&page_id, frame)| (page_id.get(), frame.page))
            .collect::<Vec<_>>();
        dirty_pages.sort_unstable_by_key(|(page_id, _)| *page_id);

        let record_count = dirty_pages.len() + 1;
        let mut bytes =
            Vec::with_capacity(WAL_HEADER_SIZE + record_count * WAL_RECORD_SIZE + WAL_TRAILER_SIZE);
        bytes.extend_from_slice(&WAL_MAGIC);
        bytes.extend_from_slice(&u32::try_from(record_count).unwrap().to_le_bytes());
        bytes.extend_from_slice(&[0_u8; 4]);
        bytes.extend_from_slice(&0_u64.to_le_bytes());
        bytes.extend_from_slice(&self.metadata.encode());
        for (page_id, page) in dirty_pages {
            bytes.extend_from_slice(&page_id.to_le_bytes());
            bytes.extend_from_slice(&page);
        }
        let checksum = crc32(&bytes);
        bytes.extend_from_slice(&checksum.to_le_bytes());
        bytes.extend_from_slice(&WAL_COMMIT_MAGIC);

        self.wal.set_len(0)?;
        self.wal.seek(SeekFrom::Start(0))?;
        self.wal.write_all(&bytes)?;
        if synchronize {
            self.wal.sync_all()?;
        }
        Ok(())
    }

    fn recover_wal(file: &mut File, wal: &mut File) -> Result<()> {
        let length = usize::try_from(wal.metadata()?.len())
            .map_err(|_| Error::Corrupt("write-ahead log is too large for this platform".into()))?;
        if length == 0 {
            return Ok(());
        }
        if length < WAL_HEADER_SIZE + WAL_RECORD_SIZE + WAL_TRAILER_SIZE {
            return Self::clear_wal(wal, true);
        }

        wal.seek(SeekFrom::Start(0))?;
        let mut bytes = vec![0_u8; length];
        wal.read_exact(&mut bytes)?;
        if bytes[0..8] != WAL_MAGIC {
            return Err(Error::Corrupt("invalid write-ahead log magic".into()));
        }
        let record_count = usize::try_from(u32::from_le_bytes(
            bytes[8..12].try_into().expect("fixed-width WAL field"),
        ))
        .expect("u32 fits in usize");
        let expected_length =
            WAL_HEADER_SIZE
                .checked_add(record_count.checked_mul(WAL_RECORD_SIZE).ok_or_else(|| {
                    Error::Corrupt("write-ahead log record count overflows".into())
                })?)
                .and_then(|length| length.checked_add(WAL_TRAILER_SIZE))
                .ok_or_else(|| Error::Corrupt("write-ahead log length overflows".into()))?;
        if record_count == 0 || length != expected_length {
            return Self::clear_wal(wal, true);
        }

        let checksum_offset = length - WAL_TRAILER_SIZE;
        if bytes[length - WAL_COMMIT_MAGIC.len()..] != WAL_COMMIT_MAGIC {
            return Self::clear_wal(wal, true);
        }
        let stored_checksum = u32::from_le_bytes(
            bytes[checksum_offset..checksum_offset + 4]
                .try_into()
                .expect("fixed-width WAL checksum"),
        );
        if crc32(&bytes[..checksum_offset]) != stored_checksum {
            return Err(Error::Corrupt("write-ahead log checksum mismatch".into()));
        }

        let mut records = Vec::with_capacity(record_count);
        let mut seen = HashSet::with_capacity(record_count);
        for index in 0..record_count {
            let offset = WAL_HEADER_SIZE + index * WAL_RECORD_SIZE;
            let page_id = u64::from_le_bytes(
                bytes[offset..offset + 8]
                    .try_into()
                    .expect("fixed-width WAL page id"),
            );
            if !seen.insert(page_id) {
                return Err(Error::Corrupt(format!(
                    "write-ahead log repeats page {page_id}"
                )));
            }
            let page = bytes[offset + 8..offset + WAL_RECORD_SIZE]
                .try_into()
                .expect("fixed-width WAL page image");
            records.push((page_id, page));
        }
        if records[0].0 != 0 {
            return Err(Error::Corrupt(
                "write-ahead log lacks metadata page image".into(),
            ));
        }
        let metadata = MetaPage::decode(&records[0].1)?;
        if records
            .iter()
            .any(|(page_id, _)| *page_id >= metadata.page_count)
        {
            return Err(Error::Corrupt(
                "write-ahead log references a page beyond its metadata page count".into(),
            ));
        }

        for (page_id, page) in records {
            file.seek(SeekFrom::Start(page_id * PAGE_SIZE as u64))?;
            file.write_all(&page)?;
        }
        file.set_len(metadata.page_count * PAGE_SIZE as u64)?;
        file.sync_all()?;
        Self::clear_wal(wal, true)
    }

    fn clear_wal(wal: &mut File, synchronize: bool) -> Result<()> {
        wal.set_len(0)?;
        wal.seek(SeekFrom::Start(0))?;
        if synchronize {
            wal.sync_all()?;
        }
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
            .filter(|(_, frame)| self.transaction.is_none() || !frame.dirty)
            .min_by_key(|(_, frame)| frame.last_used)
            .map(|(&page_id, _)| page_id)
            .ok_or(Error::TransactionTooLarge {
                pages: self.cache.len() + 1,
                maximum: self.cache_capacity,
            })?;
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
        self.rollback_transaction();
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

    fn remove_database(path: &Path) {
        fs::remove_file(path).unwrap();
        fs::remove_file(wal_path(path)).unwrap();
    }

    #[test]
    fn crc32_matches_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn dirty_pages_survive_flush_and_reopen() {
        let path = test_path("flush");
        let mut pager = Pager::open_with_options(&path, 2, true).unwrap();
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
        remove_database(&path);
    }

    #[test]
    fn lru_eviction_writes_dirty_victim() {
        let path = test_path("eviction");
        let mut pager = Pager::open_with_options(&path, 1, true).unwrap();
        let first = pager.allocate_page().unwrap();
        pager.write_node(first, &leaf(1)).unwrap();
        let second = pager.allocate_page().unwrap();
        pager.write_node(second, &leaf(2)).unwrap();
        assert_eq!(pager.cache.len(), 1);
        assert!(pager.cache.contains_key(&second));
        assert_eq!(pager.read_node(first).unwrap(), leaf(1));
        assert!(pager.cache.contains_key(&first));
        drop(pager);
        remove_database(&path);
    }

    #[test]
    fn committed_wal_recovers_an_uncheckpointed_transaction() {
        let path = test_path("wal-recovery");
        let mut pager = Pager::open(&path).unwrap();
        pager.begin_transaction().unwrap();
        let page_id = pager.allocate_page().unwrap();
        pager.write_node(page_id, &leaf(42)).unwrap();
        pager.set_root(Some(page_id)).unwrap();
        pager.write_wal(true).unwrap();
        std::mem::forget(pager);

        let mut recovered = Pager::open(&path).unwrap();
        assert_eq!(recovered.root(), Some(page_id));
        assert_eq!(recovered.read_node(page_id).unwrap(), leaf(42));
        assert_eq!(fs::metadata(wal_path(&path)).unwrap().len(), 0);
        drop(recovered);
        remove_database(&path);
    }

    #[test]
    fn incomplete_wal_is_discarded_without_changing_database() {
        let path = test_path("wal-incomplete");
        let mut pager = Pager::open(&path).unwrap();
        let page_id = pager.allocate_page().unwrap();
        pager.write_node(page_id, &leaf(9)).unwrap();
        pager.set_root(Some(page_id)).unwrap();
        pager.flush().unwrap();
        drop(pager);

        let wal_file = wal_path(&path);
        fs::write(&wal_file, b"BTWAL001incomplete").unwrap();
        let mut reopened = Pager::open(&path).unwrap();
        assert_eq!(reopened.read_node(page_id).unwrap(), leaf(9));
        assert_eq!(fs::metadata(&wal_file).unwrap().len(), 0);
        drop(reopened);
        remove_database(&path);
    }

    #[test]
    fn committed_wal_with_bad_checksum_is_rejected() {
        let path = test_path("wal-checksum");
        let mut pager = Pager::open(&path).unwrap();
        pager.begin_transaction().unwrap();
        let page_id = pager.allocate_page().unwrap();
        pager.write_node(page_id, &leaf(3)).unwrap();
        pager.set_root(Some(page_id)).unwrap();
        pager.write_wal(true).unwrap();
        std::mem::forget(pager);

        let wal_file = wal_path(&path);
        let mut bytes = fs::read(&wal_file).unwrap();
        bytes[WAL_HEADER_SIZE + 8] ^= 1;
        fs::write(&wal_file, bytes).unwrap();
        assert!(matches!(Pager::open(&path), Err(Error::Corrupt(_))));
        fs::remove_file(path).unwrap();
        fs::remove_file(wal_file).unwrap();
    }
}
