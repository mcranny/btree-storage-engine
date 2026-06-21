use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use btree_storage_engine::{Durability, Engine, MAX_KEYS, MIN_DEGREE, NodeKind, Pager};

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

fn expected_rows(key_count: usize, omitted: Option<i64>) -> Vec<(i64, Vec<u8>)> {
    (0..key_count)
        .map(|key| i64::try_from(key).unwrap())
        .filter(|key| Some(*key) != omitted)
        .map(|key| (key, key.to_be_bytes().to_vec()))
        .collect()
}

#[test]
fn split_boundary_exact_and_one_past() {
    let path = test_path("split-boundary");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in 0..MAX_KEYS {
        let key = i64::try_from(key).unwrap();
        engine.put(key, key.to_be_bytes().to_vec()).unwrap();
    }
    assert_eq!(
        engine.range(i64::MIN, i64::MAX).unwrap(),
        expected_rows(MAX_KEYS, None)
    );

    let one_past = i64::try_from(MAX_KEYS).unwrap();
    engine
        .put(one_past, one_past.to_be_bytes().to_vec())
        .unwrap();
    assert_eq!(
        engine.range(i64::MIN, i64::MAX).unwrap(),
        expected_rows(MAX_KEYS + 1, None)
    );
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn deleting_only_key_empties_root() {
    let path = test_path("empty-root");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    engine.put(7, b"seven".to_vec()).unwrap();
    assert!(engine.delete(7).unwrap());
    engine.close().unwrap();

    let pager = Pager::open(&path).unwrap();
    assert_eq!(pager.root(), None);
    drop(pager);
    fs::remove_file(path).unwrap();
}

#[test]
fn cascading_merge_spans_multiple_levels() {
    let path = test_path("cascading-merge");
    let key_count = (MAX_KEYS + 1).pow(3);
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in 0..key_count {
        let key = i64::try_from(key).unwrap();
        engine.put(key, key.to_be_bytes().to_vec()).unwrap();
    }
    engine.close().unwrap();

    let mut pager = Pager::open(&path).unwrap();
    let root = pager.read_node(pager.root().unwrap()).unwrap();
    assert_eq!(root.kind(), NodeKind::Internal);
    let left = pager.read_node(root.children()[0]).unwrap();
    let left_sibling = pager.read_node(root.children()[1]).unwrap();
    assert_eq!(left.entries().len(), MIN_DEGREE - 1);
    assert_eq!(left_sibling.entries().len(), MIN_DEGREE - 1);
    assert_eq!(left.kind(), NodeKind::Internal);
    let grandchild = pager.read_node(left.children()[0]).unwrap();
    let grandchild_sibling = pager.read_node(left.children()[1]).unwrap();
    assert_eq!(grandchild.entries().len(), MIN_DEGREE - 1);
    assert_eq!(grandchild_sibling.entries().len(), MIN_DEGREE - 1);
    drop(pager);

    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    assert!(engine.delete(0).unwrap());
    assert_eq!(
        engine.range(i64::MIN, i64::MAX).unwrap(),
        expected_rows(key_count, Some(0))
    );
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn range_scan_no_matches_in_nonempty_tree() {
    let path = test_path("empty-range");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in (0_i64..100).chain(1_000..1_100) {
        engine.put(key, key.to_be_bytes().to_vec()).unwrap();
    }
    assert!(engine.range(200, 900).unwrap().is_empty());
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn range_scan_spans_three_internal_levels() {
    let path = test_path("three-internal-levels");
    let key_count = (MAX_KEYS + 1).pow(3);
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in 0..key_count {
        let key = i64::try_from(key).unwrap();
        engine.put(key, key.to_be_bytes().to_vec()).unwrap();
    }
    assert_eq!(
        engine.range(i64::MIN, i64::MAX).unwrap(),
        expected_rows(key_count, None)
    );
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}
