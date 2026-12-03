//! Writing: what rext4 writes, checked by Linux's own e2fsprogs, in a
//! container (`common::e2fsprogs`).

mod common;

use rext4::features::compat;
use rext4::{Clock, Error, Features, Filesystem, Timestamp};

/// The time the tests write at: 2026-12-03 12:00 UTC.
const NOW: i64 = 1_796_299_200;

fn clock() -> Clock {
    Box::new(|| Timestamp {
        seconds: NOW,
        nanoseconds: 0,
    })
}

/// Opened to write and closed, as Linux mounts and unmounts it: a mount
/// more, its time and the superblock's written at the clock's, and
/// clean, by `fsck.ext4`; while it was open, not clean, so `fsck.ext4`
/// would look at it, had it never been closed.
fn opened_and_closed(name: &str) {
    let mut image = common::image(name);
    let before = Filesystem::open(&image[..]).unwrap().superblock().clone();
    let filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    assert!(filesystem.writable());
    drop(filesystem);
    let open = Filesystem::open(&image[..]).unwrap().superblock().clone();
    assert!(!open.clean(), "{name}: clean while open");
    // Not `-f`: it looks at it only because it wasn't unmounted; and
    // finds nothing else.
    let (fine, said) = common::e2fsprogs(&format!("{name}-open"), &image, &["e2fsck", "-n"]);
    assert!(
        fine && said.contains("was not cleanly unmounted, check forced"),
        "{said}"
    );

    let mut image = common::image(name);
    let filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    filesystem.close().unwrap();
    let after = Filesystem::open(&image[..]).unwrap().superblock().clone();
    assert!(after.clean());
    assert_eq!(after.mount_count(), before.mount_count() + 1);
    assert_eq!(after.mounted(), NOW as u64);
    assert_eq!(after.written(), NOW as u64);
    common::fsck(&format!("{name}-closed"), &image);
    // dumpe2fs's lines, as `Mount count:      1`.
    let said = common::dumpe2fs(&format!("{name}-closed"), &image);
    let line = |key: &str| {
        said.lines()
            .find_map(|line| line.strip_prefix(key))
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(line("Mount count:"), (before.mount_count() + 1).to_string());
    assert_eq!(line("Filesystem state:"), "clean");
    assert_eq!(line("Last mount time:"), "Thu Dec  3 12:00:00 2026");
    assert_eq!(line("Last write time:"), "Thu Dec  3 12:00:00 2026");
}

#[test]
fn plain_opened_and_closed() {
    opened_and_closed("plain");
}

#[test]
fn plain_old_opened_and_closed() {
    opened_and_closed("plain-old");
}

/// With a journal, not yet: refused, by name, before anything's written.
#[test]
fn journal_refused() {
    let mut image = common::image("files");
    let before = image.clone();
    assert_eq!(
        Filesystem::open_to_write(&mut image[..], clock()).err(),
        Some(Error::Unsupported(Features {
            compat: compat::HAS_JOURNAL,
            ..Features::default()
        }))
    );
    assert!(image == before, "written to");
}

/// Opened only to read, it can't be closed as written: nothing changes.
#[test]
fn read_only_closed() {
    let mut image = common::image("plain");
    let before = image.clone();
    let filesystem = Filesystem::open(&mut image[..]).unwrap();
    assert!(!filesystem.writable());
    filesystem.close().unwrap();
    assert!(image == before, "written to");
}

/// What rext4 wrote, closed and checked: `fsck.ext4` finds nothing
/// wrong, and Linux's `debugfs` reads each of `files` as rext4 does, and
/// as expected.
fn checked(name: &str, image: Vec<u8>, files: &[(&str, &[u8])]) -> Vec<u8> {
    common::fsck(name, &image);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    for &(path, expected) in files {
        let inode = filesystem.resolve(path.as_bytes(), true).unwrap();
        let read = filesystem.read_file(&inode).unwrap();
        assert!(read == expected, "{name}: {path}, as rext4 reads it");
        let linux = common::debugfs(name, &image, &format!("cat {path}"));
        assert!(linux == expected, "{name}: {path}, as debugfs reads it");
    }
    image
}

/// Some bytes, different from block to block.
fn pattern(length: usize, seed: usize) -> Vec<u8> {
    (0..length).map(|i| ((i * 7 + seed) % 251) as u8).collect()
}

/// Written over, then past its end, a gap of zeros between.
#[test]
fn written_over_and_past() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut hello = filesystem.resolve(b"/hello.txt", true).unwrap();
    filesystem.write_at(&mut hello, 0, b"Howdy").unwrap();
    filesystem.write_at(&mut hello, 20, b"!").unwrap();
    assert_eq!(hello.size(), 21);
    assert_eq!(hello.modified().seconds, NOW);
    filesystem.close().unwrap();
    checked(
        "written-over",
        image,
        &[("/hello.txt", b"Howdy, ext4!\n\0\0\0\0\0\0\0!")],
    );
}

