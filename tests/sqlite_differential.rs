use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use btree_storage_engine::{Durability, Engine, MAX_VALUE_SIZE};
use proptest::prelude::*;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Clone, Debug)]
enum Op {
    Put(i64, Vec<u8>),
    Delete(i64),
    Get(i64),
}

struct TestFile(PathBuf);

impl Drop for TestFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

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

fn sqlite_get(connection: &Connection, key: i64) -> Option<Vec<u8>> {
    connection
        .query_row("SELECT value FROM kv WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()
        .unwrap()
}

fn sqlite_range(connection: &Connection, start: i64, end: i64) -> Vec<(i64, Vec<u8>)> {
    let mut statement = connection
        .prepare("SELECT key, value FROM kv WHERE key BETWEEN ?1 AND ?2 ORDER BY key")
        .unwrap();
    statement
        .query_map(params![start, end], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn operation_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (
            any::<i64>(),
            prop::collection::vec(any::<u8>(), 0..=MAX_VALUE_SIZE)
        )
            .prop_map(|(key, value)| Op::Put(key, value)),
        any::<i64>().prop_map(Op::Delete),
        any::<i64>().prop_map(Op::Get),
    ]
}

#[test]
fn put_get_delete_match_sqlite_after_each_operation() {
    let path = test_path("sqlite-operations");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute(
            "CREATE TABLE kv (key INTEGER PRIMARY KEY, value BLOB NOT NULL)",
            [],
        )
        .unwrap();

    for operation in 0_i64..600 {
        let key = (operation * 47 % 211) - 105;
        match operation % 5 {
            0 | 1 => {
                let value = format!("value-{operation}-{key}").into_bytes();
                engine.put(key, value.clone()).unwrap();
                connection
                    .execute(
                        "INSERT OR REPLACE INTO kv VALUES (?1, ?2)",
                        params![key, value],
                    )
                    .unwrap();
            }
            2 => {
                engine.delete(key).unwrap();
                connection
                    .execute("DELETE FROM kv WHERE key = ?1", [key])
                    .unwrap();
            }
            _ => {
                assert_eq!(engine.get(key).unwrap(), sqlite_get(&connection, key));
            }
        }
        assert_eq!(engine.get(key).unwrap(), sqlite_get(&connection, key));
    }

    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn range_scan_matches_sqlite() {
    let path = test_path("sqlite-range");
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute(
            "CREATE TABLE kv (key INTEGER PRIMARY KEY, value BLOB NOT NULL)",
            [],
        )
        .unwrap();

    for key in (-300_i64..=300).step_by(3) {
        let value = key.to_be_bytes().to_vec();
        engine.put(key, value.clone()).unwrap();
        connection
            .execute(
                "INSERT OR REPLACE INTO kv VALUES (?1, ?2)",
                params![key, value],
            )
            .unwrap();
    }

    for (start, end) in [(-91, 91), (-300, -270), (400, 500), (295, 300)] {
        assert_eq!(
            engine.range(start, end).unwrap(),
            sqlite_range(&connection, start, end)
        );
    }

    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

proptest! {
    #[test]
    fn generated_operations_match_sqlite(
        operations in prop::collection::vec(operation_strategy(), 1..=300)
    ) {
        let path = test_path("sqlite-property");
        let _test_file = TestFile(path.clone());
        let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute(
                "CREATE TABLE kv (key INTEGER PRIMARY KEY, value BLOB NOT NULL)",
                [],
            )
            .unwrap();

        for operation in operations {
            match operation {
                Op::Put(key, value) => {
                    engine.put(key, value.clone()).unwrap();
                    connection
                        .execute(
                            "INSERT OR REPLACE INTO kv VALUES (?1, ?2)",
                            params![key, value],
                        )
                        .unwrap();
                }
                Op::Delete(key) => {
                    let engine_removed = engine.delete(key).unwrap();
                    let sqlite_removed = connection
                        .execute("DELETE FROM kv WHERE key = ?1", [key])
                        .unwrap()
                        != 0;
                    prop_assert_eq!(engine_removed, sqlite_removed);
                }
                Op::Get(key) => {
                    prop_assert_eq!(engine.get(key).unwrap(), sqlite_get(&connection, key));
                }
            }
        }

        prop_assert_eq!(
            engine.range(i64::MIN, i64::MAX).unwrap(),
            sqlite_range(&connection, i64::MIN, i64::MAX)
        );
    }
}
