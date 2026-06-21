# btree-storage-engine

A minimal disk-backed B-tree key-value storage engine written in Rust. The
project focuses on explicit page layout, persistence, tree invariants, and
correctness testing rather than SQL or production database features.

> **Development status:** the storage foundation, point lookup, insertion with
> node/root splitting, inclusive range scans, and rebalancing deletion are
> implemented. Every put/delete is checked against both an in-memory reference
> and a live SQLite table; randomized operation sequences are shrunk
> automatically via proptest when a discrepancy is found.

## Current architecture

```mermaid
flowchart TD
    Engine["Engine open, put, get, delete, range, and close"] --> Node["Validated node model"]
    Node --> Pager["Bounded LRU buffer pool"]
    Pager --> File["Single fixed-page database file"]
    Pager --> WAL["Redo write-ahead log"]
    Pager --> Free["Persistent free-page list"]
```

The current file format uses 4096-byte pages. Page zero stores versioned
metadata; every other page is a B-tree node or a reusable free page. Keys are
signed 64-bit integers and values are arbitrary byte strings up to 256 bytes.
All integers are encoded explicitly in little-endian order.

## Development

Requires stable Rust 1.85 or later (the first stable release supporting the
Rust 2024 edition).

```bash
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
```

Run the Criterion benchmark suite with:

```bash
cargo bench --bench storage
```

The suite measures sequential and randomized insertion, random point lookup,
inclusive range scans, and alternating deletion. Results are local performance
baselines rather than cross-engine performance claims.

Run the basic example to insert 2,000 records, delete every third key, and scan
an inclusive key range:

```bash
cargo run --example basic
```

Generate and open the API documentation with:

```bash
cargo doc --no-deps --open
```

## Scope and limitations

The current `Engine` API provides open, insert/overwrite, point lookup,
rebalancing deletion, inclusive range scans, and explicit close. Clean
close/reopen persistence is supported.

The project intentionally has no SQL parser, multi-operation transactions,
concurrent access, locking, networking, query planner, or secondary indexes.
Each `put` or `delete` is one atomic transaction backed by a checksummed redo
WAL. `Engine::open` synchronizes each commit before checkpointing dirty pages;
`Durability::Deferred` is available for bulk workloads that only require a
successful `close` as their durability boundary. The pager uses a bounded
64-page LRU cache.

## License

MIT