/// Grown by 200 KiB, and written across blocks in its middle.
#[test]
fn grown() {
    let mut image = common::image("plain");
    let mut expected: Vec<u8> = (1..=60000)
        .flat_map(|n| format!("{n}\n").into_bytes())
        .collect();
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut numbers = filesystem.resolve(b"/numbers.txt", true).unwrap();
    let more = pattern(200 * 1024, 1);
    filesystem
        .write_at(&mut numbers, expected.len() as u64, &more)
        .unwrap();
    expected.extend(&more);
    let middle = pattern(5000, 2);
    filesystem.write_at(&mut numbers, 1000, &middle).unwrap();
    expected[1000..6000].copy_from_slice(&middle);
    filesystem.close().unwrap();
    checked("grown", image, &[("/numbers.txt", &expected)]);
}

/// The sparse file's holes filled: its 20 blocks, every other, in a
/// tree; the 20 between, new.
#[test]
fn holes_filled() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut sparse = filesystem.resolve(b"/sparse", true).unwrap();
    let mut expected = filesystem.read_file(&sparse).unwrap();
    for hole in (1..39).step_by(2) {
        let data = pattern(1024, hole);
        filesystem
            .write_at(&mut sparse, hole as u64 * 1024, &data)
            .unwrap();
        expected[hole * 1024..(hole + 1) * 1024].copy_from_slice(&data);
    }
    filesystem.close().unwrap();
    checked("holes-filled", image, &[("/sparse", &expected)]);
}

/// A byte every other block, 700 of them: so many extents that the tree
/// is two levels below the inode, as 336 fit in one, 4 blocks of 84.
#[test]
fn deep_tree() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut empty = filesystem.resolve(b"/empty", true).unwrap();
    let mut expected = vec![0; 1398 * 1024 + 1];
    for n in 0..700 {
        let at = n * 2 * 1024;
        filesystem
            .write_at(&mut empty, at as u64, &[n as u8 | 1])
            .unwrap();
        expected[at] = n as u8 | 1;
    }
    // The root's depth, in the inode's extent header.
    assert_eq!(empty.block_area()[6], 2);
    filesystem.close().unwrap();
    checked("deep-tree", image, &[("/empty", &expected)]);
}

/// Cut short, its blocks given back, and grown again, as a hole: the
/// rest of the last block kept reads as zeros. And the tree's file cut
/// to three blocks, its tree back in the inode.
#[test]
fn cut() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let free = filesystem.superblock().free_blocks();
    let mut numbers = filesystem.resolve(b"/numbers.txt", true).unwrap();
    let mut expected = filesystem.read_file(&numbers).unwrap();
    let blocks = numbers.sectors() / 2;
    filesystem.set_len(&mut numbers, 1000).unwrap();
    assert_eq!(filesystem.superblock().free_blocks(), free + blocks - 1);
    filesystem.set_len(&mut numbers, 5000).unwrap();
    expected.truncate(1000);
    expected.resize(5000, 0);
    let mut sparse = filesystem.resolve(b"/sparse", true).unwrap();
    let mut short = filesystem.read_file(&sparse).unwrap();
    filesystem.set_len(&mut sparse, 3000).unwrap();
    short.truncate(3000);
    assert_eq!(sparse.block_area()[6], 0, "the tree's depth");
    filesystem.close().unwrap();
    checked(
        "cut",
        image,
        &[("/numbers.txt", &expected), ("/sparse", &short)],
    );
}

/// Blocks allocated by Linux's `fallocate`, unwritten, written in the
/// middle: that block written, the zeros around it, the rest unwritten.
#[test]
fn unwritten_written() {
    let image = common::image("plain");
    let mut image = common::debugfs_changed("fallocated", &image, "fallocate /empty 0 9");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut empty = filesystem.resolve(b"/empty", true).unwrap();
    assert!(matches!(
        filesystem.map(&empty, 0).unwrap(),
        rext4::Mapped::Unwritten { .. }
    ));
    filesystem.write_at(&mut empty, 2048 + 5, b"abc").unwrap();
    assert!(matches!(
        filesystem.map(&empty, 2).unwrap(),
        rext4::Mapped::Data { blocks: 1, .. }
    ));
    assert!(matches!(
        filesystem.map(&empty, 3).unwrap(),
        rext4::Mapped::Unwritten { .. }
    ));
    filesystem.close().unwrap();
    let mut expected = vec![0; 2048 + 8];
    expected[2053..].copy_from_slice(b"abc");
    checked("unwritten-written", image, &[("/empty", &expected)]);
}

/// A file through ext2's block maps: read, not written.
#[test]
fn block_map_not_written() {
    let mut image = common::image("plain-old");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut hello = filesystem.resolve(b"/hello.txt", true).unwrap();
    assert!(matches!(
        filesystem.write_at(&mut hello, 0, b"x"),
        Err(Error::NotWritable(_))
    ));
}

/// Opened only to read: no writing.
#[test]
fn read_only_not_written() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open(&mut image[..]).unwrap();
    let mut hello = filesystem.resolve(b"/hello.txt", true).unwrap();
    assert_eq!(
        filesystem.write_at(&mut hello, 0, b"x"),
        Err(Error::ReadOnly)
    );
}
