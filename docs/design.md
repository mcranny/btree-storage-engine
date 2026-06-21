# Storage design

This document describes file-format version 1. The implementation uses a
classic B-tree layout in which both leaf and internal nodes store key/value
records.

## Design constraints

- Exactly one file per database.
- Every page is exactly 4096 bytes.
- Keys are signed 64-bit integers.
- Values are byte strings with a 256-byte maximum.
- Nodes use fixed-width slots so minimum occupancy is defined by record count,
  not by a variable byte threshold.
- All multibyte integers use little-endian encoding.
- Page zero is never a tree page.

The fixed-width value slots waste space, but make split, merge, and underflow
rules straightforward enough to inspect and test. A slotted-page format is a
reasonable later experiment, not a v1 requirement.

## File layout

```mermaid
flowchart LR
    M["Page 0: metadata"] --> P1["Page 1: node or free"]
    P1 --> P2["Page 2: node or free"]
    P2 --> PN["..."]
```

Metadata fields:

| Offset | Size | Field |
|---:|---:|---|
| 0 | 8 | Magic `BTREEDB\0` |
| 8 | 2 | Format version |
| 10 | 2 | Page size |
| 16 | 8 | Root page ID or `u64::MAX` |
| 24 | 8 | Total page count |
| 32 | 8 | Free-list head or `u64::MAX` |

Node fields:

| Offset | Size | Field |
|---:|---:|---|
| 0 | 4 | Magic `NODE` |
| 4 | 1 | Node type: leaf or internal |
| 6 | 2 | Key count |
| 8 | 8 | Parent page ID or `u64::MAX` |
| 32 | 3536 | Thirteen fixed-width record slots |
| 3568 | 112 | Fourteen child page IDs |
| 3680 | 416 | Reserved, zero-filled |

Each 272-byte record slot contains an `i64` key, a `u16` value length, six
reserved bytes, and a 256-byte value region. Thirteen keys imply minimum degree
`t = 7`: a non-root node will eventually contain between 6 and 13 keys.

Free pages begin with `FREE` and store the next free page ID at offset 8. The
metadata free-list head makes merged pages reusable without shrinking the file.

## Tree algorithms

Insertion follows the top-down B-tree algorithm: a full root is replaced by a
new root, and every full child is split before traversal descends into it. The
median record moves into the parent, leaving two nodes with six records each.
Duplicate keys overwrite the existing value.

Deletion also rebalances before descent. A child at the six-record minimum
first borrows a separator through its parent from an adjacent sibling with at
least seven records. If neither sibling can lend, the child, parent separator,
and one sibling merge into a single thirteen-record node. Deleting an internal
record replaces it with its predecessor or successor when that subtree can
lend; otherwise its two children merge. When the root becomes empty, its only
child becomes the new root, or the tree becomes empty. Pages removed by merges
and root contraction are returned to the persistent free list.

## Durability boundary

The pager keeps up to 64 raw pages in an LRU buffer pool. Modified frames are
marked dirty during one `put` or `delete`. Commit writes checksummed full-page
after-images, including metadata, to a redo WAL. The default immediate
durability mode synchronizes that WAL before any dirty database page is
checkpointed, then synchronizes the database and clears the WAL. Startup
discards incomplete uncommitted WAL data and idempotently replays a complete
committed transaction, including after a crash during checkpoint. Clean close
removes the empty WAL sidecar. Deferred durability skips per-operation
synchronization for bulk and test workloads and makes successful close the
durability boundary.

Atomicity is limited to one public mutation call. There is no transaction API,
isolation between handles, undo logging, or grouping of multiple operations.

## Validation strategy

Deterministic operation tests compare the engine with an in-memory ordered map,
while SQLite differential tests exercise the same operations and range queries
against an independent database implementation. Property-based tests generate
operation sequences across the full key and value domains and use proptest to
shrink any discrepancy to a smaller reproducible case.

## References

- Alex Petrov, *Database Internals*, O'Reilly Media, 2019.
- SQLite, [Database File Format](https://www.sqlite.org/fileformat.html).
- Bayer and McCreight, “Organization and Maintenance of Large Ordered
  Indexes,” *Acta Informatica* 1, 1972.
