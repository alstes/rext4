//! The test images' folders, as rext4 reads them: their entries, against
//! Linux's `debugfs`; names found, through the big folder's index; paths
//! resolved, through symbolic links; and directory hashes, against
//! `debugfs`'s `dx_hash`.

mod common;

use rext4::hash::{self, Algorithm};
use rext4::{Error, Filesystem, Kind};

/// The big folder's names, as `make.sh` made them.
fn big_names() -> Vec<Vec<u8>> {
    (1..=3000)
        .map(|n| format!("a-rather-long-name-for-file-number-{n:04}").into_bytes())
        .collect()
}

/// A UUID's bytes, as words, little-endian, as the superblock keeps its
/// hash seed.
fn seed(uuid: &str) -> [u32; 4] {
    let hex: String = uuid.chars().filter(|c| *c != '-').collect();
    let bytes: Vec<u8> = (0..16)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    [0, 1, 2, 3].map(|i| u32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap()))
}

/// Each line of `hashes.txt`: `half_md4 SEED Hash of NAME is 0x… (minor
/// 0x…)`, the unsigned algorithms as `HASHALG_3`, 4 and 5.
#[test]
fn hashes_as_debugfs_says() {
    let said = common::said("hashes", ".txt");
    let mut checked = 0;
    for line in said.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (algorithm, unsigned) = match words[0] {
            "legacy" => (Algorithm::Legacy, false),
            "half_md4" => (Algorithm::HalfMd4, false),
            "tea" => (Algorithm::Tea, false),
            "HASHALG_3" => (Algorithm::Legacy, true),
            "HASHALG_4" => (Algorithm::HalfMd4, true),
            "HASHALG_5" => (Algorithm::Tea, true),
            other => panic!("{other}"),
        };
        let name = words[4];
        let hex = |word: &str| {
            u32::from_str_radix(
                word.trim_start_matches("(minor ")
                    .trim_start_matches("0x")
                    .trim_end_matches(')'),
                16,
            )
            .unwrap()
        };
        let expected = (hex(words[6]), hex(words[8]));
        assert_eq!(
            hash::hash(algorithm, unsigned, seed(words[1]), name.as_bytes()),
            expected,
            "{line}"
        );
        checked += 1;
    }
    assert_eq!(checked, 48);
}

/// The seed the images were made with, as the superblock has it.
#[test]
fn seed_as_made() {
    let image = common::image("files");
    let filesystem = Filesystem::open(&image[..]).unwrap();
    assert_eq!(
        filesystem.superblock().hash_seed(),
        seed("5e6d7c8b-0a1b-4c2d-9e3f-405162738495")
    );
    assert!(!filesystem.superblock().unsigned_hash());
}

/// An entry, as `debugfs` lists it: its inode, its mode, its name.
type Listed = (u32, u32, Vec<u8>);

/// `debugfs`'s `ls -p`, by folder: each entry's inode, mode and name,
/// from lines such as `/3016/040755/1000/1000/folder//`.
fn listings(name: &str) -> Vec<(String, Vec<Listed>)> {
    common::said(name, ".folders.txt")
        .split("== ")
        .filter(|said| !said.is_empty())
        .map(|said| {
            let mut lines = said.lines();
            let folder = lines.next().unwrap().to_string();
            let mut entries: Vec<Listed> = lines
                .filter(|line| !line.is_empty())
                .map(|line| {
                    let fields: Vec<&str> = line.split('/').collect();
                    (
                        fields[1].parse().unwrap(),
                        u32::from_str_radix(fields[2], 8).unwrap(),
                        fields[5].as_bytes().to_vec(),
                    )
                })
                .collect();
            entries.sort();
            (folder, entries)
        })
        .collect()
}

fn kind_of_mode(mode: u32) -> Kind {
    match mode & 0o170000 {
        0o040000 => Kind::Directory,
        0o100000 => Kind::Regular,
        0o120000 => Kind::Symlink,
        other => panic!("{other:o}"),
    }
}

fn folders_as_debugfs_says(name: &str) {
    let image = common::image(name);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    for (folder, said) in listings(name) {
        let inode = filesystem.resolve(folder.as_bytes(), true).unwrap();
        let mut read: Vec<Listed> = filesystem
            .read_dir(&inode)
            .unwrap()
            .into_iter()
            .map(|entry| {
                let mode = said
                    .iter()
                    .find(|(inode, ..)| *inode == entry.inode)
                    .map_or(0, |(_, mode, _)| *mode);
                assert_eq!(entry.kind, Some(kind_of_mode(mode)), "{name}'s {folder}");
                (entry.inode, mode, entry.name)
            })
            .collect();
        read.sort();
        assert_eq!(read, said, "{name}'s {folder}");
    }
}

#[test]
fn folders() {
    folders_as_debugfs_says("files");
}

#[test]
fn old_folders() {
    folders_as_debugfs_says("old");
}

