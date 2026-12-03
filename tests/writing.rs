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

/// New files, folders and links, in a folder of the image's and in a new
/// one, with data: Linux reads them, `fsck.ext4` finds nothing wrong.
#[test]
fn made() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut folder = filesystem.resolve(b"/folder", true).unwrap();
    let links = folder.links();
    let mut file = filesystem
        .create_file(&mut folder, b"new.txt", 0o640, (1000, 1000))
        .unwrap();
    filesystem
        .write_at(&mut file, 0, b"Made by rext4.\n")
        .unwrap();
    let mut made = filesystem
        .create_directory(&mut folder, b"made", 0o750, (1000, 100))
        .unwrap();
    let mut inside = filesystem
        .create_file(&mut made, b"inside.txt", 0o644, (0, 0))
        .unwrap();
    let data = pattern(3000, 3);
    filesystem.write_at(&mut inside, 0, &data).unwrap();
    filesystem
        .create_symlink(&mut made, b"short", b"inside.txt", (0, 0))
        .unwrap();
    let long = b"../../folder/./made/../made/./././././././././././././inside.txt";
    filesystem
        .create_symlink(&mut made, b"long", long, (0, 0))
        .unwrap();
    assert_eq!(folder.links(), links + 1);
    filesystem.close().unwrap();

    let image = checked(
        "made",
        image,
        &[
            ("/folder/new.txt", b"Made by rext4.\n"),
            ("/folder/made/inside.txt", &data),
        ],
    );
    let filesystem = Filesystem::open(&image[..]).unwrap();
    for (link, target) in [("short", &b"inside.txt"[..]), ("long", long)] {
        let path = format!("/folder/made/{link}");
        let inode = filesystem.resolve(path.as_bytes(), false).unwrap();
        assert_eq!(filesystem.read_link(&inode).unwrap(), target);
        let followed = filesystem.resolve(path.as_bytes(), true).unwrap();
        assert_eq!(filesystem.read_file(&followed).unwrap(), data);
    }
    // debugfs's listing: each entry's inode, mode, owner and name.
    let listing = common::debugfs("made", &image, "ls -p /folder/made");
    let listing = String::from_utf8_lossy(&listing);
    for line in [
        "/040750/1000/100/./",
        "/100644/0/0/inside.txt/",
        "/120777/0/0/short/",
        "/120777/0/0/long/",
    ] {
        assert!(listing.contains(line), "{line} in {listing}");
    }
    let new = filesystem.resolve(b"/folder/new.txt", true).unwrap();
    assert_eq!(
        (new.permissions(), new.uid(), new.gid()),
        (0o640, 1000, 1000)
    );
    assert_eq!(new.created().unwrap().seconds, NOW);
}

/// 300 files in a new folder: it grows block by block, plain, and each
/// is found, by rext4 and by Linux.
#[test]
fn folder_grown() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let mut many = filesystem
        .create_directory(&mut root, b"many", 0o755, (0, 0))
        .unwrap();
    let names: Vec<String> = (0..300)
        .map(|n| format!("a-file-with-a-longer-name-{n:03}"))
        .collect();
    for name in &names {
        filesystem
            .create_file(&mut many, name.as_bytes(), 0o644, (0, 0))
            .unwrap();
    }
    assert!(many.size() > 10 * 1024, "{}", many.size());
    filesystem.close().unwrap();
    let image = checked("folder-grown", image, &[]);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let many = filesystem.resolve(b"/many", true).unwrap();
    let listing = common::debugfs("folder-grown", &image, "ls /many");
    let listing = String::from_utf8_lossy(&listing);
    for name in &names {
        assert!(
            filesystem.find(&many, name.as_bytes()).unwrap().is_some(),
            "{name}"
        );
        assert!(listing.contains(name.as_str()), "{name}");
    }
}

/// Without extents, as ext3: a file made in a folder with room, through
/// its block map; a folder, which needs a block, not.
#[test]
fn made_without_extents() {
    let mut image = common::image("plain-old");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    filesystem
        .create_file(&mut root, b"new", 0o644, (0, 0))
        .unwrap();
    assert!(matches!(
        filesystem.create_directory(&mut root, b"folder2", 0o755, (0, 0)),
        Err(Error::NotWritable(_))
    ));
    // The folder's inode, taken before its block was refused, given
    // back: nothing left over.
    filesystem.close().unwrap();
    let image = checked("made-without-extents", image, &[("/new", b"")]);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let root = filesystem.resolve(b"/", true).unwrap();
    assert!(filesystem.find(&root, b"folder2").unwrap().is_none());
}

