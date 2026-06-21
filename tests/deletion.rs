use std::collections::BTreeMap;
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
        "btree-deletion-{}-{name}-{nonce}.db",
        std::process::id()
    ))
}

fn assert_matches(engine: &mut Engine, expected: &BTreeMap<i64, Vec<u8>>) {
    let actual = engine.range(i64::MIN, i64::MAX).unwrap();
    let expected_rows = expected
        .iter()
        .map(|(&key, value)| (key, value.clone()))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected_rows);
}

#[test]
fn empty_missing_and_single_record_deletes_report_their_outcome() {
    let path = test_path("edges");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    assert!(!engine.delete(7).unwrap());
    engine.put(7, b"seven".to_vec()).unwrap();
    assert!(!engine.delete(8).unwrap());
    assert!(engine.delete(7).unwrap());
    assert!(!engine.delete(7).unwrap());
    assert_eq!(engine.get(7).unwrap(), None);
    assert!(engine.range(i64::MIN, i64::MAX).unwrap().is_empty());
    engine.close().unwrap();

    let mut reopened = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    assert!(reopened.range(i64::MIN, i64::MAX).unwrap().is_empty());
    reopened.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn deletion_rebalances_multi_level_tree_and_survives_reopen() {
    let path = test_path("multi-level");
    let mut expected = BTreeMap::new();
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in 0_i64..2_000 {
        let value = key.to_be_bytes().to_vec();
        engine.put(key, value.clone()).unwrap();
        expected.insert(key, value);
    }

    for key in (0_i64..2_000).step_by(2) {
        assert!(engine.delete(key).unwrap());
        expected.remove(&key);
        if key % 200 == 0 {
            assert_matches(&mut engine, &expected);
        }
    }
    engine.close().unwrap();

    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    assert_matches(&mut engine, &expected);
    for key in (1_i64..2_000).rev().step_by(2) {
        assert!(engine.delete(key).unwrap());
        expected.remove(&key);
        if key % 201 == 0 {
            assert_matches(&mut engine, &expected);
        }
    }
    assert_matches(&mut engine, &expected);
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn randomized_operations_match_an_ordered_reference_map() {
    let path = test_path("randomized");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    let mut expected = BTreeMap::new();
    let mut state = 0xd1b5_4a32_d192_ed03_u64;

    for operation in 0..8_000 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let key = i64::try_from((state >> 16) % 1_001).unwrap() - 500;
        match state % 4 {
            0 | 1 => {
                let value = state.to_le_bytes().to_vec();
                engine.put(key, value.clone()).unwrap();
                expected.insert(key, value);
            }
            2 => assert_eq!(engine.delete(key).unwrap(), expected.remove(&key).is_some()),
            _ => assert_eq!(engine.get(key).unwrap(), expected.get(&key).cloned()),
        }

        if operation % 257 == 0 {
            assert_matches(&mut engine, &expected);
        }
    }
    assert_matches(&mut engine, &expected);
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn merged_pages_are_reused_by_later_insertions() {
    let path = test_path("page-reuse");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in 0_i64..1_000 {
        engine.put(key, vec![1]).unwrap();
    }
    engine.close().unwrap();
    let initial_length = fs::metadata(&path).unwrap().len();

    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in 0_i64..1_000 {
        assert!(engine.delete(key).unwrap());
    }
    for key in 2_000_i64..3_000 {
        engine.put(key, vec![2]).unwrap();
    }
    engine.close().unwrap();
    assert!(fs::metadata(&path).unwrap().len() <= initial_length);
    fs::remove_file(path).unwrap();
}