/// The big folder, hashed, two levels: each name found through its
/// index, as its listing has it; names it hasn't, not found.
fn big(name: &str) {
    let image = common::image(name);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let folder = filesystem.resolve(b"/big", true).unwrap();
    assert_ne!(
        folder.flags() & rext4::inode::flags::INDEX,
        0,
        "{name}: not hashed"
    );
    // How many levels of index below the root, in its information.
    let mut levels = [0];
    filesystem.read_at(&folder, 0x1e, &mut levels).unwrap();
    assert_eq!(levels, [1], "{name}");
    let listing = filesystem.read_dir(&folder).unwrap();
    let mut names: Vec<Vec<u8>> = listing.iter().map(|entry| entry.name.clone()).collect();
    names.sort();
    let mut expected = big_names();
    expected.extend([b".".to_vec(), b"..".to_vec()]);
    expected.sort();
    assert_eq!(names, expected, "{name}");
    for entry in &listing {
        assert_eq!(
            filesystem.find(&folder, &entry.name).unwrap().as_ref(),
            Some(entry),
            "{name}: {}",
            String::from_utf8_lossy(&entry.name)
        );
    }
    for missing in [
        &b"a-rather-long-name-for-file-number-3001"[..],
        b"a-rather-long-name-for-file-number-0000",
        b"nope",
        b"",
    ] {
        assert_eq!(filesystem.find(&folder, missing).unwrap(), None, "{name}");
    }
}

#[test]
fn big_folder() {
    big("files");
}

#[test]
fn old_big_folder() {
    big("old");
}

/// Paths, through symbolic links of each kind.
fn paths(name: &str) {
    let image = common::image(name);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let hello = filesystem.resolve(b"/hello.txt", true).unwrap();
    let nested = filesystem.resolve(b"/folder/nested.txt", true).unwrap();
    let number = |path: &[u8], follow| filesystem.resolve(path, follow).map(|inode| inode.number());
    for (path, inode) in [
        (&b"folder/nested.txt"[..], nested.number()),
        (b"//folder///nested.txt", nested.number()),
        (b"/./folder/../folder/nested.txt", nested.number()),
        (b"/folder/up", hello.number()),
        (b"/absolute", nested.number()),
        (b"/folder-link/nested.txt", nested.number()),
        (b"/folder-link/up", hello.number()),
        (b"/long", nested.number()),
        (b"/link", hello.number()),
        (b"/", rext4::inode::ROOT),
        (b"", rext4::inode::ROOT),
        (b"/..", rext4::inode::ROOT),
    ] {
        assert_eq!(
            number(path, true),
            Ok(inode),
            "{name}: {}",
            String::from_utf8_lossy(path)
        );
    }
    // Not followed, the last: the link itself.
    let link = filesystem.resolve(b"/link", false).unwrap();
    assert_eq!(link.kind(), Some(Kind::Symlink));
    assert_eq!(filesystem.read_link(&link).unwrap(), b"hello.txt");
    let long = filesystem.resolve(b"/long", false).unwrap();
    assert_eq!(
        filesystem.read_link(&long).unwrap(),
        b"folder/../folder/./../folder/../folder/../folder/../folder/nested.txt"
    );
    // A link to a folder, not followed, unless the path ends in `/`.
    assert_eq!(
        filesystem.resolve(b"/folder-link", false).unwrap().kind(),
        Some(Kind::Symlink)
    );
    assert_eq!(
        filesystem.resolve(b"/folder-link/", false).unwrap().kind(),
        Some(Kind::Directory)
    );
    for (path, error) in [
        (&b"/nope"[..], Error::NotFound),
        (b"/folder/nope", Error::NotFound),
        (b"/hello.txt/x", Error::NotDirectory),
        (b"/hello.txt/", Error::NotDirectory),
        (b"/loop-a", Error::Loop),
    ] {
        assert_eq!(
            number(path, true),
            Err(error),
            "{name}: {}",
            String::from_utf8_lossy(path)
        );
    }
}

#[test]
fn files_paths() {
    paths("files");
}

#[test]
fn old_paths() {
    paths("old");
}

/// The big folder's index changed, its checksum not.
#[test]
fn index_changed() {
    let mut image = common::image("files");
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let folder = filesystem.resolve(b"/big", true).unwrap();
    let rext4::Mapped::Data { start, .. } = filesystem.map(&folder, 0).unwrap() else {
        panic!("a hole");
    };
    // The index's first entry's block, after `.`, `..`, its information,
    // its room and count, 1 KiB blocks.
    image[start as usize * 1024 + 0x24] ^= 1;
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let folder = filesystem.resolve(b"/big", true).unwrap();
    assert_eq!(
        filesystem.find(&folder, b"a-rather-long-name-for-file-number-0001"),
        Err(Error::Checksum("a folder's index"))
    );
}

/// The index is what's used, not all the blocks: in the old image, whose
/// index has no checksum, its root's second entry's hash made 0, so every
/// name is looked for under it, and those under the first aren't found;
/// read block by block, all would be.
#[test]
fn index_used() {
    let mut image = common::image("old");
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let folder = filesystem.resolve(b"/big", true).unwrap();
    let rext4::Mapped::Data { start, .. } = filesystem.map(&folder, 0).unwrap() else {
        panic!("a hole");
    };
    // The second entry's hash: after `.`, `..`, the information (0x20),
    // and the first entry, 8 bytes.
    let at = start as usize * 1024 + 0x20 + 8;
    image[at..at + 4].copy_from_slice(&[0; 4]);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let folder = filesystem.resolve(b"/big", true).unwrap();
    let found = big_names()
        .iter()
        .filter(|name| filesystem.find(&folder, name).unwrap().is_some())
        .count();
    assert!(found > 0 && found < 3000, "{found} found");
    // Listed block by block, all are still there.
    assert_eq!(filesystem.read_dir(&folder).unwrap().len(), 3002);
}
