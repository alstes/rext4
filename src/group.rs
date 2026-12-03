//! Block groups. The filesystem's blocks are divided into groups, each
//! with a bitmap of its free blocks, a bitmap of its free inodes, and its
//! part of the inode table: where those are, and how many are free, its
//! descriptor says. The descriptors are in a table of their own, in the
//! blocks right after the superblock's (and copied after its copies).
//! With `flex_bg`, as mkfs.ext4 makes ext4 today, several groups' bitmaps
//! and tables are kept together, in the first group of each flexible
//! group, so a group's are not always inside it.
//!
//! As `struct ext4_group_desc` in Linux's `fs/ext4/ext4.h`; the kernel's
//! documentation: <https://docs.kernel.org/filesystems/ext4/group_descr.html>.

use crate::crc16::crc16;
use crate::crc32c::crc32c;
use crate::superblock::Superblock;

/// The bytes of a descriptor that rext4 reads: 32 without 64-bit block
/// numbers, 64 with; more, if `s_desc_size` says so, are kept as they are.
const READ: usize = 64;

/// Where the checksum is.
const CHECKSUM: usize = 0x1e;

/// `bg_flags`' bits.
pub mod flags {
    /// The inode table and bitmap aren't initialised: no inode is used.
    pub const INODE_UNINIT: u16 = 0x1;
    /// The block bitmap isn't initialised: worked out from the group's
    /// metadata when needed.
    pub const BLOCK_UNINIT: u16 = 0x2;
    /// The inode table has been zeroed.
    pub const ITABLE_ZEROED: u16 = 0x4;
}

/// A block group's descriptor.
#[derive(Clone, Debug)]
pub struct Group {
    number: u32,
    raw: [u8; READ],
    /// Whether it has 64-bit block numbers, its high halves from 0x20.
    wide: bool,
}

impl Group {
    /// Group `number`'s descriptor, from its bytes, `bytes`, as long as
    /// the superblock says descriptors are.
    pub(crate) fn new(number: u32, bytes: &[u8]) -> Self {
        let mut raw = [0; READ];
        let length = bytes.len().min(READ);
        raw[..length].copy_from_slice(&bytes[..length]);
        Group {
            number,
            raw,
            wide: bytes.len() >= READ,
        }
    }

    /// Its number, from 0.
    pub fn number(&self) -> u32 {
        self.number
    }

    /// The block holding the bitmap of its free blocks.
    pub fn block_bitmap(&self) -> u64 {
        self.u64_split(0x00, 0x20)
    }

    /// The block holding the bitmap of its free inodes.
    pub fn inode_bitmap(&self) -> u64 {
        self.u64_split(0x04, 0x24)
    }

    /// The first block of its part of the inode table.
    pub fn inode_table(&self) -> u64 {
        self.u64_split(0x08, 0x28)
    }

    /// How many of its blocks are free.
    pub fn free_blocks(&self) -> u32 {
        self.u32_split(0x0c, 0x2c)
    }

    /// How many of its inodes are free.
    pub fn free_inodes(&self) -> u32 {
        self.u32_split(0x0e, 0x2e)
    }

    /// How many of its inodes are directories.
    pub fn directories(&self) -> u32 {
        self.u32_split(0x10, 0x30)
    }

    /// Its flags: [`flags`].
    pub fn flags(&self) -> u16 {
        self.u16_at(0x12)
    }

    /// How many inodes at the end of its table have never been used, so
    /// needn't be read, with group checksums; else 0.
    pub fn unused_inodes(&self) -> u32 {
        self.u32_split(0x1c, 0x32)
    }

    /// Its checksum, as kept.
    pub fn checksum(&self) -> u16 {
        self.u16_at(CHECKSUM)
    }

    /// Its checksum, as it should be, for a filesystem with group
    /// checksums: as Linux's `ext4_group_desc_csum`, of the descriptor's
    /// `bytes` (all of them, `s_desc_size`'s), its checksum taken as 0.
    /// With `metadata_csum`, CRC32C from the filesystem's seed, over the
    /// group's number and the descriptor, its low 16 bits; with
    /// `uninit_bg`, CRC16 over the UUID, the group's number and the
    /// descriptor, but for its 32-bit form, which ends at the checksum.
    pub(crate) fn checksum_of(superblock: &Superblock, number: u32, bytes: &[u8]) -> Option<u16> {
        let number = number.to_le_bytes();
        let after = &bytes[CHECKSUM + 2..];
        if superblock.has_metadata_checksums() {
            let mut crc = crc32c(superblock.checksum_seed(), &number);
            crc = crc32c(crc, &bytes[..CHECKSUM]);
            crc = crc32c(crc, &[0, 0]);
            crc = crc32c(crc, after);
            Some(crc as u16)
        } else if superblock.has_group_checksums() {
            let mut crc = crc16(!0, &superblock.uuid());
            crc = crc16(crc, &number);
            crc = crc16(crc, &bytes[..CHECKSUM]);
            if bytes.len() > 32 {
                crc = crc16(crc, after);
            }
            Some(crc)
        } else {
            None
        }
    }

