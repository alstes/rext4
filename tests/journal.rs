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
    journalled_from("files", name, requests)
}

/// The same, from image `image`; and `/tmp/superblock`, its superblock's
/// block, its label changed to `replayed`.
pub fn journalled_from(image: &str, name: &str, requests: &[&str]) -> Vec<u8> {
    let script = format!(
        "printf '%01024d' 7 > /tmp/block; printf '%02048d' 9 > /tmp/blocks; \
         printf '\\300\\073\\071\\230%01020d' 5 > /tmp/magic; \
         dd if=\"$0\" of=/tmp/superblock bs=1024 skip=1 count=1 2>/dev/null; \
         printf 'replayed\\0\\0\\0\\0\\0\\0\\0\\0' | dd of=/tmp/superblock bs=1 seek=120 conv=notrunc 2>/dev/null; \
         printf '{}\\n' | debugfs -w -f - \"$0\" > /dev/null 2>&1",
        requests.join("\\n")
    );
    common::changed_by(name, &common::image(image), &["sh", "-c", &script])
}

/// The journal replayed by rext4, and by Linux's `debugfs` (`jr`, as
/// e2fsck replays it): every block the same, but the two superblocks,
/// which say when and how; neither needing recovery after. What rext4
/// replayed.
fn replayed_as_linux(name: &str, image: Vec<u8>) -> Vec<u8> {
    let linux = common::changed_by(
        &format!("{name}-linux"),
        &image,
        &["debugfs", "-w", "-R", "jr"],
    );
    let mut ours = image.clone();
    Filesystem::recover(&mut ours[..]).unwrap();
    let filesystem = Filesystem::open(&ours[..]).unwrap();
    assert!(!filesystem.superblock().needs_recovery(), "{name}");
    assert_eq!(filesystem.journal().unwrap().unwrap().start(), 0, "{name}");
    let journal_block = {
        let inode = filesystem.inode(8).unwrap();
        let rext4::Mapped::Data { start, .. } = filesystem.map(&inode, 0).unwrap() else {
            panic!("a hole");
        };
        start as usize
    };
    assert!(
        !Filesystem::open(&linux[..])
            .unwrap()
            .superblock()
            .needs_recovery()
    );
    let differing: Vec<usize> = (0..ours.len() / 1024)
        .filter(|&block| {
            ours[block * 1024..(block + 1) * 1024] != linux[block * 1024..(block + 1) * 1024]
        })
        .filter(|&block| block != 1 && block != journal_block)
        .collect();
    assert!(differing.is_empty(), "{name}: blocks {differing:?} differ");
    ours
}

/// Three transactions, with v3's checksums: a block; two; a revoke of
/// the second of those, which isn't replayed.
#[test]
fn replayed() {
    let image = journalled(
        "replayed",
        &[
            "jo -c",
            "jw -b 3000 /tmp/block",
            "jw -b 3001,3002 /tmp/blocks",
            "jw -r 3002",
            "jc",
        ],
    );
    let ours = replayed_as_linux("replayed", image);
    assert!(ours[3000 * 1024..3002 * 1024].contains(&b'7'));
    assert!(ours[3002 * 1024..3003 * 1024].iter().all(|&byte| byte == 0));
}

/// A block starting with the journal's mark, escaped in the journal.
#[test]
fn replayed_escaped() {
    let image = journalled("escaped", &["jo -c", "jw -b 3005 /tmp/magic", "jc"]);
    let ours = replayed_as_linux("escaped", image);
    assert_eq!(
        &ours[3005 * 1024..3005 * 1024 + 4],
        &[0xc0, 0x3b, 0x39, 0x98]
    );
}

/// Without checksums; and with v2's, 16 bits in each tag.
#[test]
fn replayed_other_checksums() {
    for (name, open) in [("unchecked", "jo"), ("v2", "jo -c -v 2")] {
        let image = journalled(
            name,
            &[
                open,
                "jw -b 3000 /tmp/block",
                "jw -b 3001,3002 /tmp/blocks",
                "jc",
            ],
        );
        replayed_as_linux(name, image);
    }
}

/// A last transaction never committed: not replayed.
#[test]
fn uncommitted_not_replayed() {
    let image = journalled(
        "uncommitted",
        &[
            "jo -c",
            "jw -b 3000 /tmp/block",
            "jw -c -b 3001 /tmp/block",
            "jc",
        ],
    );
    let ours = replayed_as_linux("uncommitted", image);
    assert!(ours[3001 * 1024..3002 * 1024].iter().all(|&byte| byte == 0));
}

/// The journal, emptied, expects the same transaction next as Linux's
/// replay leaves it expecting.
#[test]
fn sequence_as_linux() {
    let image = journalled(
        "sequence",
        &[
            "jo -c",
            "jw -b 3000 /tmp/block",
            "jw -b 3001 /tmp/block",
            "jc",
        ],
    );
    let linux = common::changed_by("sequence-linux", &image, &["debugfs", "-w", "-R", "jr"]);
    let mut ours = image.clone();
    Filesystem::recover(&mut ours[..]).unwrap();
    let sequence = |image: &[u8]| {
        Filesystem::open(image)
            .unwrap()
            .journal()
            .unwrap()
            .unwrap()
            .sequence()
    };
    assert_eq!(sequence(&ours), sequence(&linux));
}

/// The old image's journal, 32-bit block numbers, no checksums; one of
/// its transactions the filesystem's own superblock, its label changed:
/// read again after the replay, so it's the journal's.
#[test]
fn replayed_superblock_32bit() {
    let image = journalled_from(
        "old",
        "old-journal",
        &[
            "jo",
            "jw -b 1 /tmp/superblock",
            "jw -b 3000 /tmp/block",
            "jc",
        ],
    );
    let ours = replayed_as_linux("old-journal", image);
    let filesystem = Filesystem::open(&ours[..]).unwrap();
    assert_eq!(filesystem.superblock().label(), b"replayed");
    assert!(!filesystem.superblock().needs_recovery());
    common::fsck("old-journal-replayed", &ours);
}
