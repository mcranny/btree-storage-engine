use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use btree_storage_engine::{Durability, Engine};

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn main() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "btree-storage-engine-basic-{}-{nonce}.db",
        std::process::id()
    ));
    let _cleanup = Cleanup(path.clone());
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();

    for key in 0_i64..2_000 {
        engine
            .put(key, format!("value-{key}").into_bytes())
            .unwrap();
    }
    println!("inserted 2000 keys");

    let mut deleted = 0;
    for key in (0_i64..2_000).step_by(3) {
        if engine.delete(key).unwrap() {
            deleted += 1;
        }
    }
    println!("deleted {deleted} keys");

    let rows = engine.range(500, 1_500).unwrap();
    println!("range scan returned {} rows", rows.len());

    engine.close().unwrap();
    fs::remove_file(&path).unwrap();
}
