//! The test images' files, as rext4 reads them: their bytes, against
//! what `make.sh` put in; and where each block is, against what Linux's
//! `debugfs` said (`stat`'s list of extents, or of the block map).

mod common;

use rext4::{Error, Filesystem, Mapped};

/// What `make.sh` put in each file.
fn contents(path: &str) -> Vec<u8> {
    match path {
        "/hello.txt" => b"Hello, ext4!\n".to_vec(),
        "/script.sh" => b"#!/bin/sh\necho hi\n".to_vec(),
        "/folder/nested.txt" => b"Further down.\n".to_vec(),
        "/numbers.txt" => (1..=60000)
            .map(|n| format!("{n}\n"))
            .collect::<String>()
            .into(),
        // Twenty blocks, each its number, zero-padded, at every other
        // block: the ones between, holes.
        "/sparse" => (0..39)
            .flat_map(|block| match block % 2 {
                0 => format!("{:01024}", block / 2).into_bytes(),
                _ => vec![0; 1024],
            })
            .collect(),
        "/empty" => Vec::new(),
        "/link" => b"hello.txt".to_vec(),
        _ => panic!("{path}"),
    }
}

/// Each inode `debugfs` was asked about: its path, its number, and its
/// blocks' list, as `stat` shows them: `(0-11):4807-4818, (IND):4819`.
fn inodes(name: &str) -> Vec<(String, u32, Option<String>)> {
    common::said(name, ".inodes.txt")
        .split("== ")
        .filter(|said| !said.is_empty())
        .map(|said| {
            let path = said.lines().next().unwrap().to_string();
            let number = common::values(said)["Inode"].parse().unwrap();
            let mut lines = said.lines();
            lines.find(|line| *line == "EXTENTS:" || *line == "BLOCKS:");
            (
                path,
                number,
                lines
                    .next()
                    .filter(|list| !list.is_empty())
                    .map(String::from),
            )
        })
        .collect()
}

/// Each block of a list such as `(0-11):4807-4818, (IND):4819, (12):4820`,
/// and where it is: the tree's and the map's own blocks left out.
fn blocks(list: &str) -> Vec<(u32, u64)> {
    let mut blocks = Vec::new();
    for entry in list.split(", ") {
        let (file, disk) = entry.split_once(':').unwrap();
        let file = file.trim_start_matches('(').trim_end_matches(')');
        let Some(first) = file.split('-').next().unwrap().parse::<u32>().ok() else {
            continue; // ETB0, IND, DIND, TIND
        };
        let last = file
            .split('-')
            .nth(1)
            .map_or(first, |last| last.parse().unwrap());
        let start: u64 = disk.split('-').next().unwrap().parse().unwrap();
        for block in first..=last {
            blocks.push((block, start + u64::from(block - first)));
        }
    }
    blocks
}

fn as_made(name: &str) {
    let image = common::image(name);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    for (path, number, list) in inodes(name) {
        let inode = filesystem.inode(number).unwrap();
        if path.starts_with('/') && path != "/" && path != "/folder" {
            assert_eq!(
                filesystem.read_file(&inode).unwrap(),
                contents(&path),
                "{name}'s {path}"
            );
        }
        // The resize inode's list is cut short.
        let Some(list) = list.filter(|_| path != "<7>") else {
            continue;
        };
        for (block, start) in blocks(&list) {
            match filesystem.map(&inode, block).unwrap() {
                Mapped::Data { start: found, .. } => {
                    assert_eq!(found, start, "{name}'s {path}, block {block}")
                }
                other => panic!("{name}'s {path}, block {block}: {other:?}"),
            }
        }
    }
}

/// Today's ext4: extents; the sparse file's in a tree, with a block.
#[test]
fn extents() {
    as_made("files");
}

/// ext2 and 3's block maps: `numbers.txt` through two levels.
#[test]
fn block_maps() {
    as_made("old");
}

/// The sparse file's holes, as `map` says them.
#[test]
fn holes() {
    for name in ["files", "old"] {
        let image = common::image(name);
        let filesystem = Filesystem::open(&image[..]).unwrap();
        let (_, number, _) = inodes(name)
            .into_iter()
            .find(|(path, ..)| path == "/sparse")
            .unwrap();
        let inode = filesystem.inode(number).unwrap();
        for block in (1..39).step_by(2) {
            assert_eq!(
                filesystem.map(&inode, block).unwrap(),
                Mapped::Hole { blocks: 1 },
                "{name}, block {block}"
            );
        }
        // Past the last extent: a hole to the end, with extents; a block
        // at a time, with block maps.
        let past = filesystem.map(&inode, 39).unwrap();
        assert!(
            matches!(past, Mapped::Hole { blocks } if blocks >= 1),
            "{name}"
        );
    }
}

/// Pieces of a file, from anywhere, and past its end.
#[test]
fn pieces() {
    for name in ["files", "old"] {
        let image = common::image(name);
        let filesystem = Filesystem::open(&image[..]).unwrap();
        let (_, number, _) = inodes(name)
            .into_iter()
            .find(|(path, ..)| path == "/numbers.txt")
            .unwrap();
        let inode = filesystem.inode(number).unwrap();
        let whole = contents("/numbers.txt");
        let mut buffer = vec![0; 5000];
        for offset in [0, 1, 1000, 1023, 1024, 12 * 1024 - 7, 268 * 1024 - 1] {
            let read = filesystem.read_at(&inode, offset, &mut buffer).unwrap();
            assert_eq!(read, 5000);
            assert_eq!(
                buffer,
                whole[offset as usize..offset as usize + 5000],
                "{name}, {offset}"
            );
        }
        let near_end = whole.len() as u64 - 100;
        assert_eq!(
            filesystem.read_at(&inode, near_end, &mut buffer).unwrap(),
            100
        );
        assert_eq!(buffer[..100], whole[near_end as usize..]);
        assert_eq!(
            filesystem
                .read_at(&inode, whole.len() as u64, &mut buffer)
                .unwrap(),
            0
        );
        assert_eq!(
            filesystem.read_at(&inode, u64::MAX, &mut buffer).unwrap(),
            0
        );
    }
}

/// The sparse file's tree's block changed, its checksum not.
#[test]
fn tree_block_changed() {
    let mut image = common::image("files");
    let (_, number, list) = inodes("files")
        .into_iter()
        .find(|(path, ..)| path == "/sparse")
        .unwrap();
    let list = list.unwrap();
    let tree: usize = list
        .split(", ")
        .find_map(|entry| entry.strip_prefix("(ETB0):"))
        .unwrap()
        .parse()
        .unwrap();
    // Its first extent's start, 1 KiB blocks.
    image[tree * 1024 + 12 + 8] ^= 1;
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let inode = filesystem.inode(number).unwrap();
    assert!(matches!(
        filesystem.read_file(&inode),
        Err(Error::Checksum("an extent tree's block"))
    ));
}
