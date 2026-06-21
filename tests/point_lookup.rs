use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use btree_storage_engine::{Engine, Entry, Node, NodeKind, PageId, Pager};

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

fn entry(key: i64, value: &str) -> Entry {
    Entry::new(key, value.as_bytes().to_vec()).unwrap()
}

#[test]
fn empty_tree_returns_none_and_closes_cleanly() {
    let path = test_path("empty-lookup");
    let mut engine = Engine::open(&path).unwrap();
    assert_eq!(engine.get(10).unwrap(), None);
    engine.close().unwrap();

    let mut reopened = Engine::open(&path).unwrap();
    assert_eq!(reopened.get(i64::MIN).unwrap(), None);
    reopened.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn lookup_finds_internal_and_leaf_records() {
    let path = test_path("multi-level-lookup");
    {
        let mut pager = Pager::open(&path).unwrap();
        let left_id = pager.allocate_page().unwrap();
        let right_id = pager.allocate_page().unwrap();
        let root_id = pager.allocate_page().unwrap();

        let left = Node::new(
            NodeKind::Leaf,
            Some(root_id),
            vec![entry(-20, "negative"), entry(5, "five")],
            vec![],
        )
        .unwrap();
        let right = Node::new(
            NodeKind::Leaf,
            Some(root_id),
            vec![entry(30, "thirty"), entry(99, "ninety-nine")],
            vec![],
        )
        .unwrap();
        let root = Node::new(
            NodeKind::Internal,
            None,
            vec![entry(20, "twenty")],
            vec![left_id, right_id],
        )
        .unwrap();

        pager.write_node(left_id, &left).unwrap();
        pager.write_node(right_id, &right).unwrap();
        pager.write_node(root_id, &root).unwrap();
        pager.set_root(Some(root_id)).unwrap();
        pager.flush().unwrap();
    }

    let mut engine = Engine::open(&path).unwrap();
    assert_eq!(
        engine.get(-20).unwrap().as_deref(),
        Some(b"negative".as_slice())
    );
    assert_eq!(
        engine.get(20).unwrap().as_deref(),
        Some(b"twenty".as_slice())
    );
    assert_eq!(
        engine.get(99).unwrap().as_deref(),
        Some(b"ninety-nine".as_slice())
    );
    for missing in [i64::MIN, -19, 6, 21, 100, i64::MAX] {
        assert_eq!(engine.get(missing).unwrap(), None);
    }
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn lookup_reports_invalid_child_reference() {
    let path = test_path("invalid-child");
    {
        let mut pager = Pager::open(&path).unwrap();
        let root_id = pager.allocate_page().unwrap();
        let root = Node::new(
            NodeKind::Internal,
            None,
            vec![entry(10, "ten")],
            vec![PageId::new(99), PageId::new(100)],
        )
        .unwrap();
        pager.write_node(root_id, &root).unwrap();
        pager.set_root(Some(root_id)).unwrap();
        pager.flush().unwrap();
    }

    let mut engine = Engine::open(&path).unwrap();
    assert!(engine.get(5).is_err());
    drop(engine);
    fs::remove_file(path).unwrap();
}
