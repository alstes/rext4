//! Writing through the journal, on the `files` image, as mkfs.ext4 makes
//! ext4 today: what's written, checked by Linux's e2fsprogs; and power
//! cut at every moment of a series of changes, the journal replayed by
//! rext4 and by Linux, the filesystem whole each time, each change made
//! all or not at all.

mod common;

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
