//! The test images' block groups, as rext4 reads their descriptors,
//! against what Linux's `dumpe2fs` said of them.

mod common;

use rext4::group::flags;
use rext4::{Error, Filesystem};

/// What `dumpe2fs` says of a group.
#[derive(Debug, Default, PartialEq)]
struct Said {
    checksum: Option<u16>,
    flags: u16,
    block_bitmap: u64,
    inode_bitmap: u64,
    inode_table: u64,
    free_blocks: u32,
    free_inodes: u32,
    directories: u32,
    unused_inodes: u32,
}

/// `dumpe2fs`'s groups, from lines such as these:
///
/// ```text
/// Group 1: (Blocks 8193-16384) csum 0xa9f4 [INODE_UNINIT, ITABLE_ZEROED]
///   Block bitmap at 259 (bg #0 + 258), csum 0xe635b20b
///   Inode bitmap at 263 (bg #0 + 262), csum 0x00000000
///   Inode table at 778-1289 (bg #0 + 777)
///   7935 free blocks, 2048 free inodes, 0 directories, 2048 unused inodes
/// ```
fn groups(text: &str) -> Vec<Said> {
    let mut groups = Vec::new();
    let number = |word: &str| word.trim_end_matches(',').parse::<u64>().unwrap();
    for line in text.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if line.starts_with("Group ") {
            let mut said = Said::default();
            if let Some(at) = words.iter().position(|&word| word == "csum") {
                let hex = words[at + 1].trim_start_matches("0x");
                said.checksum = Some(u16::from_str_radix(hex, 16).unwrap());
            }
            for (name, flag) in [
                ("INODE_UNINIT", flags::INODE_UNINIT),
                ("BLOCK_UNINIT", flags::BLOCK_UNINIT),
                ("ITABLE_ZEROED", flags::ITABLE_ZEROED),
            ] {
                if line.contains(name) {
                    said.flags |= flag;
                }
            }
            groups.push(said);
            continue;
        }
        let Some(said) = groups.last_mut() else {
            continue;
        };
        match words.as_slice() {
            ["Block", "bitmap", "at", at, ..] => said.block_bitmap = number(at),
            ["Inode", "bitmap", "at", at, ..] => said.inode_bitmap = number(at),
            ["Inode", "table", "at", range, ..] => {
                said.inode_table = number(range.split('-').next().unwrap())
            }
            [
                blocks,
                "free",
                "blocks,",
                inodes,
                "free",
                "inodes,",
                directories,
                rest @ ..,
            ] => {
                said.free_blocks = number(blocks) as u32;
                said.free_inodes = number(inodes) as u32;
                said.directories = number(directories) as u32;
                if let [_, unused, "unused", ..] = rest {
                    said.unused_inodes = number(unused) as u32;
                }
            }
            _ => {}
        }
    }
    groups
}

fn as_dumpe2fs_says(name: &str) {
    let image = common::image(name);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let said = groups(&common::said(name, ".groups.txt"));
    assert_eq!(said.len() as u32, filesystem.superblock().groups());
    for (number, said) in said.iter().enumerate() {
        let group = filesystem.group(number as u32).unwrap();
        let read = Said {
            checksum: said.checksum.map(|_| group.checksum()),
            flags: group.flags(),
            block_bitmap: group.block_bitmap(),
            inode_bitmap: group.inode_bitmap(),
            inode_table: group.inode_table(),
            free_blocks: group.free_blocks(),
            free_inodes: group.free_inodes(),
            directories: group.directories(),
            unused_inodes: group.unused_inodes(),
        };
        assert_eq!(&read, said, "{name}'s group {number}");
    }
    assert!(filesystem.group(said.len() as u32).is_none());
}

#[test]
fn blocks_of_4_kib() {
    as_dumpe2fs_says("4k");
}

#[test]
fn blocks_of_1_kib() {
    as_dumpe2fs_says("1k");
}

/// Four groups, the bitmaps and tables of all in the first, `flex_bg`.
#[test]
fn files() {
    as_dumpe2fs_says("files");
}

/// Four groups, 32-byte descriptors, CRC16 checksums.
#[test]
fn old() {
    as_dumpe2fs_says("old");
}

/// A descriptor changed, its checksum not: the filesystem isn't opened.
#[test]
fn descriptor_changed() {
    for name in ["files", "old"] {
        let mut image = common::image(name);
        // Group 1's free blocks, in the descriptors' block, after the
        // superblock's, 1 KiB blocks.
        let size = Filesystem::open(&image[..])
            .unwrap()
            .superblock()
            .descriptor_size() as usize;
        image[2048 + size + 0x0c] ^= 1;
        assert!(
            matches!(
                Filesystem::open(&image[..]),
                Err(Error::Checksum("a group descriptor"))
            ),
            "{name}"
        );
    }
}
