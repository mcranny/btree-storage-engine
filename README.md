# btree-storage-engine

A minimal disk-backed B-tree key-value storage engine written in Rust. The
project focuses on explicit page layout, persistence, tree invariants, and
correctness testing rather than SQL or production database features.

> **Development status:** the storage foundation is implemented. B-tree search,
> insertion, deletion, range scans, and SQLite differential tests are the next
> milestones. The crate is not yet a complete key-value database.

## Current architecture

```mermaid
flowchart TD
    Future["B-tree operations (next milestone)"] --> Node["Validated node model"]
    Node --> Pager["Write-through pager"]
    Pager --> File["Single fixed-page database file"]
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

## Scope and limitations

This repository does not currently provide the final `Engine` API. V1 will
provide insert, point lookup, full rebalancing deletion, and inclusive range
scans with clean close/reopen persistence.

The project intentionally has no SQL parser, transactions, concurrent access,
locking, write-ahead log, mid-write crash recovery, networking, query planner,
or secondary indexes. The write-through pager is designed for clarity, not
performance. A bounded LRU buffer pool is a possible v2 extension.

## License

MIT
