//! ext4 in Rust, from scratch: reading and writing, the journal too, with
//! no `std`. See the README for what's planned.
//!
//! The on-disk format, as the Linux kernel documents it:
//! <https://docs.kernel.org/filesystems/ext4/>.

#![no_std]
#![forbid(unsafe_code)]
