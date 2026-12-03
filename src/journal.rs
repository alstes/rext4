//! The journal: jbd2's, as ext4's is, a file of its own, inode 8, that
//! changes are written to first, each transaction whole, before they're
//! written in place; after a power cut, what's in the journal is written
//! again (replayed), so the filesystem is as it was after the last
//! transaction, never halfway through one. Its blocks, unlike the rest
//! of ext4, are big-endian. As Linux's `fs/jbd2/` and
//! `include/linux/jbd2.h`; the kernel's documentation:
//! <https://docs.kernel.org/filesystems/ext4/journal.html>.
//!
//! The journal's first block is its superblock: how big the journal is,
//! where its log starts, which transaction is next, and its features.

use alloc::vec;
use alloc::vec::Vec;

use crate::crc32c::crc32c;
use crate::features::incompat as fs_incompat;
use crate::file::Mapped;
use crate::inode::Inode;
use crate::{Disk, Error, Filesystem};

/// The mark at every journal block's start, but for data.
pub(crate) const MAGIC: u32 = 0xc03b_3998;

/// What a journal block is, in its header, after the mark.
pub(crate) mod kind {
    pub const DESCRIPTOR: u32 = 1;
    pub const COMMIT: u32 = 2;
    pub const SUPERBLOCK_V1: u32 = 3;
    pub const SUPERBLOCK_V2: u32 = 4;
    pub const REVOKE: u32 = 5;
}

/// The journal's features, as jbd2 names them.
pub mod features {
    /// `compat`: commit blocks with a checksum of the transaction, the
    /// first kind, which v2 and v3 replaced.
    pub const CHECKSUM: u32 = 0x1;
    /// `incompat`: blocks revoked, not to be replayed.
    pub const REVOKE: u32 = 0x1;
    /// `incompat`: 64-bit block numbers.
    pub const BIT64: u32 = 0x2;
    /// `incompat`: commit blocks written without waiting for the
    /// transaction's blocks.
    pub const ASYNC_COMMIT: u32 = 0x4;
    /// `incompat`: CRC32C checksums of each block, 16 bits in its tag.
    pub const CSUM_V2: u32 = 0x8;
    /// `incompat`: the same, 32 bits.
    pub const CSUM_V3: u32 = 0x10;
    /// `incompat`: fast commits, a log of their own after the journal's.
    pub const FAST_COMMIT: u32 = 0x20;
}

/// The `incompat` features rext4 replays and writes: all jbd2 has but
/// fast commits.
const KNOWN_INCOMPAT: u32 = features::REVOKE
    | features::BIT64
    | features::ASYNC_COMMIT
    | features::CSUM_V2
    | features::CSUM_V3;

/// `s_checksum_type`'s for CRC32C.
const CHECKSUM_CRC32C: u8 = 4;

/// The journal: its inode, and its superblock, as read and checked.
#[derive(Clone, Debug)]
pub struct Journal {
    pub(crate) inode: Inode,
    pub(crate) raw: Vec<u8>,
}

impl Journal {
    fn u32_at(&self, at: usize) -> u32 {
        be32(&self.raw, at)
    }

    /// Its superblock's version: 1 has no features.
    fn version(&self) -> u32 {
        self.u32_at(0x04)
    }

    /// How many blocks it has, its superblock among them: `s_maxlen`.
    pub fn blocks(&self) -> u32 {
        self.u32_at(0x10)
    }

    /// The first block of its log, after the superblock: `s_first`.
    pub fn first(&self) -> u32 {
        self.u32_at(0x14)
    }

    /// The transaction expected first in the log: `s_sequence`.
    pub fn sequence(&self) -> u32 {
        self.u32_at(0x18)
    }

    /// Where its log starts, if there's anything in it to replay: 0 if
    /// it's empty: `s_start`.
    pub fn start(&self) -> u32 {
        self.u32_at(0x1c)
    }

    /// Its `compat`, `incompat` and `ro_compat` features.
    pub fn features(&self) -> (u32, u32, u32) {
        if self.version() == kind::SUPERBLOCK_V1 {
            return (0, 0, 0);
        }
        (self.u32_at(0x24), self.u32_at(0x28), self.u32_at(0x2c))
    }

    fn has(&self, feature: u32) -> bool {
        self.features().1 & feature != 0
    }

    /// Whether its blocks have checksums, v2's or v3's.
    pub(crate) fn has_checksums(&self) -> bool {
        self.has(features::CSUM_V2) || self.has(features::CSUM_V3)
    }