    /// Its block bitmap's checksum, as kept: the low 16 bits at 0x18,
    /// the high at 0x38 if wide.
    pub fn block_bitmap_checksum(&self) -> u32 {
        self.u32_split(0x18, 0x38)
    }

    /// Its inode bitmap's checksum, as kept: at 0x1a, and 0x3a if wide.
    pub fn inode_bitmap_checksum(&self) -> u32 {
        self.u32_split(0x1a, 0x3a)
    }

    fn u16_at(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.raw[at], self.raw[at + 1]])
    }

    fn u32_at(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.raw[at..at + 4].try_into().unwrap())
    }

    /// A block number, its low half at `low`, its high at `high` if wide.
    fn u64_split(&self, low: usize, high: usize) -> u64 {
        let high = if self.wide { self.u32_at(high) } else { 0 };
        u64::from(high) << 32 | u64::from(self.u32_at(low))
    }

    /// A count, its low 16 bits at `low`, its high at `high` if wide.
    fn u32_split(&self, low: usize, high: usize) -> u32 {
        let high = if self.wide { self.u16_at(high) } else { 0 };
        u32::from(high) << 16 | u32::from(self.u16_at(low))
    }
}

/// A descriptor's bytes, being changed: its counts, flags and bitmaps'
/// checksums, then sealed, its own checksum worked out again.
pub(crate) struct Changing<'a> {
    bytes: &'a mut [u8],
}

impl<'a> Changing<'a> {
    pub(crate) fn new(bytes: &'a mut [u8]) -> Self {
        Changing { bytes }
    }

    fn wide(&self) -> bool {
        self.bytes.len() >= READ
    }

    pub(crate) fn set_free_blocks(&mut self, count: u32) {
        self.set_u32_split(0x0c, 0x2c, count);
    }

    pub(crate) fn set_free_inodes(&mut self, count: u32) {
        self.set_u32_split(0x0e, 0x2e, count);
    }

    pub(crate) fn set_directories(&mut self, count: u32) {
        self.set_u32_split(0x10, 0x30, count);
    }

    pub(crate) fn set_flags(&mut self, flags: u16) {
        self.set_u16(0x12, flags);
    }

    pub(crate) fn set_unused_inodes(&mut self, count: u32) {
        self.set_u32_split(0x1c, 0x32, count);
    }

    /// A bitmap's checksum, with `metadata_csum`: CRC32C, from the
    /// filesystem's seed, over as many of its bytes as the group has
    /// blocks, or inodes, of 8; its low 16 bits at `low`, the high at
    /// `high` if wide, as Linux's `ext4_block_bitmap_csum_set`.
    fn set_bitmap_checksum(
        &mut self,
        low: usize,
        high: usize,
        superblock: &Superblock,
        bitmap: &[u8],
    ) {
        let checksum = crc32c(superblock.checksum_seed(), bitmap);
        self.set_u16(low, checksum as u16);
        if self.wide() {
            self.set_u16(high, (checksum >> 16) as u16);
        }
    }

    pub(crate) fn set_block_bitmap_checksum(&mut self, superblock: &Superblock, bitmap: &[u8]) {
        let bytes = superblock.blocks_per_group() as usize / 8;
        self.set_bitmap_checksum(0x18, 0x38, superblock, &bitmap[..bytes]);
    }

    pub(crate) fn set_inode_bitmap_checksum(&mut self, superblock: &Superblock, bitmap: &[u8]) {
        let bytes = superblock.inodes_per_group() as usize / 8;
        self.set_bitmap_checksum(0x1a, 0x3a, superblock, &bitmap[..bytes]);
    }

    /// Its own checksum, worked out again, if the filesystem has them.
    pub(crate) fn seal(&mut self, superblock: &Superblock, number: u32) {
        if let Some(checksum) = Group::checksum_of(superblock, number, self.bytes) {
            self.set_u16(CHECKSUM, checksum);
        }
    }

    fn set_u16(&mut self, at: usize, value: u16) {
        self.bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    /// A count: its low 16 bits at `low`, its high at `high` if wide.
    fn set_u32_split(&mut self, low: usize, high: usize, value: u32) {
        self.set_u16(low, value as u16);
        if self.wide() {
            self.set_u16(high, (value >> 16) as u16);
        }
    }
}
