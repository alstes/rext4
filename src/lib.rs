//! ext4 in Rust, from scratch: reading and writing, the journal too, with
//! no `std`. See the README for what's planned.
//!
//! So far: a filesystem's superblock, read and checked
//! ([`Superblock::read`]), from a [`Disk`].
//!
//! The on-disk format, as the Linux kernel documents it:
//! <https://docs.kernel.org/filesystems/ext4/>.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

mod crc32c;
mod disk;
mod error;
pub mod features;
pub mod superblock;

pub use disk::{Disk, PastEnd};
pub use error::Error;
pub use features::Features;
pub use superblock::Superblock;
