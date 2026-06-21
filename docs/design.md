# Storage design

This document describes file-format version 1. The implementation uses a
classic B-tree layout in which both leaf and internal nodes store key/value
records. It does not yet implement the tree algorithms above the pager.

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

## Durability boundary

The pager writes node pages directly and persists metadata during `flush` and
best-effort `drop`. Clean close/reopen is supported. There is deliberately no
atomic commit protocol: power loss between related page writes can leave an
inconsistent file. WAL and crash recovery are outside v1.

## References

- Alex Petrov, *Database Internals*, O'Reilly Media, 2019.
- SQLite, [Database File Format](https://www.sqlite.org/fileformat.html).
- Bayer and McCreight, “Organization and Maintenance of Large Ordered
  Indexes,” *Acta Informatica* 1, 1972.
