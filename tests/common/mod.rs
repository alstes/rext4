//! The test images (`tests/images/make.sh`), and what e2fsprogs' tools
//! said of them when they were made.

#![allow(dead_code)]

use std::io::Read;
// What std's prelude has, for the crate's own tests too, which are
// `no_std`'s (src/lib.rs).
#[allow(unused_imports)]
use std::{format, string::String, string::ToString, vec::Vec};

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

/// The container with e2fsprogs, built the first time it's wanted.
const E2FSPROGS: &str = "localhost/rext4-e2fsprogs";

/// Run e2fsprogs' `command`, with its arguments, on `image`, saved as
/// `NAME.img` in Cargo's folder for tests' files, in the container.
fn run(name: &str, image: &[u8], command: &[&str]) -> std::process::Output {
    static BUILT: std::sync::Once = std::sync::Once::new();
    BUILT.call_once(|| {
        let exists = std::process::Command::new("podman")
            .args(["image", "exists", E2FSPROGS])
            .status()
            .expect("podman, for e2fsprogs: is it installed?");
        if !exists.success() {
            let built = std::process::Command::new("podman")
                .args(["build", "-q", "-t", E2FSPROGS, FOLDER])
                .status()
                .unwrap();
            assert!(built.success(), "building {E2FSPROGS}");
        }
    });
    let folder = folder();
    let path = format!("{folder}/{name}.img");
    std::fs::write(&path, image).unwrap();
    let output = std::process::Command::new("podman")
        .args(["run", "--rm", "-v", &format!("{folder}:/images"), E2FSPROGS])
        .args(command)
        .arg(format!("/images/{name}.img"))
        .output()
        .unwrap();
    // As the tool left it, for `changed_by`; then gone, as the images
    // are 32 MiB each.
    let left = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    LEFT.with(|cell| *cell.borrow_mut() = left);
    output
}

std::thread_local! {
    /// The image as the last tool run on this thread left it.
    static LEFT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What e2fsprogs' `command` says of `image`, all it writes, and whether
/// it ended well.
pub fn e2fsprogs(name: &str, image: &[u8], command: &[&str]) -> (bool, String) {
    let output = run(name, image, command);
    let said = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    (output.status.success(), said)
}

/// What Linux's `fsck.ext4 -fn` says of `image`: that it's fine, or the
/// test fails with what it found.
pub fn fsck(name: &str, image: &[u8]) {
    let (fine, said) = e2fsprogs(name, image, &["e2fsck", "-fn"]);
    assert!(fine, "fsck.ext4 of {name}:\n{said}");
}

/// What `dumpe2fs -h` says of `image`: its superblock.
pub fn dumpe2fs(name: &str, image: &[u8]) -> String {
    let (fine, said) = e2fsprogs(name, image, &["dumpe2fs", "-h"]);
    assert!(fine, "dumpe2fs of {name}:\n{said}");
    said
}

/// Cargo's folder for tests' files; for the crate's own tests, which
/// Cargo gives none, one beside it.
fn folder() -> &'static str {
    let folder = option_env!("CARGO_TARGET_TMPDIR")
        .unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/target/tmp"));
    std::fs::create_dir_all(folder).unwrap();
    folder
}

/// What `debugfs -R REQUEST` says of `image`, as Linux's e2fsprogs read
/// it: a file's contents, for `cat PATH`.
pub fn debugfs(name: &str, image: &[u8], request: &str) -> Vec<u8> {
    let output = run(name, image, &["debugfs", "-R", request]);
    assert!(output.status.success(), "debugfs {request} of {name}");
    output.stdout
}

/// `image`, changed by `debugfs -w -R REQUEST`, as Linux's e2fsprogs
/// changes it.
pub fn debugfs_changed(name: &str, image: &[u8], request: &str) -> Vec<u8> {
    let (fine, said) = e2fsprogs(name, image, &["debugfs", "-w", "-R", request]);
    assert!(fine, "debugfs -w {request} of {name}: {said}");
    LEFT.with(|cell| cell.take())
}

/// `image` as e2fsprogs' `command` left it, and what it said.
pub fn changed_and_said(name: &str, image: &[u8], command: &[&str]) -> (Vec<u8>, String) {
    let (_, said) = e2fsprogs(name, image, command);
    (LEFT.with(|cell| cell.take()), said)
}

/// `image`, as e2fsprogs' `command` leaves it, whatever it says: as
/// `e2fsck -fyD` optimises its folders, hashing those bigger than a block.
pub fn changed_by(name: &str, image: &[u8], command: &[&str]) -> Vec<u8> {
    run(name, image, command);
    LEFT.with(|cell| cell.take())
}