/// Names that can't be, a name already there, and a file as a folder.
#[test]
fn not_made() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    for name in [&b""[..], b".", b"..", b"a/b", b"a\0b", &[b'x'; 256]] {
        assert_eq!(
            filesystem.create_file(&mut root, name, 0o644, (0, 0)).err(),
            Some(Error::BadName)
        );
    }
    assert_eq!(
        filesystem
            .create_file(&mut root, b"hello.txt", 0o644, (0, 0))
            .err(),
        Some(Error::Exists)
    );
    let mut hello = filesystem.resolve(b"/hello.txt", true).unwrap();
    assert_eq!(
        filesystem
            .create_file(&mut hello, b"x", 0o644, (0, 0))
            .err(),
        Some(Error::NotDirectory)
    );
    // Nothing left over from any of them.
    filesystem.close().unwrap();
    checked("not-made", image, &[]);
}

/// Names added to a hashed folder, through its index, until it splits:
/// `count` of them, each found again by rext4 through the index, and
/// listed by Linux; `fsck.ext4`, which checks every hash's place, finds
/// nothing wrong. How many index levels below the root, after.
fn hashed(name: &str, image: Vec<u8>, folder: &str, count: usize) -> u8 {
    let mut image = image;
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut directory = filesystem.resolve(folder.as_bytes(), true).unwrap();
    assert_ne!(
        directory.flags() & rext4::inode::flags::INDEX,
        0,
        "{name}: not hashed"
    );
    let names: Vec<String> = (0..count)
        .map(|n| format!("added-by-rext4-number-{n:05}"))
        .collect();
    for added in &names {
        filesystem
            .create_file(&mut directory, added.as_bytes(), 0o644, (0, 0))
            .unwrap();
    }
    filesystem.close().unwrap();
    let image = checked(name, image, &[]);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let directory = filesystem.resolve(folder.as_bytes(), true).unwrap();
    let listing = common::debugfs(name, &image, &format!("ls {folder}"));
    let listing = String::from_utf8_lossy(&listing);
    for added in &names {
        assert!(
            filesystem
                .find(&directory, added.as_bytes())
                .unwrap()
                .is_some(),
            "{name}: {added}"
        );
        assert!(
            listing.contains(added.as_str()),
            "{name}: {added}, by debugfs"
        );
    }
    let mut levels = [0];
    filesystem.read_at(&directory, 0x1e, &mut levels).unwrap();
    levels[0]
}

/// The image's big folder, two levels: 3,000 names more, so its blocks
/// split, and its index's blocks below the root.
#[test]
fn hashed_folder_grown() {
    assert_eq!(
        hashed("hashed-grown", common::image("plain"), "/big", 3000),
        1
    );
}

/// A folder Linux's `e2fsck -D` hashed, one level, its root's index full
/// before long, so the index gets a level more.
#[test]
fn hashed_folder_deeper() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let mut few = filesystem
        .create_directory(&mut root, b"few", 0o755, (0, 0))
        .unwrap();
    for n in 0..100 {
        filesystem
            .create_file(&mut few, format!("first-{n:03}").as_bytes(), 0o644, (0, 0))
            .unwrap();
    }
    filesystem.close().unwrap();
    let image = common::changed_by("hashed-deeper-made", &image, &["e2fsck", "-fyD"]);
    let opened = Filesystem::open(&image[..]).unwrap();
    let mut levels = [9];
    let few = opened.resolve(b"/few", true).unwrap();
    opened.read_at(&few, 0x1e, &mut levels).unwrap();
    assert_eq!(levels, [0], "e2fsck -D's index");
    assert_eq!(hashed("hashed-deeper", image, "/few", 4000), 1);
}

