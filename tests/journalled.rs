//! Writing through the journal, on the `files` image, as mkfs.ext4 makes
//! ext4 today: what's written, checked by Linux's e2fsprogs; and power
//! cut at every moment of a series of changes, the journal replayed by
//! rext4 and by Linux, the filesystem whole each time, each change made
//! all or not at all; many changes in one transaction, as Linux gathers
//! them, committed when they're due or asked to be.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use rext4::{Clock, Disk, Filesystem, Timestamp, Writable};

const NOW: i64 = 1_796_299_200;

fn clock() -> Clock {
    Box::new(|| Timestamp {
        seconds: NOW,
        nanoseconds: 0,
    })
}

/// Changes of every kind, through the journal: Linux reads them all,
/// `fsck.ext4` finds nothing wrong, and the journal is left empty, the
/// filesystem not needing recovery.
#[test]
fn written_through() {
    let mut image = common::image("files");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    assert!(filesystem.superblock().needs_recovery(), "while open");
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let mut made = filesystem
        .create_directory(&mut root, b"made", 0o755, (0, 0))
        .unwrap();
    let mut file = filesystem
        .create_file(&mut made, b"data", 0o644, (0, 0))
        .unwrap();
    let data: Vec<u8> = (0..100_000).map(|i| (i % 253) as u8).collect();
    filesystem.write_at(&mut file, 0, &data).unwrap();
    filesystem
        .create_symlink(&mut made, b"link", b"data", (0, 0))
        .unwrap();
    let mut big = filesystem.resolve(b"/big", true).unwrap();
    for n in 0..500 {
        filesystem
            .create_file(
                &mut big,
                format!("journalled-{n:04}").as_bytes(),
                0o644,
                (0, 0),
            )
            .unwrap();
    }
    filesystem.remove_file(&mut root, b"numbers.txt").unwrap();
    let mut other = root.clone();
    filesystem
        .rename(&mut root, b"hello.txt", &mut other, b"greeting.txt")
        .unwrap();
    let mut root = other;
    let mut hello = filesystem.resolve(b"/greeting.txt", true).unwrap();
    filesystem.link(&mut made, b"hello", &mut hello).unwrap();
    let mut sparse = filesystem.resolve(b"/sparse", true).unwrap();
    filesystem.set_len(&mut sparse, 5000).unwrap();
    filesystem
        .rename(&mut root, b"folder", &mut made, b"folder")
        .unwrap();
    filesystem.close().unwrap();

    common::fsck("written-through", &image);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    assert!(!filesystem.superblock().needs_recovery());
    assert_eq!(filesystem.journal().unwrap().unwrap().start(), 0);
    for (path, expected) in [
        ("/made/data", &data[..]),
        ("/made/hello", b"Hello, ext4!\n"),
        ("/made/folder/nested.txt", b"Further down.\n"),
    ] {
        let inode = filesystem.resolve(path.as_bytes(), true).unwrap();
        assert_eq!(filesystem.read_file(&inode).unwrap(), expected, "{path}");
        assert!(
            common::debugfs("written-through", &image, &format!("cat {path}")) == expected,
            "{path}"
        );
    }
}

/// The power going: what a disk does, an image in memory, until it's
/// cut, after so many writes; then nothing more is written.
struct Cut {
    image: Vec<u8>,
    left: Option<usize>,
    writes: usize,
}

#[derive(Debug, PartialEq)]
struct PowerCut;

impl Disk for Cut {
    type Error = PowerCut;

    fn read(&self, offset: u64, buffer: &mut [u8]) -> Result<(), PowerCut> {
        let start = offset as usize;
        buffer.copy_from_slice(&self.image[start..start + buffer.len()]);
        Ok(())
    }
}

