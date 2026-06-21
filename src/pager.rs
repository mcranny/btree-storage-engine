use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::format::{
    FREE_MAGIC, MetaPage, PAGE_SIZE, PageId, decode_optional_page, encode_optional_page, get_u64,
    put_u64,
};
use crate::{Error, Node, Result};

/// Owns the database file and performs checked fixed-size page I/O.
///
/// The v1 pager is deliberately write-through: node writes reach the operating
/// system immediately, while [`Pager::flush`] also persists metadata and calls
/// `sync_all`. A bounded cache is reserved for v2.
#[derive(Debug)]
pub struct Pager {
    file: File,
    metadata: MetaPage,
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
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let length = file.metadata()?.len();
        if length == 0 {
            let metadata = MetaPage::empty();
            file.write_all(&metadata.encode())?;
            file.sync_all()?;
            return Ok(Self { file, metadata });
        }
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
        Ok(Self { file, metadata })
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
    /// Returns an I/O error if the file cannot be read or extended, or a format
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
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(&[0_u8; PAGE_SIZE])?;
        self.metadata.page_count += 1;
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
    /// released, or an I/O error when the free-page marker cannot be written.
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

    /// Validates and writes one B-tree node page.
    ///
    /// # Errors
    ///
    /// Returns an invalid-node, invalid-page, or I/O error.
    pub fn write_node(&mut self, page_id: PageId, node: &Node) -> Result<()> {
        self.write_raw(page_id, &node.encode()?)
    }

    /// Persists metadata and all prior writes to stable storage.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when metadata cannot be written or synchronized.
    pub fn flush(&mut self) -> Result<()> {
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
        let mut page = [0_u8; PAGE_SIZE];
        self.file
            .seek(SeekFrom::Start(page_id.get() * PAGE_SIZE as u64))?;
        self.file.read_exact(&mut page)?;
        Ok(page)
    }

    fn write_raw(&mut self, page_id: PageId, page: &[u8; PAGE_SIZE]) -> Result<()> {
        self.validate_data_page(page_id)?;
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