/// Files of each kind removed: through extents, a tree, links short and
/// long, an empty file; every block back, and Linux lists none.
#[test]
fn removed() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let free = (
        filesystem.superblock().free_blocks(),
        filesystem.superblock().free_inodes(),
    );
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let mut blocks = 0;
    for name in [
        "hello.txt",
        "numbers.txt",
        "sparse",
        "long",
        "link",
        "empty",
    ] {
        let inode = filesystem
            .resolve(format!("/{name}").as_bytes(), false)
            .unwrap();
        blocks += inode.sectors() / 2;
        filesystem.remove_file(&mut root, name.as_bytes()).unwrap();
        assert_eq!(filesystem.find(&root, name.as_bytes()).unwrap(), None);
    }
    assert_eq!(
        (
            filesystem.superblock().free_blocks(),
            filesystem.superblock().free_inodes()
        ),
        (free.0 + blocks, free.1 + 6)
    );
    // In a folder of its own, made and removed, nothing's left.
    let mut gone = filesystem
        .create_directory(&mut root, b"gone", 0o755, (0, 0))
        .unwrap();
    filesystem
        .create_file(&mut gone, b"a", 0o644, (0, 0))
        .unwrap();
    filesystem
        .create_symlink(&mut gone, b"b", b"a", (0, 0))
        .unwrap();
    assert_eq!(
        filesystem.remove_directory(&mut root, b"gone"),
        Err(Error::NotEmpty)
    );
    filesystem.remove_file(&mut gone, b"a").unwrap();
    filesystem.remove_file(&mut gone, b"b").unwrap();
    let links = root.links();
    filesystem.remove_directory(&mut root, b"gone").unwrap();
    assert_eq!(root.links(), links - 1);
    assert_eq!(
        (
            filesystem.superblock().free_blocks(),
            filesystem.superblock().free_inodes()
        ),
        (free.0 + blocks, free.1 + 6)
    );
    filesystem.close().unwrap();
    let image = checked("removed", image, &[("/script.sh", b"#!/bin/sh\necho hi\n")]);
    let listing = common::debugfs("removed", &image, "ls /");
    let listing = String::from_utf8_lossy(&listing);
    for name in ["hello.txt", "numbers.txt", "sparse", "gone"] {
        assert!(!listing.contains(name), "{name} in {listing}");
    }
}

/// The big hashed folder emptied, a name at a time, then removed.
#[test]
fn hashed_folder_removed() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let free = filesystem.superblock().free_blocks();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let mut big = filesystem.resolve(b"/big", true).unwrap();
    let blocks = big.sectors() / 2;
    for n in 1..=3000 {
        let name = format!("a-rather-long-name-for-file-number-{n:04}");
        filesystem.remove_file(&mut big, name.as_bytes()).unwrap();
    }
    filesystem.remove_directory(&mut root, b"big").unwrap();
    assert_eq!(filesystem.superblock().free_blocks(), free + blocks);
    filesystem.close().unwrap();
    checked("hashed-removed", image, &[]);
}

/// Without extents, as ext3: numbers.txt's block map, two levels deep,
/// given back block by block.
#[test]
fn removed_without_extents() {
    let mut image = common::image("plain-old");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let free = filesystem.superblock().free_blocks();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let numbers = filesystem.resolve(b"/numbers.txt", true).unwrap();
    let blocks = numbers.sectors() / 2;
    filesystem.remove_file(&mut root, b"numbers.txt").unwrap();
    assert_eq!(filesystem.superblock().free_blocks(), free + blocks);
    filesystem.close().unwrap();
    checked(
        "removed-without-extents",
        image,
        &[("/hello.txt", b"Hello, ext4!\n")],
    );
}

/// What can't be removed: a folder as a file, a file as a folder, what
/// isn't there, `.` and `..`.
#[test]
fn not_removed() {
    let mut image = common::image("plain");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    assert_eq!(
        filesystem.remove_file(&mut root, b"folder"),
        Err(Error::IsDirectory)
    );
    assert_eq!(
        filesystem.remove_directory(&mut root, b"hello.txt"),
        Err(Error::NotDirectory)
    );
    assert_eq!(
        filesystem.remove_file(&mut root, b"nope"),
        Err(Error::NotFound)
    );
    assert_eq!(
        filesystem.remove_directory(&mut root, b"."),
        Err(Error::BadName)
    );
    assert_eq!(
        filesystem.remove_directory(&mut root, b".."),
        Err(Error::BadName)
    );
    filesystem.close().unwrap();
    checked("not-removed", image, &[]);
}
