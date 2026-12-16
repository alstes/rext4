//! ext4 in Rust, from scratch: reading and writing, the journal too, with
//! no `std`. See the README for what's planned.
//!
//! So far: a filesystem opened from a [`Disk`] ([`Filesystem::open`]),
//! its superblock and its block groups' descriptors checked, as Linux
//! checks them when it mounts one; its inodes, read and checked
//! ([`Filesystem::inode`]); and files' data, through extents or ext2's
//! block maps ([`Filesystem::read_at`], [`Filesystem::map`]); folders,
//! linear and hashed ([`Filesystem::read_dir`], [`Filesystem::find`]);
//! and paths, through symbolic links ([`Filesystem::resolve`]). Opened
//! to write, from a [`Writable`] disk, as Linux mounts one read-write
//! ([`Filesystem::open_to_write`], [`Filesystem::close`]), its journal
//! replayed first ([`Filesystem::recover`]), and each change written
//! through it, a transaction: files' data written ([`Filesystem::write_at`]) and
//! cut or grown ([`Filesystem::set_len`]), through extents; new files,
//! folders, symbolic links, sockets and FIFOs ([`Filesystem::create_file`],
//! [`Filesystem::create_directory`], [`Filesystem::create_symlink`],
//! [`Filesystem::create_special`]),
//! removed ([`Filesystem::remove_file`],
//! [`Filesystem::remove_directory`]), renamed ([`Filesystem::rename`])
//! and given more names ([`Filesystem::link`]).
//!
//! The on-disk format, as the Linux kernel documents it:
//! <https://docs.kernel.org/filesystems/ext4/>.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod allocate;
/// The integration tests' helpers, for the crate's own tests too.
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;
mod crc16;
mod crc32c;
mod create;
mod directory;
mod disk;
mod error;
pub mod features;
mod file;
mod filesystem;
pub mod group;
pub mod hash;
mod hashed;
pub mod inode;
pub mod journal;
mod orphan;
mod path;
mod remove;
mod rename;
mod replay;
pub mod superblock;
mod transaction;
mod write;

pub use directory::Entry;
pub use disk::{Disk, PastEnd, Writable};
pub use error::Error;
pub use features::Features;
pub use file::Mapped;
pub use filesystem::{Clock, Filesystem};
pub use group::Group;
pub use inode::{Inode, Kind, Timestamp};
pub use journal::Journal;
pub use superblock::Superblock;
