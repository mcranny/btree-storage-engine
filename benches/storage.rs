use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use btree_storage_engine::{Durability, Engine};
use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};

fn bench_path(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "btree-storage-engine-bench-{}-{name}-{nonce}.db",
        std::process::id()
    ))
}

fn shuffled_keys(count: i64) -> Vec<i64> {
    let mut keys = (0..count).collect::<Vec<_>>();
    let mut state = 0x4d59_5df4_d0f3_3173_u64;
    for index in (1..keys.len()).rev() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let upper = u64::try_from(index + 1).unwrap();
        let other = usize::try_from(state % upper).unwrap();
        keys.swap(index, other);
    }
    keys
}

fn populated_engine(name: &str, count: i64) -> (Engine, PathBuf) {
    let path = bench_path(name);
    let mut engine = Engine::open_with_durability(&path, Durability::Deferred).unwrap();
    for key in 0..count {
        engine.put(key, key.to_be_bytes().to_vec()).unwrap();
    }
    (engine, path)
}

fn benchmark_insert(c: &mut Criterion) {
    let mut group = c.benchmark_group("insert");
    for count in [1_000_i64, 10_000] {
        group.throughput(Throughput::Elements(u64::try_from(count).unwrap()));
        group.bench_with_input(
            BenchmarkId::new("sequential", count),
            &count,
            |b, &count| {
                b.iter_batched(
                    || {
                        let path = bench_path("insert");
                        (
                            Engine::open_with_durability(&path, Durability::Deferred).unwrap(),
                            path,
                        )
                    },
                    |(mut engine, path)| {
                        for key in 0..count {
                            engine.put(key, key.to_be_bytes().to_vec()).unwrap();
                        }
                        engine.close().unwrap();
                        fs::remove_file(path).unwrap();
                    },
                    BatchSize::SmallInput,
                );
            },
        );

        let keys = shuffled_keys(count);
        group.bench_with_input(BenchmarkId::new("random", count), &count, |b, _| {
            b.iter_batched(
                || {
                    let path = bench_path("random-insert");
                    (
                        Engine::open_with_durability(&path, Durability::Deferred).unwrap(),
                        path,
                    )
                },
                |(mut engine, path)| {
                    for &key in &keys {
                        engine.put(key, key.to_be_bytes().to_vec()).unwrap();
                    }
                    engine.close().unwrap();
                    fs::remove_file(path).unwrap();
                },
                BatchSize::SmallInput,
            );
        });
    }
    group.finish();
}

fn benchmark_reads(c: &mut Criterion) {
    let count = 10_000_i64;
    let keys = shuffled_keys(count);
    let (mut engine, path) = populated_engine("reads", count);
    let mut group = c.benchmark_group("read");
    group.throughput(Throughput::Elements(u64::try_from(count).unwrap()));
    group.bench_function("random_point_lookups/10000", |b| {
        b.iter(|| {
            for &key in &keys {
                criterion::black_box(engine.get(criterion::black_box(key)).unwrap());
            }
        });
    });
    group.throughput(Throughput::Elements(5_001));
    group.bench_function("range_scan/5001", |b| {
        b.iter(|| criterion::black_box(engine.range(2_500, 7_500).unwrap()));
    });
    group.finish();
    engine.close().unwrap();
    fs::remove_file(path).unwrap();
}

fn benchmark_delete(c: &mut Criterion) {
    let count = 10_000_i64;
    let mut group = c.benchmark_group("delete");
    group.throughput(Throughput::Elements(u64::try_from(count / 2).unwrap()));
    group.bench_function("alternating/5000", |b| {
        b.iter_batched(
            || populated_engine("delete", count),
            |(mut engine, path)| {
                for key in (0..count).step_by(2) {
                    assert!(engine.delete(key).unwrap());
                }
                engine.close().unwrap();
                fs::remove_file(path).unwrap();
            },
            BatchSize::LargeInput,
        );
    });
    group.finish();
}

criterion_group!(benches, benchmark_insert, benchmark_reads, benchmark_delete);
criterion_main!(benches);
