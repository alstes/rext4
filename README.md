# rext4

> **ext4 in Rust, from scratch: reading and writing, the journal too, with no `std`.**

rext4 reads and writes ext4 filesystems, as Linux makes them, without
`std`: for an operating system's kernel, a bootloader, or a tool on a
desktop. It's made for AntonOS, an operating system in Rust, not public
yet, whose disks it will keep; but it knows nothing of AntonOS: a disk is
whatever can read and write bytes at an offset.

**Status:** just started. A filesystem is opened, its superblock and its
block groups' descriptors checked, as Linux checks them before mounting,
its inodes read, their checksums checked, files' data read, through
extents or ext2 and 3's block maps, holes as zeros, folders listed and
searched, through their hashed index when they have one, and paths
resolved, through symbolic links: everything to read a filesystem
Linux made. Nothing's written yet. The plan is below.

## Goals

- **Linux's ext4, as `mkfs.ext4` makes it today:** extents, 64-bit,
  checksums (`metadata_csum`), flexible block groups, hashed directories
  (htree), the journal (jbd2). What rext4 writes, Linux's `fsck.ext4`
  finds nothing wrong with, and Linux mounts.
- **Safe after a power cut:** changes go through the journal, as Linux's
  do; a journal left to replay is replayed before anything is written.
- **`no_std`, with `alloc`:** no operating system needed; the disk is a
  trait.
- **No `unsafe`:** the crate forbids it.
- **Easy to read:** each part of the format explained where it's read
  and written, with the kernel's documentation linked
  ([ext4's on-disk layout](https://docs.kernel.org/filesystems/ext4/)).

## Not goals, for now

- ext2 and ext3's block maps written; they're read.
- Encryption, compression, case folding, quotas.
- Speed before correctness.

## The plan

Small steps, each checked against Linux: images made by `mkfs.ext4` and
filled by Linux, read by rext4; and what rext4 writes, checked by
`fsck.ext4`.

1. ✅ The superblock: what the filesystem is, and which features it uses
   (2026-12-03).
2. ✅ Block groups and inodes (2026-12-03).
3. ✅ Files' data, through extents, and ext2 and 3's block maps (2026-12-03).
4. ✅ Directories, linear and hashed; paths; symbolic links (2026-12-03).
5. ✅ Writing, on a filesystem without a journal, each part checked by
   `fsck.ext4` (2026-12-03):
   1. ✅ Opening to write: the superblock as Linux's mount writes it
      (2026-12-03).
   2. ✅ Allocating blocks and inodes: bitmaps, groups, free counts
      (2026-12-03).
   3. ✅ Files' data: written, grown, cut, through extents (2026-12-03).
   4. ✅ New files, folders and symbolic links: entries added, linear and
      hashed folders (2026-12-03); sockets and FIFOs, as `mknod` makes
      them (2026-12-16); a plain folder made hashed as its one block
      fills, as Linux's `make_indexed_dir`, so a big one's names are found
      through its index, not by reading it all (2026-12-16).
   5. ✅ Removing them; an entry found through the index too (2026-12-03,
      2026-12-16).
   6. ✅ Renaming, and more names for a file; permissions changed, as
      `chmod` (2026-12-03); times set, as `touch` (2026-12-15).
6. ✅ The journal: replaying it, then writing through it, each part checked
   against Linux (2026-12-03):
   1. ✅ Reading it: its superblock, as jbd2 checks it (2026-12-03).
   2. ✅ Replaying it, as Linux does after a power cut: the same as
      `e2fsck`'s replay of the same journal (2026-12-03).
   3. ✅ Writing through it: each change a transaction, the power cut at
      moments all through, replayed by rext4 and by Linux, whole each
      time (2026-12-03).
   4. ✅ Files removed while open, kept until closed, as orphans, in the
      orphan file or the old list, as Linux keeps them; after a power cut,
      given back on opening, as Linux's mount does (2026-12-03).
   5. ✅ Many changes in one transaction, as Linux gathers them: committed
      once 5 seconds old, or a quarter of the journal full, or at `sync`
      and `close`; blocks given back not taken again until committed
      (2026-12-12).

## Testing

`cargo test`. The tests' images are made by Linux's own `mkfs.ext4`, in
an Alpine container under Podman (`tests/images/make.sh`): empty ones,
and ones with files, copied in by `mkfs.ext4 -d`, one of them as ext4
was made before `metadata_csum`. Beside each, what e2fsprogs' tools said
of it, `dumpe2fs` of its superblock and groups, `debugfs` of its inodes,
which the tests check rext4 against. And what rext4 writes, checked by
Linux's `fsck.ext4 -fn` and read back by `dumpe2fs`, in a container the
tests build once (`tests/images/Containerfile`): so `podman` is needed.

## Licence

MIT or Apache-2.0, at your choice: `LICENSE-MIT`, `LICENSE-APACHE`.
