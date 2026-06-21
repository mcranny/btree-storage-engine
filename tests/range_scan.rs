use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use btree_storage_engine::{Durability, Engine};

fn test_path(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "btree-range-{}-{name}-{nonce}.db",
        std::process::id()
    ))
}

#[test]
fn range_scan_is_inclusive_and_ordered_across_many_nodes() {
    let path = test_path("ordered");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in (0_i64..500).rev() {
        engine.put(key, key.to_be_bytes().to_vec()).unwrap();
    }
    let rows = engine.range(193, 307).unwrap();
    assert_eq!(rows.len(), 115);
    for (offset, (key, value)) in rows.iter().enumerate() {
        let expected = 193 + i64::try_from(offset).unwrap();
        assert_eq!(*key, expected);
        assert_eq!(*value, expected.to_be_bytes());
    }
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn range_scan_handles_empty_missing_and_inverted_intervals() {
    let path = test_path("edges");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    assert!(engine.range(i64::MIN, i64::MAX).unwrap().is_empty());
    for key in [-10_i64, 0, 10] {
        engine.put(key, key.to_le_bytes().to_vec()).unwrap();
    }
    assert!(engine.range(11, 20).unwrap().is_empty());
    assert!(engine.range(10, -10).unwrap().is_empty());
    assert_eq!(
        engine
            .range(i64::MIN, i64::MAX)
            .unwrap()
            .iter()
            .map(|row| row.0)
            .collect::<Vec<_>>(),
        vec![-10, 0, 10]
    );
    assert_eq!(engine.range(0, 0).unwrap()[0].0, 0);
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}
