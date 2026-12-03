//! Files' data: where each block of a file is, and reading it.
//!
//! An ext4 file's blocks are found through extents: runs of blocks, each
//! a file's block number, a length and where on the disk it starts. Up
//! to four fit in the inode's 60 bytes, after a header; a file with more
//! has a tree, the inode holding its root, whose entries point at blocks
//! of more entries, as deep as five levels, the last level's the
//! extents. As Linux's `fs/ext4/ext4_extents.h`; the kernel's
//! documentation: <https://docs.kernel.org/filesystems/ext4/ifork.html>.
//!
//! Before extents, in ext2 and ext3, and for the resize inode still,
//! a file's blocks were in a block map: the inode's 60 bytes are 15 block
//! numbers, the first 12 the file's first 12 blocks, the 13th a block of
//! more block numbers, the 14th a block of such blocks, the 15th one
//! level more.
//!
//! A block that's in neither is a hole: it reads as zeros.

use alloc::vec;
use alloc::vec::Vec;

use crate::crc32c::crc32c;
use crate::inode::{Inode, Kind, flags};
use crate::{Disk, Error, Filesystem};

/// What's at a file's block, and how many blocks after it are the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mapped {
    /// Data, `blocks` blocks of it on the disk, from block `start`.
    Data {
        /// Where on the disk.
        start: u64,
        /// How many.
        blocks: u64,
    },
    /// Blocks allocated but not yet written, as `fallocate` leaves them:
    /// they read as zeros.
    Unwritten {
        /// Where on the disk.
        start: u64,
        /// How many.
        blocks: u64,
    },
    /// A hole, `blocks` long: zeros, not on the disk.
    Hole {
        /// How many.
        blocks: u64,
    },
}

/// An extent node's header's mark.
pub(crate) const EXTENT_MAGIC: u16 = 0xf30a;
/// An extent node's header, and each entry, are 12 bytes.
pub(crate) const ENTRY: usize = 12;
/// How deep an extent tree may be (Linux's `EXT4_MAX_EXTENT_DEPTH`).
pub(crate) const MOST_DEPTH: u16 = 5;
/// An extent longer than this is unwritten, its length this less.
pub(crate) const MOST_WRITTEN: u16 = 32768;
/// The block number past a file's last.
const BLOCKS_END: u64 = 1 << 32;

/// An extent node's header: how many entries it has, how many it has
/// room for, and its depth, 0 for the extents themselves.
pub(crate) struct Header {
    pub(crate) entries: usize,
    pub(crate) room: usize,
    pub(crate) depth: u16,
}

impl<D: Disk> Filesystem<D> {
    /// What's at block `block` of `inode`'s file, and how many blocks
    /// after it are the same.
    pub fn map(&self, inode: &Inode, block: u32) -> Result<Mapped, Error<D::Error>> {
        if inode.flags() & flags::INLINE_DATA != 0 {
            // Without the feature, which rext4 doesn't read.
            return Err(Error::Corrupt("inline data"));
        }
        if inode.flags() & flags::EXTENTS != 0 {
            self.map_extents(inode, block)
        } else {
            self.map_blocks(inode, block)
        }
    }

