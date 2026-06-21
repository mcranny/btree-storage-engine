use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use btree_storage_engine::{Durability, Engine, Error, MAX_VALUE_SIZE};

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
fn inserts_split_nodes_and_survive_reopen() {
    let path = test_path("ascending");
    {
        let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
        for key in 0_i64..500 {
            engine
                .put(key, format!("value-{key}").into_bytes())
                .unwrap();
        }
        engine.close().unwrap();
    }

    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in 0_i64..500 {
        assert_eq!(
            engine.get(key).unwrap(),
            Some(format!("value-{key}").into_bytes())
        );
    }
    assert_eq!(engine.get(-1).unwrap(), None);
    assert_eq!(engine.get(500).unwrap(), None);
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn descending_inserts_and_duplicate_overwrites_are_correct() {
    let path = test_path("descending");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in (0_i64..300).rev() {
        engine.put(key, key.to_le_bytes().to_vec()).unwrap();
    }
    for key in (0_i64..300).step_by(3) {
        engine.put(key, b"replaced".to_vec()).unwrap();
    }
    for key in 0_i64..300 {
        let expected = if key % 3 == 0 {
            b"replaced".to_vec()
        } else {
            key.to_le_bytes().to_vec()
        };
        assert_eq!(engine.get(key).unwrap(), Some(expected));
    }
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn maximum_value_is_accepted_and_oversized_value_is_rejected() {
    let path = test_path("value-size");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    engine.put(1, vec![7; MAX_VALUE_SIZE]).unwrap();
    assert!(matches!(
        engine.put(2, vec![8; MAX_VALUE_SIZE + 1]),
        Err(Error::ValueTooLarge { .. })
    ));
    assert_eq!(engine.get(1).unwrap(), Some(vec![7; MAX_VALUE_SIZE]));
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn mixed_deterministic_order_preserves_every_record() {
    let path = test_path("mixed");
    let mut keys: Vec<i64> = (0..1_000).collect();
    let mut state = 0x4d59_5df4_d0f3_3173_u64;
    for index in (1..keys.len()).rev() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let upper = u64::try_from(index + 1).unwrap();
        let other = usize::try_from(state % upper).unwrap();
        keys.swap(index, other);
    }

    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in keys {
        engine.put(key, key.to_be_bytes().to_vec()).unwrap();
    }
    for key in 0_i64..1_000 {
        assert_eq!(engine.get(key).unwrap(), Some(key.to_be_bytes().to_vec()));
    }
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}
