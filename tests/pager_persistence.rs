use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use btree_storage_engine::{Entry, Error, Node, NodeKind, PAGE_SIZE, Pager};

fn test_path(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "btree-storage-engine-{}-{name}-{nonce}.db",
        std::process::id()
    ))
}

#[test]
fn nodes_and_root_survive_reopen() {
    let path = test_path("reopen");
    let root_id;
    {
        let mut pager = Pager::open(&path).unwrap();
        root_id = pager.allocate_page().unwrap();
        let root = Node::new(
            NodeKind::Leaf,
            None,
            vec![Entry::new(42, b"persisted".to_vec()).unwrap()],
            vec![],
        )
        .unwrap();
        pager.write_node(root_id, &root).unwrap();
        pager.set_root(Some(root_id)).unwrap();
        pager.flush().unwrap();
    }

    let mut reopened = Pager::open(&path).unwrap();
    assert_eq!(reopened.root(), Some(root_id));
    let root = reopened.read_node(root_id).unwrap();
    assert_eq!(root.entries()[0].key(), 42);
    assert_eq!(root.entries()[0].value(), b"persisted");
    fs::remove_file(path).unwrap();
}

#[test]
fn released_pages_are_reused_after_reopen() {
    let path = test_path("free-list");
    let released;
    {
        let mut pager = Pager::open(&path).unwrap();
        released = pager.allocate_page().unwrap();
        let retained = pager.allocate_page().unwrap();
        pager.release_page(released).unwrap();
        pager.set_root(Some(retained)).unwrap();
        pager.flush().unwrap();
    }

    let mut reopened = Pager::open(&path).unwrap();
    assert_eq!(reopened.allocate_page().unwrap(), released);
    assert_eq!(reopened.page_count(), 3);
    fs::remove_file(path).unwrap();
}

#[test]
fn truncated_files_are_rejected() {
    let path = test_path("truncated");
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    file.write_all(&vec![0; PAGE_SIZE - 1]).unwrap();
    drop(file);

    assert!(matches!(Pager::open(&path), Err(Error::Corrupt(_))));
    fs::remove_file(path).unwrap();
}
