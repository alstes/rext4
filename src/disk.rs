//! Where a filesystem's bytes are: a partition, a disk image, a file.

use core::fmt;

/// A filesystem's bytes, read at byte offsets from its start, as ext4's
/// structures are found. Whoever implements it reads whole blocks from
/// the device, as it must, and keeps what it likes.
pub trait Disk {
    /// What went wrong, in the disk's own words.
    type Error;

    /// Fill `buffer` from byte `offset`.
    fn read(&self, offset: u64, buffer: &mut [u8]) -> Result<(), Self::Error>;
}

impl<T: Disk + ?Sized> Disk for &T {
    type Error = T::Error;

    fn read(&self, offset: u64, buffer: &mut [u8]) -> Result<(), Self::Error> {
        (**self).read(offset, buffer)
    }
}

/// A filesystem in memory: an image read whole.
impl Disk for [u8] {
    type Error = PastEnd;

    fn read(&self, offset: u64, buffer: &mut [u8]) -> Result<(), PastEnd> {
        let start = usize::try_from(offset).map_err(|_| PastEnd)?;
        let end = start.checked_add(buffer.len()).ok_or(PastEnd)?;
        buffer.copy_from_slice(self.get(start..end).ok_or(PastEnd)?);
        Ok(())
    }
}

/// A read past the end of an image in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PastEnd;

impl fmt::Display for PastEnd {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("past the end of the image")
    }
}

impl core::error::Error for PastEnd {}
