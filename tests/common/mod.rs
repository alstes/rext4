//! The test images (`tests/images/make.sh`), and what e2fsprogs' tools
//! said of them when they were made.

#![allow(dead_code)]

use std::io::Read;

const FOLDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/images");

/// Image `name`, unpacked.
pub fn image(name: &str) -> Vec<u8> {
    let file = std::fs::File::open(format!("{FOLDER}/{name}.img.gz")).unwrap();
    let mut image = Vec::new();
    flate2::read::GzDecoder::new(file)
        .read_to_end(&mut image)
        .unwrap();
    image
}

/// What a tool said of image `name`: `NAME{what}`, `.txt` for
/// `dumpe2fs -h`, `.groups.txt` for its groups, `.inodes.txt` for
/// `debugfs`'s inodes.
pub fn said(name: &str, what: &str) -> String {
    std::fs::read_to_string(format!("{FOLDER}/{name}{what}")).unwrap()
}

/// The value after each key that ends with a colon, in `text`, split
/// at spaces: the first of each, so `Size:` is the inode's, not the
/// fragment's after it.
pub fn values(text: &str) -> std::collections::HashMap<String, String> {
    let mut values = std::collections::HashMap::new();
    let mut words = text.split_whitespace().peekable();
    while let Some(word) = words.next() {
        if let Some(key) = word.strip_suffix(':')
            && let Some(value) = words.peek()
        {
            values
                .entry(key.to_string())
                .or_insert_with(|| value.to_string());
        }
    }
    values
}
