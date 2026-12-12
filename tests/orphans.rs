//! Files removed while open: kept, as orphans, until released, then given
//! back; and after a power cut while they were kept, given back when the
//! filesystem is next opened, by rext4 or by Linux. Checked by Linux's
//! e2fsprogs, on the `files` image, as mkfs.ext4 makes ext4 today, with
//! its orphan file; with the old list instead, the orphan file taken off
//! by `tune2fs`; and without a journal, where nothing's listed.

mod common;

use rext4::{Clock, Error, Filesystem, Timestamp};

const NOW: i64 = 1_796_299_200;

fn clock() -> Clock {
    Box::new(|| Timestamp {
        seconds: NOW,
        nanoseconds: 0,
    })
}

/// `files`, without its orphan file, so orphans go in the old list.
fn listed() -> Vec<u8> {
    common::changed_by(
        "listed",
        &common::image("files"),
        &["tune2fs", "-O", "^orphan_file"],
    )
}

/// hello.txt held, then removed, and two more removed held, a folder and
/// a file replaced by a rename: each still read and written while held;
/// what's on the disk then, as a power cut would leave it; then each
/// released and given back. The free inodes counted at each step.
fn kept_and_given_back(name: &str, image: Vec<u8>, how: &str) {
    let mut image = image;
    let free = Filesystem::open(&image[..])
        .unwrap()
        .superblock()
        .free_inodes();
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let hello = filesystem.resolve(b"/hello.txt", true).unwrap().number();
    let numbers = filesystem.resolve(b"/numbers.txt", true).unwrap().number();
    let mut gone = filesystem
        .create_directory(&mut root, b"gone", 0o755, (0, 0))
        .unwrap();
    let gone_number = gone.number();
    for number in [hello, numbers, gone_number] {
        filesystem.hold(number);
    }
    filesystem.remove_file(&mut root, b"hello.txt").unwrap();
    let mut same = root.clone();
    filesystem
        .rename(&mut root, b"script.sh", &mut same, b"numbers.txt")
        .unwrap();
    root = same;
    filesystem.remove_directory(&mut root, b"gone").unwrap();

    // Still there, with no links, and written.
    let mut kept = filesystem.inode(hello).unwrap();
    assert_eq!(kept.links(), 0);
    assert_eq!(filesystem.read_file(&kept).unwrap(), b"Hello, ext4!\n");
    filesystem.write_at(&mut kept, 13, b"still here\n").unwrap();
    let kept = filesystem.inode(hello).unwrap();
    assert_eq!(
        filesystem.read_file(&kept).unwrap(),
        b"Hello, ext4!\nstill here\n"
    );
    assert_eq!(filesystem.inode(numbers).unwrap().links(), 0);
    // A folder removed takes nothing more.
    gone = filesystem.inode(gone_number).unwrap();
    assert_eq!(
        filesystem.create_file(&mut gone, b"x", 0o644, (0, 0)).err(),
        Some(Error::NotFound)
    );
    // Not freed while held: the folder made, and none given back.
    assert_eq!(filesystem.superblock().free_inodes(), free - 1);
    // The power cut, once those changes are committed.
    filesystem.sync().unwrap();
    let cut = filesystem.disk().to_vec();

    filesystem.release(hello).unwrap();
    assert!(filesystem.inode(hello).is_err(), "given back");
    assert_eq!(filesystem.superblock().free_inodes(), free);
    filesystem.release(numbers).unwrap();
    filesystem.release(gone_number).unwrap();
    assert_eq!(filesystem.superblock().free_inodes(), free + 2);
    filesystem.close().unwrap();
    common::fsck(&format!("{name}-released"), &image);
    let after = Filesystem::open(&image[..]).unwrap();
    assert_eq!(after.superblock().free_inodes(), free + 2);
    assert_eq!(after.superblock().last_orphan(), 0);

    // Given back by rext4, as it's opened again.
    let mut by_rext4 = cut.clone();
    Filesystem::open_to_write(&mut by_rext4[..], clock())
        .unwrap()
        .close()
        .unwrap();
    common::fsck(&format!("{name}-cut-rext4"), &by_rext4);
    let opened = Filesystem::open(&by_rext4[..]).unwrap();
    assert_eq!(opened.superblock().free_inodes(), free + 2);
    assert_eq!(opened.superblock().last_orphan(), 0);
    // And by Linux's e2fsck, as Linux's mount would, finding each listed,
    // as it reads the list `how`; nothing else to fix.
    let (by_linux, said) =
        common::changed_and_said(&format!("{name}-cut-linux"), &cut, &["e2fsck", "-fy"]);
    for number in [hello, numbers, gone_number] {
        assert!(
            said.contains(&format!("{how} {number} ")),
            "{name}: {number} not listed:\n{said}"
        );
    }
    assert!(!said.contains("Fix? yes"), "{name}: more to fix:\n{said}");
    common::fsck(&format!("{name}-cut-linux-after"), &by_linux);
    let linux = Filesystem::open(&by_linux[..]).unwrap();
    assert_eq!(linux.superblock().free_inodes(), free + 2);
}

#[test]
fn in_the_orphan_file() {
    kept_and_given_back(
        "orphan-file",
        common::image("files"),
        "Clearing orphaned inode",
    );
}

#[test]
fn in_the_list() {
    kept_and_given_back("orphan-list", listed(), "Clearing orphaned inode");
}

/// Without a journal, as Linux, nothing's listed: kept while held, given
/// back once released; closed with one still held, given back then.
#[test]
fn without_a_journal() {
    let mut image = common::image("plain");
    let free = Filesystem::open(&image[..])
        .unwrap()
        .superblock()
        .free_inodes();
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let hello = filesystem.resolve(b"/hello.txt", true).unwrap().number();
    let numbers = filesystem.resolve(b"/numbers.txt", true).unwrap().number();
    filesystem.hold(hello);
    filesystem.hold(hello);
    filesystem.hold(numbers);
    filesystem.remove_file(&mut root, b"hello.txt").unwrap();
    filesystem.remove_file(&mut root, b"numbers.txt").unwrap();
    assert_eq!(filesystem.superblock().last_orphan(), 0);
    filesystem.release(hello).unwrap();
    assert!(filesystem.inode(hello).is_ok(), "held once more");
    filesystem.release(hello).unwrap();
    assert!(filesystem.inode(hello).is_err(), "given back");
    filesystem.close().unwrap();
    common::fsck("orphan-unjournalled", &image);
    assert_eq!(
        Filesystem::open(&image[..])
            .unwrap()
            .superblock()
            .free_inodes(),
        free + 2
    );
}

/// A file held with another name left isn't an orphan: removing one
/// name leaves it, and releasing it changes nothing.
#[test]
fn held_with_a_name_left() {
    let mut image = common::image("files");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let mut hello = filesystem.resolve(b"/hello.txt", true).unwrap();
    filesystem
        .link(&mut root, b"again.txt", &mut hello)
        .unwrap();
    filesystem.hold(hello.number());
    filesystem.remove_file(&mut root, b"hello.txt").unwrap();
    filesystem.release(hello.number()).unwrap();
    filesystem.close().unwrap();
    common::fsck("orphan-linked", &image);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let again = filesystem.resolve(b"/again.txt", true).unwrap();
    assert_eq!(again.links(), 1);
    assert_eq!(filesystem.read_file(&again).unwrap(), b"Hello, ext4!\n");
}
