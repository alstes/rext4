//! The test images' superblocks, as rext4 reads them, against what
//! Linux's `dumpe2fs -h` said of them when they were made
//! (`tests/images/make.sh`).

mod common;

use std::collections::HashMap;

use rext4::Superblock;

/// An image, unpacked, and what `dumpe2fs -h` said of it, by name.
fn image(name: &str) -> (Vec<u8>, HashMap<String, String>) {
    let said = common::said(name, ".txt")
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.to_string(), value.trim().to_string()))
        .collect();
    (common::image(name), said)
}

fn uuid(bytes: [u8; 16]) -> String {
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn as_dumpe2fs_says(name: &str) {
    let (image, said) = image(name);
    let superblock = Superblock::read(&image[..]).unwrap();
    let number = |key: &str| said[key].parse::<u64>().unwrap();
    assert_eq!(u64::from(superblock.inodes()), number("Inode count"));
    assert_eq!(superblock.blocks(), number("Block count"));
    assert_eq!(superblock.reserved_blocks(), number("Reserved block count"));
    assert_eq!(superblock.free_blocks(), number("Free blocks"));
    assert_eq!(u64::from(superblock.free_inodes()), number("Free inodes"));
    assert_eq!(
        u64::from(superblock.first_data_block()),
        number("First block")
    );
    assert_eq!(u64::from(superblock.block_size()), number("Block size"));
    // Not said without 64-bit block numbers: 32 bytes then.
    let descriptor_size = said
        .get("Group descriptor size")
        .map_or(32, |size| size.parse().unwrap());
    assert_eq!(superblock.descriptor_size(), descriptor_size);
    assert_eq!(
        u64::from(superblock.blocks_per_group()),
        number("Blocks per group")
    );
    assert_eq!(
        u64::from(superblock.inodes_per_group()),
        number("Inodes per group")
    );
    assert_eq!(u64::from(superblock.inode_size()), number("Inode size"));
    assert_eq!(u64::from(superblock.first_inode()), number("First inode"));
    assert_eq!(
        superblock.journal_inode().map(u64::from),
        Some(number("Journal inode"))
    );
    assert_eq!(
        superblock.features().to_string(),
        said["Filesystem features"]
    );
    assert_eq!(
        superblock.label(),
        said["Filesystem volume name"].as_bytes()
    );
    assert_eq!(uuid(superblock.uuid()), said["Filesystem UUID"]);
    // Said only with metadata_csum.
    if let Some(seed) = said.get("Checksum seed") {
        assert_eq!(format!("{:#010x}", superblock.checksum_seed()), *seed);
    }
    assert_eq!(
        superblock.has_metadata_checksums(),
        said["Filesystem features"].contains("metadata_csum")
    );
    assert_eq!(superblock.clean(), said["Filesystem state"] == "clean");
    assert!(!superblock.needs_recovery());
}

/// 4 KiB blocks, the superblock inside block 0.
#[test]
fn blocks_of_4_kib() {
    as_dumpe2fs_says("4k");
}

/// 1 KiB blocks, the superblock block 1, after the boot block.
#[test]
fn blocks_of_1_kib() {
    as_dumpe2fs_says("1k");
}

/// With files, in four groups.
#[test]
fn files() {
    as_dumpe2fs_says("files");
}

/// As ext4 was before `metadata_csum`.
#[test]
fn old() {
    as_dumpe2fs_says("old");
}

/// Too short to hold a superblock.
#[test]
fn too_short() {
    assert!(matches!(
        Superblock::read(&[0u8; 1500][..]),
        Err(rext4::Error::Disk(rext4::PastEnd))
    ));
}
