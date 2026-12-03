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
