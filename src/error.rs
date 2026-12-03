//! What can go wrong.

use core::fmt;

use crate::Features;

/// What went wrong, with a disk whose errors are `E`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error<E> {
    /// The disk couldn't be read.
    Disk(E),
    /// There's no ext2, 3 or 4 filesystem there: its superblock's magic
    /// number isn't.
    NotExt4,
    /// A structure's checksum doesn't add up: named, the superblock, say.
    Checksum(&'static str),
    /// A structure says something that can't be: what, in words.
    Corrupt(&'static str),
    /// The filesystem uses features rext4 doesn't know, or can't read:
    /// those.
    Unsupported(Features),
}

impl<E: fmt::Display> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Disk(error) => write!(f, "the disk: {error}"),
            Error::NotExt4 => f.write_str("not an ext2, 3 or 4 filesystem"),
            Error::Checksum(what) => write!(f, "{what}'s checksum is wrong"),
            Error::Corrupt(what) => write!(f, "corrupt: {what}"),
            Error::Unsupported(features) => write!(f, "features not supported: {features}"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> core::error::Error for Error<E> {}
