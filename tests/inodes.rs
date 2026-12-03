//! The test images' inodes, as rext4 reads them, against what Linux's
//! `debugfs` said of them (`stat`).

mod common;

use rext4::{Error, Filesystem, Inode, Kind, Timestamp};

/// `debugfs`'s name for a kind of file.
fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Fifo => "FIFO",
        Kind::CharacterDevice => "character",
        Kind::Directory => "directory",
        Kind::BlockDevice => "block",
        Kind::Regular => "regular",
        Kind::Symlink => "symlink",
        Kind::Socket => "socket",
    }
}

/// A time as `debugfs` shows it, `0x692c39f0:00000000`: its 32 bits, then
/// its extra bits.
fn time(said: &str) -> Timestamp {
    let (base, extra) = said.trim_start_matches("0x").split_once(':').unwrap();
    Timestamp::decode(
        u32::from_str_radix(base, 16).unwrap(),
        Some(u32::from_str_radix(extra, 16).unwrap()),
    )
}

fn check(inode: &Inode, said: &str) {
    let values = common::values(said);
    let number = |key: &str| values[key].parse::<u64>().unwrap();
    let path = said.lines().next().unwrap();
    assert_eq!(u64::from(inode.number()), number("Inode"), "{path}");
    assert_eq!(kind_name(inode.kind().unwrap()), values["Type"], "{path}");
    assert_eq!(
        inode.permissions(),
        u16::from_str_radix(&values["Mode"], 8).unwrap(),
        "{path}"
    );
    assert_eq!(
        inode.flags(),
        u32::from_str_radix(values["Flags"].trim_start_matches("0x"), 16).unwrap(),
        "{path}"
    );
    assert_eq!(
        u64::from(inode.generation()),
        number("Generation"),
        "{path}"
    );
    assert_eq!(u64::from(inode.uid()), number("User"), "{path}");
    assert_eq!(u64::from(inode.gid()), number("Group"), "{path}");
    assert_eq!(inode.size(), number("Size"), "{path}");
    assert_eq!(inode.attributes_block(), number("ACL"), "{path}");
    assert_eq!(u64::from(inode.links()), number("Links"), "{path}");
    assert_eq!(inode.sectors(), number("Blockcount"), "{path}");
    assert_eq!(inode.changed(), time(&values["ctime"]), "{path}");
    assert_eq!(inode.accessed(), time(&values["atime"]), "{path}");
    assert_eq!(inode.modified(), time(&values["mtime"]), "{path}");
    assert_eq!(inode.created(), Some(time(&values["crtime"])), "{path}");
    if let Some(target) = values.get("dest") {
        let size = inode.size() as usize;
        assert_eq!(
            format!(
                "\"{}\"",
                std::str::from_utf8(&inode.block_area()[..size]).unwrap()
            ),
            *target,
            "{path}"
        );
    }
}

fn as_debugfs_says(name: &str) {
    let image = common::image(name);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let said = common::said(name, ".inodes.txt");
    let mut checked = 0;
    for said in said.split("== ").filter(|said| !said.is_empty()) {
        let number = common::values(said)["Inode"].parse().unwrap();
        check(&filesystem.inode(number).unwrap(), said);
        checked += 1;
    }
    assert_eq!(checked, 10);
}

/// Today's ext4: inode checksums, CRC32C.
#[test]
fn files() {
    as_debugfs_says("files");
}

/// Without `metadata_csum`.
#[test]
fn old() {
    as_debugfs_says("old");
}

/// The root folder, by its number.
#[test]
fn root() {
    let image = common::image("files");
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let root = filesystem.inode(rext4::inode::ROOT).unwrap();
    assert_eq!(root.kind(), Some(Kind::Directory));
    assert_eq!(root.permissions(), 0o755);
}

/// Inodes that aren't: 0, past the last, never used. Inode 9, kept for
/// the filesystem but unused: all zeros in the old image; in today's,
/// mkfs.ext4 gave it a checksum and times, but no mode and no links, so
/// it reads as deleted, as Linux's `__ext4_iget` takes it. And one in
/// group 1, none of whose inodes was used.
#[test]
fn not_inodes() {
    for (name, nine) in [("files", "a deleted inode"), ("old", "an unused inode")] {
        let image = common::image(name);
        let filesystem = Filesystem::open(&image[..]).unwrap();
        let inodes = filesystem.superblock().inodes();
        for (number, why) in [
            (0, "an inode number"),
            (inodes + 1, "an inode number"),
            (9, nine),
            (3000, "an unused inode"),
        ] {
            assert!(
                matches!(filesystem.inode(number), Err(Error::Corrupt(said)) if said == why),
                "{name}'s inode {number}"
            );
        }
    }
}

/// An inode changed, its checksum not.
#[test]
fn inode_changed() {
    let mut image = common::image("files");
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let superblock = filesystem.superblock();
    let table = filesystem.group(0).unwrap().inode_table();
    let at = (table * u64::from(superblock.block_size())
        + u64::from(rext4::inode::ROOT - 1) * u64::from(superblock.inode_size()))
        as usize;
    image[at] ^= 1; // its mode
    let filesystem = Filesystem::open(&image[..]).unwrap();
    assert!(matches!(
        filesystem.inode(rext4::inode::ROOT),
        Err(Error::Checksum("an inode"))
    ));
}