impl Writable for Cut {
    fn write(&mut self, offset: u64, data: &[u8]) -> Result<(), PowerCut> {
        if self.left == Some(0) {
            return Err(PowerCut);
        }
        self.left = self.left.map(|left| left - 1);
        self.writes += 1;
        let start = offset as usize;
        self.image[start..start + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), PowerCut> {
        Ok(())
    }
}

/// A series of changes, on `disk`, until the power goes: a file made and
/// written, one renamed into a folder, one removed, a folder made.
fn changes(disk: &mut Cut) -> Result<(), rext4::Error<PowerCut>> {
    let mut filesystem = Filesystem::open_to_write(disk, clock())?;
    let mut root = filesystem.resolve(b"/", true)?;
    let mut folder = filesystem.resolve(b"/folder", true)?;
    let mut new = filesystem.create_file(&mut folder, b"new.txt", 0o644, (0, 0))?;
    filesystem.write_at(&mut new, 0, &[b'n'; 3000])?;
    filesystem.rename(&mut root, b"hello.txt", &mut folder, b"hello.txt")?;
    // Those committed together; the rest in another transaction.
    filesystem.sync()?;
    filesystem.remove_file(&mut root, b"numbers.txt")?;
    filesystem.create_directory(&mut root, b"made", 0o755, (0, 0))?;
    filesystem.close()?;
    Ok(())
}

/// The power cut at moments all through `changes`: after each, the
/// journal replayed, by rext4 and by Linux's e2fsck, and `fsck.ext4` finds the
/// filesystem whole; hello.txt in one place, never both or neither; the
/// new file there with all its data, or not at all.
#[test]
fn power_cut() {
    let mut whole = Cut {
        image: common::image("files"),
        left: None,
        writes: 0,
    };
    changes(&mut whole).unwrap();
    let total = whole.writes;
    let mut cuts: Vec<usize> = (0..total).step_by((total / 24).max(1)).collect();
    cuts.extend([1, 2, total / 2, total - 2, total - 1]);
    cuts.sort();
    cuts.dedup();
    for cut in cuts {
        let mut disk = Cut {
            image: common::image("files"),
            left: Some(cut),
            writes: 0,
        };
        assert_eq!(
            changes(&mut disk).err(),
            Some(rext4::Error::Disk(PowerCut)),
            "cut at {cut}"
        );
        let name = format!("power-cut-{cut}");
        // Linux's replay, as e2fsck does it before it checks anything.
        let linux = common::changed_by(
            &format!("{name}-linux"),
            &disk.image,
            &["e2fsck", "-p", "-E", "journal_only"],
        );
        common::fsck(&format!("{name}-linux"), &linux);
        let mut ours = disk.image;
        Filesystem::recover(&mut ours[..]).unwrap();
        common::fsck(&name, &ours);
        let filesystem = Filesystem::open(&ours[..]).unwrap();
        let there = |path: &[u8]| filesystem.resolve(path, true).is_ok();
        assert!(
            there(b"/hello.txt") != there(b"/folder/hello.txt"),
            "cut at {cut}: hello.txt"
        );
        if let Ok(new) = filesystem.resolve(b"/folder/new.txt", true) {
            let data = filesystem.read_file(&new).unwrap();
            assert!(
                data.is_empty() || data == [b'n'; 3000],
                "cut at {cut}: new.txt, {} bytes",
                data.len()
            );
        }
    }
}

/// A clock that moves only when told: `seconds` after `NOW`.
fn moving_clock(seconds: &Arc<AtomicI64>) -> Clock {
    let seconds = seconds.clone();
    Box::new(move || Timestamp {
        seconds: NOW + seconds.load(Ordering::Relaxed),
        nanoseconds: 0,
    })
}

/// What's on the disk itself, committed, not what rext4 has in memory:
/// whether `path` is there.
fn on_disk(image: &[u8], path: &[u8]) -> bool {
    let mut copy = image.to_vec();
    Filesystem::recover(&mut copy[..]).unwrap();
    let filesystem = Filesystem::open(&copy[..]).unwrap();
    filesystem.resolve(path, true).is_ok()
}

/// Many changes in one transaction: a block changed by each, the bitmap,
/// the folder's, the inode table's, written once for all. A hundred
/// files made: far fewer writes than with each change committed alone.
#[test]
fn gathered() {
    let writes = |each: bool| {
        let mut disk = Cut {
            image: common::image("files"),
            left: None,
            writes: 0,
        };
        let mut filesystem = Filesystem::open_to_write(&mut disk, clock()).unwrap();
        let mut folder = filesystem.resolve(b"/folder", true).unwrap();
        for n in 0..100 {
            let mut file = filesystem
                .create_file(&mut folder, format!("{n}").as_bytes(), 0o644, (0, 0))
                .unwrap();
            filesystem.write_at(&mut file, 0, b"x\n").unwrap();
            if each {
                filesystem.sync().unwrap();
            }
        }
        filesystem.close().unwrap();
        common::fsck(&format!("gathered-{each}"), &disk.image);
        disk.writes
    };
    let (gathered, alone) = (writes(false), writes(true));
    assert!(
        gathered * 10 < alone,
        "{gathered} writes gathered, {alone} alone"
    );
}

/// Committed once 5 seconds old, as Linux's ext4: the change before then
/// only in memory, on the disk after the next change, or `commit_if_due`.
#[test]
fn committed_when_due() {
    let seconds = Arc::new(AtomicI64::new(0));
    let mut image = common::image("files");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], moving_clock(&seconds)).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    filesystem
        .create_file(&mut root, b"first", 0o644, (0, 0))
        .unwrap();
    assert!(filesystem.uncommitted());
    assert!(
        filesystem.resolve(b"/first", true).is_ok(),
        "seen while open"
    );
    assert!(!on_disk(filesystem.disk(), b"/first"));
    seconds.store(4, Ordering::Relaxed);
    filesystem.commit_if_due().unwrap();
    assert!(!on_disk(filesystem.disk(), b"/first"), "at 4 seconds");
    seconds.store(5, Ordering::Relaxed);
    filesystem
        .create_file(&mut root, b"second", 0o644, (0, 0))
        .unwrap();
    assert!(!filesystem.uncommitted());
    assert!(on_disk(filesystem.disk(), b"/first"), "at 5 seconds");
    assert!(on_disk(filesystem.disk(), b"/second"));
    filesystem
        .create_file(&mut root, b"third", 0o644, (0, 0))
        .unwrap();
    seconds.store(10, Ordering::Relaxed);
    filesystem.commit_if_due().unwrap();
    assert!(on_disk(filesystem.disk(), b"/third"), "on a timer");
    filesystem.close().unwrap();
    common::fsck("committed-when-due", &image);
}