    /// Read `inode`'s file from byte `offset` into `buffer`, as much as
    /// there is: how many bytes were read, fewer than asked at its end.
    pub fn read_at(
        &self,
        inode: &Inode,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, Error<D::Error>> {
        if self.is_fast_symlink(inode) {
            let target = &inode.block_area()[..inode.size() as usize];
            let start = target.len().min(offset.try_into().unwrap_or(usize::MAX));
            let length = buffer.len().min(target.len() - start);
            buffer[..length].copy_from_slice(&target[start..start + length]);
            return Ok(length);
        }
        let size = inode.size();
        if offset >= size {
            return Ok(0);
        }
        let wanted = (size - offset).min(buffer.len() as u64) as usize;
        let block_size = u64::from(self.superblock.block_size());
        let mut done = 0;
        while done < wanted {
            let at = offset + done as u64;
            let block =
                u32::try_from(at / block_size).map_err(|_| Error::Corrupt("a file's size"))?;
            let within = at % block_size;
            let mapped = self.map(inode, block)?;
            let (Mapped::Data { blocks, .. }
            | Mapped::Unwritten { blocks, .. }
            | Mapped::Hole { blocks }) = mapped;
            let run = (blocks * block_size - within).min((wanted - done) as u64) as usize;
            let piece = &mut buffer[done..done + run];
            match mapped {
                Mapped::Data { start, .. } => self.read(self.offset(start, within)?, piece)?,
                Mapped::Unwritten { .. } | Mapped::Hole { .. } => piece.fill(0),
            }
            done += run;
        }
        Ok(done)
    }

    /// All of `inode`'s file.
    pub fn read_file(&self, inode: &Inode) -> Result<Vec<u8>, Error<D::Error>> {
        let size = usize::try_from(inode.size()).map_err(|_| Error::Corrupt("a file's size"))?;
        let mut data = vec![0; size];
        let read = self.read_at(inode, 0, &mut data)?;
        data.truncate(read);
        Ok(data)
    }

    /// Whether `inode` is a symbolic link whose target is in the inode,
    /// in its 60 bytes, as Linux's `ext4_inode_is_fast_symlink` decides:
    /// no blocks of its own, but for its extended attributes' block; or,
    /// with `ea_inode`, shorter than 60 bytes.
    pub(crate) fn is_fast_symlink(&self, inode: &Inode) -> bool {
        if inode.kind() != Some(Kind::Symlink) {
            return false;
        }
        let features = self.superblock.features();
        if features.incompat & crate::features::incompat::EA_INODE != 0 {
            return inode.size() != 0 && inode.size() < 60;
        }
        let attributes = if inode.attributes_block() != 0 {
            u64::from(self.superblock.block_size() >> 9)
        } else {
            0
        };
        inode.sectors() == attributes
    }

    /// Whether `count` blocks from `start` may be a file's: after the
    /// superblock's, and inside the filesystem (Linux's
    /// `ext4_inode_block_valid`, but for its check of the filesystem's
    /// own blocks).
    fn blocks_valid(&self, start: u64, count: u64) -> bool {
        start > u64::from(self.superblock.first_data_block())
            && start
                .checked_add(count)
                .is_some_and(|end| end <= self.superblock.blocks())
    }

    /// Through the extent tree, from its root in the inode, as Linux's
    /// `ext4_find_extent`, each node checked as `__ext4_ext_check` checks
    /// it.
    fn map_extents(&self, inode: &Inode, block: u32) -> Result<Mapped, Error<D::Error>> {
        let block = u64::from(block);
        let mut node = inode.block_area().to_vec();
        let header = self.extent_header(&node, None)?;
        if header.room > (node.len() - ENTRY) / ENTRY || header.depth > MOST_DEPTH {
            return Err(Error::Corrupt("an extent tree's root"));
        }
        let mut depth = header.depth;
        // Where the next entry, at any level above, starts: a hole after
        // the last extent goes as far.
        let mut limit = BLOCKS_END;
        loop {
            let header = self.extent_header(&node, Some(depth))?;
            let entry = |index: usize| &node[ENTRY * (index + 1)..ENTRY * (index + 2)];
            let first = |index: usize| u64::from(u32_at(entry(index), 0));
            // Each entry starts after the one before it.
            if (1..header.entries).any(|index| first(index) <= first(index - 1)) {
                return Err(Error::Corrupt("an extent tree's order"));
            }
            // The last entry starting at or before the block.
            let found = (0..header.entries)
                .rev()
                .find(|&index| first(index) <= block);
            if let Some(next) = found.map_or(Some(0), |index| index.checked_add(1))
                && next < header.entries
            {
                limit = limit.min(first(next));
            }
            if depth == 0 {
                // Extents don't overlap: each starts after the one before
                // ends (Linux's `ext4_valid_extent_entries`).
                let length = |index: usize| match u16_at(entry(index), 4) {
                    length if length > MOST_WRITTEN => u64::from(length - MOST_WRITTEN),
                    length => u64::from(length),
                };
                if (1..header.entries)
                    .any(|index| first(index) < first(index - 1) + length(index - 1))
                {
                    return Err(Error::Corrupt("an extent tree's order"));
                }
                let Some(index) = found else {
                    return Ok(Mapped::Hole {
                        blocks: limit - block,
                    });
                };
                let unwritten = u16_at(entry(index), 4) > MOST_WRITTEN;
                let length = length(index);
                let entry = entry(index);
                let start = u64::from(u16_at(entry, 6)) << 32 | u64::from(u32_at(entry, 8));
                if length == 0 || !self.blocks_valid(start, length) {
                    return Err(Error::Corrupt("an extent"));
                }
                let into = block - first(index);
                if into >= length {
                    return Ok(Mapped::Hole {
                        blocks: limit - block,
                    });
                }
                let (start, blocks) = (start + into, length - into);
                return Ok(if unwritten {
                    Mapped::Unwritten { start, blocks }
                } else {
                    Mapped::Data { start, blocks }
                });
            }
            // Before the first entry: a hole until it.
            let Some(index) = found else {
                return Ok(Mapped::Hole {
                    blocks: limit - block,
                });
            };
            let entry = entry(index);
            let child = u64::from(u16_at(entry, 8)) << 32 | u64::from(u32_at(entry, 4));
            if !self.blocks_valid(child, 1) {
                return Err(Error::Corrupt("an extent tree's block"));
            }
            node = vec![0; self.superblock.block_size() as usize];
            self.read(self.offset(child, 0)?, &mut node)?;
            self.check_extent_block(inode, &node)?;
            depth -= 1;
        }
    }

    /// An extent node's header, checked: its mark, its entries within its
    /// room, its room within its bytes, and, for a node below the root,
    /// the depth its parent says, `depth`.
    pub(crate) fn extent_header(
        &self,
        node: &[u8],
        depth: Option<u16>,
    ) -> Result<Header, Error<D::Error>> {
        let header = Header {
            entries: usize::from(u16_at(node, 2)),
            room: usize::from(u16_at(node, 4)),
            depth: u16_at(node, 6),
        };
        if u16_at(node, 0) != EXTENT_MAGIC
            || header.room == 0
            || header.entries > header.room
            || ENTRY * (header.room + 1) > node.len()
            || depth.is_some_and(|depth| depth != header.depth)
        {
            return Err(Error::Corrupt("an extent tree's node"));
        }
        Ok(header)
    }

    /// An extent tree's block below the root: with `metadata_csum`, its
    /// checksum, in the 4 bytes after its room for entries, CRC32C from
    /// the inode's seed over what's before (Linux's
    /// `ext4_extent_block_csum`).
    pub(crate) fn check_extent_block(
        &self,
        inode: &Inode,
        node: &[u8],
    ) -> Result<(), Error<D::Error>> {
        if !self.superblock.has_metadata_checksums() {
            return Ok(());
        }
        let tail = ENTRY * (usize::from(u16_at(node, 4)) + 1);
        if tail + 4 > node.len() {
            return Err(Error::Corrupt("an extent tree's node"));
        }
        if crc32c(inode.checksum_seed(&self.superblock), &node[..tail]) != u32_at(node, tail) {
            return Err(Error::Checksum("an extent tree's block"));
        }
        Ok(())
    }

    /// Through the block map, as Linux's `ext4_ind_map_blocks`: the
    /// inode's 12 direct blocks, then one, two or three levels of blocks
    /// of block numbers. One block at a time.
    fn map_blocks(&self, inode: &Inode, block: u32) -> Result<Mapped, Error<D::Error>> {
        let per_block = u64::from(self.superblock.block_size() / 4);
        let area = inode.block_area();
        let mut rest = u64::from(block);
        // Which of the inode's 15, and the path below it.
        let mut path = [0u64; 3];
        let (slot, levels) = if rest < 12 {
            (rest as usize, 0)
        } else {
            rest -= 12;
            let mut levels = 1;
            let mut span = per_block;
            while rest >= span {
                rest -= span;
                levels += 1;
                span *= per_block;
                if levels > 3 {
                    return Err(Error::Corrupt("a block map's block number"));
                }
            }
            for level in (0..levels).rev() {
                path[level] = rest % per_block;
                rest /= per_block;
            }
            (11 + levels, levels)
        };
        let mut pointer = u64::from(u32_at(area, slot * 4));
        for &index in &path[..levels] {
            if pointer == 0 {
                break;
            }
            if !self.blocks_valid(pointer, 1) {
                return Err(Error::Corrupt("a block map's block"));
            }
            let mut number = [0; 4];
            self.read(self.offset(pointer, index * 4)?, &mut number)?;
            pointer = u64::from(u32::from_le_bytes(number));
        }
        if pointer == 0 {
            return Ok(Mapped::Hole { blocks: 1 });
        }
        if !self.blocks_valid(pointer, 1) {
            return Err(Error::Corrupt("a block map's block"));
        }
        Ok(Mapped::Data {
            start: pointer,
            blocks: 1,
        })
    }
}

pub(crate) fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
