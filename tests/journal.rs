//! The journal: what rext4 reads of it, against what Linux's e2fsprogs
//! says of it.

mod common;

use rext4::Filesystem;
use rext4::journal::features;

/// `dumpe2fs -h`'s line for `key`, as `Journal start:     1`.
fn line(said: &str, key: &str) -> String {
    said.lines()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

/// The journal's superblock, as dumpe2fs says it: its size, its next
/// transaction, where its log starts, its features and checksum.
fn as_dumpe2fs_says(name: &str, image: &[u8], said: &str) {
    let filesystem = Filesystem::open(image).unwrap();
    let journal = filesystem.journal().unwrap().unwrap();
    assert_eq!(
        line(said, "Total journal blocks:"),
        journal.blocks().to_string(),
        "{name}"
    );
    assert_eq!(
        line(said, "Journal sequence:"),
        format!("{:#010x}", journal.sequence()),
        "{name}"
    );
    assert_eq!(
        line(said, "Journal start:"),
        journal.start().to_string(),
        "{name}"
    );
    let (_, incompat, _) = journal.features();
    let named = [
        (features::REVOKE, "journal_incompat_revoke"),
        (features::BIT64, "journal_64bit"),
        (features::CSUM_V3, "journal_checksum_v3"),
    ];
    let listed = line(said, "Journal features:");
    for (feature, name) in named {
        assert_eq!(
            incompat & feature != 0,
            listed.contains(name),
            "{name}: {listed}"
        );
    }
    if incompat & features::CSUM_V3 != 0 {
        assert_eq!(
            line(said, "Journal checksum:"),
            format!("{:#010x}", journal.checksum())
        );
    }
}

#[test]
fn as_made() {
    let image = common::image("files");
    as_dumpe2fs_says("files", &image, &common::said("files", ".txt"));
}

#[test]
fn old_as_made() {
    let image = common::image("old");
    as_dumpe2fs_says("old", &image, &common::said("old", ".txt"));
}

/// Written to by Linux's `debugfs`, with v3's checksums: a transaction
/// left to replay.
#[test]
fn written_to() {
    let image = journalled("written-to", &["jo -c", "jw -b 3000 /tmp/block", "jc"]);
    let said = common::dumpe2fs("written-to", &image);
    as_dumpe2fs_says("written-to", &image, &said);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    assert!(filesystem.superblock().needs_recovery());
    assert_eq!(filesystem.journal().unwrap().unwrap().start(), 1);
}

/// The journal's superblock changed, its checksum not: refused.
#[test]
fn checksum_wrong() {
    let mut image = journalled("checksum-wrong", &["jo -c", "jc"]);
    let filesystem = Filesystem::open(&image[..]).unwrap();
    let rext4::Mapped::Data { start, .. } = filesystem.map(&inode_of(&filesystem), 0).unwrap()
    else {
        panic!("a hole");
    };
    // Its sequence's last byte.
    image[start as usize * 1024 + 0x1b] ^= 1;
    let filesystem = Filesystem::open(&image[..]).unwrap();
    assert_eq!(
        filesystem.journal().err(),
        Some(rext4::Error::Checksum("the journal's superblock"))
    );
}

fn inode_of(filesystem: &Filesystem<&[u8]>) -> rext4::Inode {
    let number = filesystem.superblock().journal_inode().unwrap();
    filesystem.inode(number).unwrap()
}

/// The `files` image, its journal written to by `debugfs`'s `requests`,
/// in a script, with `/tmp/block`, a block of 7s, and `/tmp/blocks`,
/// two of 9s, and `/tmp/magic`, a block starting as a journal block
/// does, to write.
pub fn journalled(name: &str, requests: &[&str]) -> Vec<u8> {
    let script = format!(
        "printf '%01024d' 7 > /tmp/block; printf '%02048d' 9 > /tmp/blocks; \
         printf '\\300\\073\\071\\230%01020d' 5 > /tmp/magic; \
         printf '{}\\n' | debugfs -w -f - \"$0\" > /dev/null 2>&1",
        requests.join("\\n")
    );
    common::changed_by(name, &common::image("files"), &["sh", "-c", &script])
}
