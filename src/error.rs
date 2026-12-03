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
    /// No such file or folder: `ENOENT`.
    NotFound,
    /// A folder was wanted, and this isn't one: `ENOTDIR`.
    NotDirectory,
    /// Too many symbolic links followed, 40, as Linux allows: `ELOOP`.
    Loop,
    /// A change, to a filesystem opened only to read: `EROFS`.
    ReadOnly,
    /// No free blocks, or inodes, left: `ENOSPC`.
    NoSpace,
    /// Something rext4 reads but doesn't write: what.
    NotWritable(&'static str),
    /// Past the largest file ext4 keeps: `EFBIG`.
    TooBig,
    /// A name already in the folder: `EEXIST`.
    Exists,
    /// A name no entry can have: empty, `.` or `..`, longer than 255
    /// bytes, or with `/` or a zero byte in it.
    BadName,
    /// As many entries leading to it as ext4 keeps, 65,000: `EMLINK`.
    TooManyLinks,
    /// A folder, where a file was wanted: `EISDIR`.
    IsDirectory,
    /// A folder with entries, where an empty one was wanted: `ENOTEMPTY`.
    NotEmpty,
    /// A folder moved into itself, or a folder below it: `EINVAL`.
    IntoItself,
}

impl<E: fmt::Display> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Disk(error) => write!(f, "the disk: {error}"),
            Error::NotExt4 => f.write_str("not an ext2, 3 or 4 filesystem"),
            Error::Checksum(what) => write!(f, "{what}'s checksum is wrong"),
            Error::Corrupt(what) => write!(f, "corrupt: {what}"),
            Error::Unsupported(features) => write!(f, "features not supported: {features}"),
            Error::NotFound => f.write_str("no such file or folder"),
            Error::NotDirectory => f.write_str("not a folder"),
            Error::Loop => f.write_str("too many symbolic links"),
            Error::ReadOnly => f.write_str("opened only to read"),
            Error::NoSpace => f.write_str("no space left"),
            Error::NotWritable(what) => write!(f, "rext4 doesn't write {what}"),
            Error::TooBig => f.write_str("too big"),
            Error::Exists => f.write_str("already there"),
            Error::BadName => f.write_str("not a name an entry can have"),
            Error::TooManyLinks => f.write_str("too many links"),
            Error::IsDirectory => f.write_str("a folder"),
            Error::NotEmpty => f.write_str("not empty"),
            Error::IntoItself => f.write_str("a folder moved into itself"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> core::error::Error for Error<E> {}
