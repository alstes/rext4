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

/// A disk that can be written too.
pub trait Writable: Disk {
    /// Write `data` at byte `offset`. What's written may wait in a cache
    /// until `flush`.
    fn write(&mut self, offset: u64, data: &[u8]) -> Result<(), Self::Error>;

    /// Make sure everything written so far is on the disk, as a
    /// barrier: what's written after it never gets there before it.
    fn flush(&mut self) -> Result<(), Self::Error>;
}

impl<T: Disk + ?Sized> Disk for &mut T {
    type Error = T::Error;

    fn read(&self, offset: u64, buffer: &mut [u8]) -> Result<(), Self::Error> {
        (**self).read(offset, buffer)
    }
}

impl<T: Writable + ?Sized> Writable for &mut T {
    fn write(&mut self, offset: u64, data: &[u8]) -> Result<(), Self::Error> {
        (**self).write(offset, data)
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        (**self).flush()
    }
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

/// A filesystem in memory, written in place: its size stays.
impl Writable for [u8] {
    fn write(&mut self, offset: u64, data: &[u8]) -> Result<(), PastEnd> {
        let start = usize::try_from(offset).map_err(|_| PastEnd)?;
        let end = start.checked_add(data.len()).ok_or(PastEnd)?;
        self.get_mut(start..end)
            .ok_or(PastEnd)?
            .copy_from_slice(data);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), PastEnd> {
        Ok(())
    }
}

/// A read or write past the end of an image in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PastEnd;

impl fmt::Display for PastEnd {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("past the end of the image")
    }
}

impl core::error::Error for PastEnd {}