    /// Its superblock's checksum, as kept, with v2's or v3's.
    pub fn checksum(&self) -> u32 {
        self.u32_at(0xfc)
    }

    /// Where its blocks' checksums start: CRC32C of its UUID, at 0x30.
    pub(crate) fn checksum_seed(&self) -> u32 {
        crc32c(!0, &self.raw[0x30..0x40])
    }

    /// How long a block tag is in a descriptor block, as Linux's
    /// `journal_tag_bytes`: 16 with v3; else 12, 2 more with v2, 4
    /// fewer without 64-bit block numbers.
    pub(crate) fn tag_size(&self) -> usize {
        if self.has(features::CSUM_V3) {
            return 16;
        }
        let size = 12 + if self.has(features::CSUM_V2) { 2 } else { 0 };
        if self.has(features::BIT64) {
            size
        } else {
            size - 4
        }
    }

    /// Whether its block numbers are 64-bit.
    pub(crate) fn is_64bit(&self) -> bool {
        self.has(features::BIT64)
    }

    /// Whether it's v3's checksums, 32 bits in each tag.
    pub(crate) fn is_v3(&self) -> bool {
        self.has(features::CSUM_V3)
    }
}

/// 32 bits, big-endian, at `at`.
pub(crate) fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

impl<D: Disk> Filesystem<D> {
    /// The journal, if the filesystem has one in it, its superblock read
    /// and checked, as Linux's `journal_load_superblock` checks it: its
    /// mark and version, its block size the filesystem's, its log inside
    /// its file, its features ones rext4 knows, and its checksum. A
    /// journal on another device, `NotWritable`.
    pub fn journal(&self) -> Result<Option<Journal>, Error<D::Error>> {
        let Some(number) = self.superblock.journal_inode() else {
            return Ok(None);
        };
        if self.superblock.features().incompat & fs_incompat::JOURNAL_DEV != 0 || number == 0 {
            return Err(Error::NotWritable("a journal on another device"));
        }
        let inode = self.inode(number)?;
        let mut raw = vec![0; 1024];
        let block = self.journal_block_of(&inode, 0)?;
        self.read(self.offset(block, 0)?, &mut raw)?;
        let journal = Journal { inode, raw };
        let corrupt = Error::Corrupt("the journal's superblock");
        if journal.u32_at(0) != MAGIC
            || !matches!(journal.version(), kind::SUPERBLOCK_V1 | kind::SUPERBLOCK_V2)
        {
            return Err(corrupt);
        }
        let file_blocks = journal.inode.size() / u64::from(self.superblock.block_size());
        if journal.u32_at(0x0c) != self.superblock.block_size()
            || u64::from(journal.blocks()) > file_blocks
            || journal.first() == 0
            || journal.first() >= journal.blocks()
        {
            return Err(corrupt);
        }
        let (compat, incompat, _) = journal.features();
        if journal.has(features::CSUM_V2) && journal.has(features::CSUM_V3) {
            return Err(corrupt);
        }
        if journal.has_checksums() && compat & features::CHECKSUM != 0 {
            return Err(corrupt);
        }
        if incompat & !KNOWN_INCOMPAT != 0 {
            return Err(Error::NotWritable(
                "a journal with fast commits, or features jbd2 lacks",
            ));
        }
        if journal.has_checksums() {
            if journal.raw[0x50] != CHECKSUM_CRC32C {
                return Err(corrupt);
            }
            let mut copy = journal.raw.clone();
            copy[0xfc..0x100].fill(0);
            if crc32c(!0, &copy) != journal.checksum() {
                return Err(Error::Checksum("the journal's superblock"));
            }
        }
        Ok(Some(journal))
    }

    /// Where the journal's block `block` is on the disk.
    pub(crate) fn journal_block_of(
        &self,
        inode: &Inode,
        block: u32,
    ) -> Result<u64, Error<D::Error>> {
        match self.map(inode, block)? {
            Mapped::Data { start, .. } => Ok(start),
            _ => Err(Error::Corrupt("a hole in the journal")),
        }
    }

    /// The journal's block `block`, read.
    pub(crate) fn journal_block(
        &self,
        journal: &Journal,
        block: u32,
    ) -> Result<Vec<u8>, Error<D::Error>> {
        let mut bytes = vec![0; self.superblock.block_size() as usize];
        let at = self.journal_block_of(&journal.inode, block)?;
        self.read(self.offset(at, 0)?, &mut bytes)?;
        Ok(bytes)
    }
}