/// Blocks given back aren't taken again before the transaction that gave
/// them back is committed: a new file's data, written straight to its
/// place, doesn't land on the removed file's, which, if the power goes
/// first, is still there. On a full disk, where they're the only free
/// ones: the removal committed first, then the write, as Linux's.
#[test]
fn given_back_kept() {
    let mut image = common::image("files");
    let numbers = {
        let filesystem = Filesystem::open(&image[..]).unwrap();
        let inode = filesystem.resolve(b"/numbers.txt", true).unwrap();
        filesystem.read_file(&inode).unwrap()
    };
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    // The disk filled, and that committed.
    let mut filler = filesystem
        .create_file(&mut root, b"filler", 0o644, (0, 0))
        .unwrap();
    // A block at a time, so the last write fails whole.
    let block = vec![b'f'; filesystem.superblock().block_size() as usize];
    let mut at = 0;
    while filesystem.write_at(&mut filler, at, &block).is_ok() {
        at += block.len() as u64;
    }
    filesystem.sync().unwrap();
    let mut empty = filesystem
        .create_file(&mut root, b"one-more", 0o644, (0, 0))
        .unwrap();
    assert_eq!(
        filesystem.write_at(&mut empty, 0, &[b'e'; 4096]).err(),
        Some(rext4::Error::NoSpace),
        "full"
    );
    filesystem.remove_file(&mut root, b"numbers.txt").unwrap();
    let mut file = filesystem
        .create_file(&mut root, b"new", 0o644, (0, 0))
        .unwrap();
    assert!(filesystem.uncommitted());
    filesystem.write_at(&mut file, 0, b"new").unwrap();
    // The power cut: nothing more written.
    drop(filesystem);
    Filesystem::recover(&mut image[..]).unwrap();
    common::fsck("given-back-kept", &image);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    if let Ok(inode) = filesystem.resolve(b"/numbers.txt", true) {
        assert!(
            filesystem.read_file(&inode).unwrap() == numbers,
            "numbers.txt"
        );
    }
    // Here, the removal committed to make room for the write, the new
    // file with it; the write itself not yet.
    assert!(filesystem.resolve(b"/numbers.txt", true).is_err());
    let new = filesystem.resolve(b"/new", true).unwrap();
    let data = filesystem.read_file(&new).unwrap();
    assert!(data.is_empty() || data == b"new", "{data:?}");
}

/// A write that runs out of space partway keeps what it wrote, and says
/// how much, as Linux's `write` returns fewer bytes; the next, with none
/// left, `NoSpace`. No block taken and left unused: `fsck.ext4` clean.
#[test]
fn space_running_out() {
    let mut image = common::image("files");
    let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
    let mut root = filesystem.resolve(b"/", true).unwrap();
    let mut filler = filesystem
        .create_file(&mut root, b"filler", 0o644, (0, 0))
        .unwrap();
    let chunk: Vec<u8> = (0..1 << 20).map(|i| (i % 251) as u8).collect();
    let mut at = 0;
    let mut short = false;
    loop {
        match filesystem.write_at(&mut filler, at, &chunk) {
            Ok(written) => {
                short |= written < chunk.len();
                at += written as u64;
            }
            Err(rext4::Error::NoSpace) => break,
            Err(error) => panic!("{error:?}"),
        }
    }
    assert!(short, "a write cut short");
    assert_eq!(filler.size(), at);
    filesystem.close().unwrap();
    common::fsck("space-running-out", &image);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let inode = filesystem.resolve(b"/filler", true).unwrap();
    let data = filesystem.read_file(&inode).unwrap();
    assert_eq!(data.len() as u64, at);
    assert!(
        data.chunks(1 << 20)
            .all(|piece| piece == &chunk[..piece.len()]),
        "what was written read back"
    );
}
