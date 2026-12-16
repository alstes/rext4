//! Folders: files of entries, each a name and an inode's number.
//!
//! A folder's blocks are lists of entries, each saying how long it is
//! (`rec_len`), so the next can be found; a deleted entry's space joins
//! the one before, or, first in its block, has inode 0. With
//! `metadata_csum`, each block ends in a 12-byte entry of its own, inode
//! 0, holding the block's checksum.
//!
//! A folder bigger than a block is hashed (htree), with `dir_index`: its
//! first block's entries are `.` and `..`, the second taking the rest of
//! the block, over an index: each name's hash, and which block names
//! from that hash are in, sorted, so a name is found without reading the
//! whole folder. With two levels (three with `large_dir`), the index
//! points at blocks of more index, each looking, to code that doesn't
//! know of hashing, like a block whose only entry is unused. As Linux's
//! `fs/ext4/namei.c`; the kernel's documentation:
//! <https://docs.kernel.org/filesystems/ext4/directory.html>.

use alloc::vec;
use alloc::vec::Vec;

use crate::crc32c::crc32c;
use crate::features::{compat, incompat};
use crate::file::Mapped;
use crate::hash::{self, Algorithm};
use crate::inode::{Inode, Kind, flags};
use crate::{Disk, Error, Filesystem};

/// An entry in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The inode it leads to.
    pub inode: u32,
    /// Its name: any bytes but `/` and 0, up to 255 of them.
    pub name: Vec<u8>,
    /// What kind of file it leads to, as the entry says, with `filetype`.
    pub kind: Option<Kind>,
}

/// An entry as found in a block: its inode, its name, its kind.
type Found<'a> = (u32, &'a [u8], Option<Kind>);

/// An entry, with the folder's block it's in.
type Located = (u32, Entry);

/// The smallest entry: 8 bytes before the name, rounded up to 4.
pub(crate) const fn entry_size(name: usize) -> usize {
    (8 + name + 3) & !3
}

/// The checksum's entry, at the end of each block with `metadata_csum`.
pub(crate) const TAIL: usize = 12;
/// The kind its entry says, where a file's kind would be.
pub(crate) const TAIL_MARK: u8 = 0xde;

/// An index's entries: 8 bytes, a hash and a block; the first's hash's
/// place holding how many entries there are room for, and how many there
/// are.
pub(crate) const INDEX_ENTRY: usize = 8;
/// An index block's checksum, after its room for entries: 4 bytes kept
/// zero, then the checksum.
pub(crate) const INDEX_TAIL: usize = 8;

/// One level of a hashed folder's index, as `dx_probe` keeps it: the
/// block, where its entries start, how many, and which was taken.
pub(crate) struct Level {
    pub(crate) block: Vec<u8>,
    pub(crate) start: usize,
    pub(crate) count: usize,
    pub(crate) at: usize,
}

impl Level {
    pub(crate) fn hash(&self, index: usize) -> u32 {
        u32_at(&self.block, self.start + INDEX_ENTRY * index)
    }

    /// Which of the folder's blocks entry `index` points at: its low 28
    /// bits, as Linux's `dx_get_block`.
    pub(crate) fn pointer(&self, index: usize) -> u32 {
        u32_at(&self.block, self.start + INDEX_ENTRY * index + 4) & 0x0fff_ffff
    }
}

impl<D: Disk> Filesystem<D> {
    /// All of folder `directory`'s entries, `.` and `..` with them, as
    /// they're kept, block by block.
    pub fn read_dir(&self, directory: &Inode) -> Result<Vec<Entry>, Error<D::Error>> {
        self.expect_directory(directory)?;
        let mut entries = Vec::new();
        for number in 0..self.directory_blocks(directory)? {
            let Some(block) = self.directory_block(directory, number)? else {
                continue;
            };
            for (inode, name, kind) in self.entries(directory, number, &block)? {
                entries.push(Entry {
                    inode,
                    name: name.to_vec(),
                    kind,
                });
            }
        }
        Ok(entries)
    }

    /// The entry named `name` in folder `directory`, if there is one, as
    /// Linux's `__ext4_find_entry`: `.` and `..` in its first block;
    /// others through its index, if it's hashed (`ext4_dx_find_entry`);
    /// else, or if the index isn't one Linux would use, through all its
    /// blocks, as Linux falls back too.
    pub fn find(&self, directory: &Inode, name: &[u8]) -> Result<Option<Entry>, Error<D::Error>> {
        Ok(self
            .find_with_block(directory, name)?
            .map(|(_, entry)| entry))
    }

    /// As `find`, with which of the folder's blocks the entry is in, as
    /// Linux's `__ext4_find_entry` gives its buffer, so it's changed
    /// there without looking through the others.
    pub(crate) fn find_with_block(
        &self,
        directory: &Inode,
        name: &[u8],
    ) -> Result<Option<Located>, Error<D::Error>> {
        self.expect_directory(directory)?;
        if name.is_empty() || name.len() > 255 {
            return Ok(None);
        }
        // `.` and `..` are only in the first block, hashed or not.
        if name == b"." || name == b".." {
            return Ok(self
                .find_in_block(directory, 0, name)?
                .map(|found| (0, found)));
        }
        let hashed = self.superblock.features().compat & compat::DIR_INDEX != 0
            && directory.flags() & flags::INDEX != 0;
        if hashed && let Some(found) = self.find_hashed(directory, name)? {
            return Ok(found);
        }
        for number in 0..self.directory_blocks(directory)? {
            if let Some(found) = self.find_in_block(directory, number, name)? {
                return Ok(Some((number, found)));
            }
        }
        Ok(None)
    }

    fn expect_directory(&self, directory: &Inode) -> Result<(), Error<D::Error>> {
        match directory.kind() {
            Some(Kind::Directory) => Ok(()),
            _ => Err(Error::NotDirectory),
        }
    }

    /// How many blocks a folder has.
    pub(crate) fn directory_blocks(&self, directory: &Inode) -> Result<u32, Error<D::Error>> {
        let blocks = directory
            .size()
            .div_ceil(u64::from(self.superblock.block_size()));
        u32::try_from(blocks).map_err(|_| Error::Corrupt("a folder's size"))
    }

    /// A folder's block `number`, or `None` for a hole, which Linux
    /// passes over.
    pub(crate) fn directory_block(
        &self,
        directory: &Inode,
        number: u32,
    ) -> Result<Option<Vec<u8>>, Error<D::Error>> {
        match self.map(directory, number)? {
            Mapped::Data { start, .. } => {
                let mut block = vec![0; self.superblock.block_size() as usize];
                self.read(self.offset(start, 0)?, &mut block)?;
                Ok(Some(block))
            }
            Mapped::Unwritten { .. } | Mapped::Hole { .. } => Ok(None),
        }
    }

    /// Folder block `number`'s entries in use: inode, name and kind; the
    /// block's checksum checked first. A hashed folder's index blocks,
    /// which have none, as `ext4_readdir` reads them linearly.
    fn entries<'a>(
        &self,
        directory: &Inode,
        number: u32,
        block: &'a [u8],
    ) -> Result<Vec<Found<'a>>, Error<D::Error>> {
        if self.is_index_block(directory, number, block) {
            self.check_index_block(directory, block)?;
        } else {
            self.check_entries_block(directory, block)?;
        }
        let with_kinds = self.superblock.features().incompat & incompat::FILETYPE != 0;
        let mut entries = Vec::new();
        let mut at = 0;
        while at < block.len() {
            let length = self.entry_length(block, at)?;
            let inode = u32_at(block, at);
            let name_length = usize::from(block[at + 6]);
            if inode != 0 {
                let name = &block[at + 8..at + 8 + name_length];
                let kind = if with_kinds {
                    kind(block[at + 7])
                } else {
                    None
                };
                entries.push((inode, name, kind));
            }
            at += length;
        }
        Ok(entries)
    }

    /// The entry at `at`'s length, checked as Linux's
    /// `__ext4_check_dir_entry` checks it: long enough, for its name too,
    /// a multiple of 4, inside the block, not leaving less than an entry
    /// at its end, and its inode one there is.
    pub(crate) fn entry_length(&self, block: &[u8], at: usize) -> Result<usize, Error<D::Error>> {
        if at + 8 > block.len() {
            return Err(Error::Corrupt("a folder's entry"));
        }
        let length = record_length(u16_at(block, at + 4), block.len());
        let next = at + length;
        if length < entry_size(1)
            || !length.is_multiple_of(4)
            || length < entry_size(usize::from(block[at + 6]))
            || next > block.len()
            || (next > block.len() - entry_size(1) && next != block.len())
            || u32_at(block, at) > self.superblock.inodes()
        {
            return Err(Error::Corrupt("a folder's entry"));
        }
        Ok(length)
    }

    /// Whether block `number` of `directory` is a hashed folder's index:
    /// its first block, or a block whose one entry is unused and takes it
    /// all (Linux's `is_dx_internal_node`).
    pub(crate) fn is_index_block(&self, directory: &Inode, number: u32, block: &[u8]) -> bool {
        if self.superblock.features().compat & compat::DIR_INDEX == 0
            || directory.flags() & flags::INDEX == 0
        {
            return false;
        }
        number == 0
            || (u32_at(block, 0) == 0
                && record_length(u16_at(block, 4), block.len()) == block.len())
    }

    /// A block of entries' checksum, with `metadata_csum`: in its last
    /// entry, CRC32C from the folder's inode's seed over the block before
    /// it (Linux's `ext4_dirblock_csum_verify`).
    pub(crate) fn check_entries_block(
        &self,
        directory: &Inode,
        block: &[u8],
    ) -> Result<(), Error<D::Error>> {
        if !self.superblock.has_metadata_checksums() {
            return Ok(());
        }
        let tail = block.len() - TAIL;
        if u32_at(block, tail) != 0
            || u16_at(block, tail + 4) != TAIL as u16
            || block[tail + 6] != 0
            || block[tail + 7] != TAIL_MARK
        {
            return Err(Error::Checksum("a folder's block"));
        }
        if crc32c(directory.checksum_seed(&self.superblock), &block[..tail])
            != u32_at(block, tail + 8)
        {
            return Err(Error::Checksum("a folder's block"));
        }
        Ok(())
    }

    /// Where an index block's entries start: after the root's `.`, `..`
    /// and the index's information, or after an internal block's one
    /// unused entry.
    pub(crate) fn index_start(&self, number_is_root: bool, block: &[u8]) -> usize {
        if number_is_root {
            0x18 + usize::from(block[0x1d])
        } else {
            8
        }
    }

    /// An index block's checksum, with `metadata_csum`: after its room for
    /// entries, CRC32C from the folder's inode's seed over the block up to
    /// its last entry, then the 4 bytes kept zero, then a zero checksum
    /// (Linux's `ext4_dx_csum`).
    pub(crate) fn check_index_block(
        &self,
        directory: &Inode,
        block: &[u8],
    ) -> Result<(), Error<D::Error>> {
        if !self.superblock.has_metadata_checksums() {
            return Ok(());
        }
        let root = record_length(u16_at(block, 4), block.len()) != block.len();
        let start = self.index_start(root, block);
        if start + 4 > block.len() {
            return Err(Error::Corrupt("a folder's index"));
        }
        let (room, count) = (
            usize::from(u16_at(block, start)),
            usize::from(u16_at(block, start + 2)),
        );
        let tail = start + INDEX_ENTRY * room;
        if count > room || tail + INDEX_TAIL > block.len() {
            return Err(Error::Checksum("a folder's index"));
        }
        let mut crc = crc32c(
            directory.checksum_seed(&self.superblock),
            &block[..start + INDEX_ENTRY * count],
        );
        crc = crc32c(crc, &block[tail..tail + 4]);
        crc = crc32c(crc, &[0; 4]);
        if crc != u32_at(block, tail + 4) {
            return Err(Error::Checksum("a folder's index"));
        }
        Ok(())
    }

    /// `name`'s entry in block `number` of `directory`, if there.
    fn find_in_block(
        &self,
        directory: &Inode,
        number: u32,
        name: &[u8],
    ) -> Result<Option<Entry>, Error<D::Error>> {
        let Some(block) = self.directory_block(directory, number)? else {
            return Ok(None);
        };
        Ok(self
            .entries(directory, number, &block)?
            .into_iter()
            .find(|(_, found, _)| *found == name)
            .map(|(inode, name, kind)| Entry {
                inode,
                name: name.to_vec(),
                kind,
            }))
    }

    /// Through a hashed folder's index, as Linux's `dx_probe`, then the
    /// block it points at, and the next, while their hashes continue from
    /// it, as `ext4_htree_next_block`. `None` if the index isn't one
    /// Linux would use (its `ERR_BAD_DX_DIR`), so the caller looks through
    /// all the blocks; else whether it was found.
    fn find_hashed(
        &self,
        directory: &Inode,
        name: &[u8],
    ) -> Result<Option<Option<Located>>, Error<D::Error>> {
        let Some(root) = self.directory_block(directory, 0)? else {
            return Ok(None);
        };
        // The root: `.`, `..`, then the index's information, at 0x18:
        // 4 bytes kept zero, the hash's algorithm, the information's
        // length, how many levels below, and flags.
        let algorithm = match root[0x1c] {
            0 => Algorithm::Legacy,
            1 => Algorithm::HalfMd4,
            2 => Algorithm::Tea,
            _ => return Ok(None),
        };
        let levels = usize::from(root[0x1e]);
        let most = if self.superblock.features().incompat & incompat::LARGEDIR != 0 {
            3
        } else {
            2
        };
        if u32_at(&root, 0x18) != 0 || levels >= most || root[0x1d] != 8 {
            return Ok(None);
        }
        let (hash, _) = hash::hash(
            algorithm,
            self.superblock.unsigned_hash(),
            self.superblock.hash_seed(),
            name,
        );
        self.check_index_block(directory, &root)?;
        let mut path: Vec<Level> = Vec::new();
        let mut block = root;
        let mut start = self.index_start(true, &block);
        loop {
            let Some(level) = self.index_level(block, start, hash) else {
                return Ok(None);
            };
            let pointer = level.pointer(level.at);
            path.push(level);
            if path.len() > levels {
                break;
            }
            let Some(next) = self.directory_block(directory, pointer)? else {
                return Ok(None);
            };
            if !self.is_index_block(directory, pointer, &next) {
                return Ok(None);
            }
            self.check_index_block(directory, &next)?;
            block = next;
            start = self.index_start(false, &block);
        }
        loop {
            let leaf = path.last().unwrap();
            let number = leaf.pointer(leaf.at);
            if let Some(found) = self.find_in_block(directory, number, name)? {
                return Ok(Some(Some((number, found))));
            }
            // The next leaf, if its hash continues this one's.
            if !self.next_leaf(directory, &mut path, hash, levels)? {
                return Ok(Some(None));
            }
        }
    }

    /// An index block's level: its entries checked, and the last whose
    /// hash is at most `hash` taken. `None` if its room isn't what Linux
    /// expects there (`dx_root_limit`, `dx_node_limit`: the rest of the
    /// block, less the checksum's tail), or it has no entries, or too
    /// many.
    pub(crate) fn index_level(&self, block: Vec<u8>, start: usize, hash: u32) -> Option<Level> {
        if start + 4 > block.len() {
            return None;
        }
        let tail = if self.superblock.has_metadata_checksums() {
            INDEX_TAIL
        } else {
            0
        };
        let room = (block.len() - start - tail) / INDEX_ENTRY;
        let (limit, count) = (
            usize::from(u16_at(&block, start)),
            usize::from(u16_at(&block, start + 2)),
        );
        if limit != room || count == 0 || count > limit {
            return None;
        }
        let mut level = Level {
            block,
            start,
            count,
            at: 0,
        };
        // Entry 0 has no hash: it takes all below entry 1's.
        level.at = (1..count)
            .rev()
            .find(|&index| level.hash(index) <= hash)
            .unwrap_or(0);
        Some(level)
    }

    /// Move `path`, `levels` deep below the root, to the next leaf, if
    /// its first hash, but for its low bit, is `hash`: a name's hash may
    /// have spilled into it. As Linux's `ext4_htree_next_block`.
    fn next_leaf(
        &self,
        directory: &Inode,
        path: &mut Vec<Level>,
        hash: u32,
        levels: usize,
    ) -> Result<bool, Error<D::Error>> {
        // The deepest level with an entry after the one taken.
        let mut depth = path.len();
        loop {
            if depth == 0 {
                return Ok(false);
            }
            depth -= 1;
            if path[depth].at + 1 < path[depth].count {
                break;
            }
        }
        path[depth].at += 1;
        if path[depth].hash(path[depth].at) & !1 != hash {
            return Ok(false);
        }
        // Down again, from each level's first entry.
        path.truncate(depth + 1);
        while path.len() <= levels {
            let parent = path.last().unwrap();
            let pointer = parent.pointer(parent.at);
            let Some(block) = self.directory_block(directory, pointer)? else {
                return Err(Error::Corrupt("a folder's index"));
            };
            self.check_index_block(directory, &block)?;
            let start = self.index_start(false, &block);
            let Some(mut level) = self.index_level(block, start, 0) else {
                return Err(Error::Corrupt("a folder's index"));
            };
            level.at = 0;
            path.push(level);
        }
        Ok(true)
    }
}

/// An entry's length, as kept: in 16 bits, so with 64 KiB blocks, a
/// whole block's is 0 or 65535, and longer ones carry their top bits in
/// the bottom two (Linux's `ext4_rec_len_from_disk`).
pub(crate) fn record_length(kept: u16, block_size: usize) -> usize {
    let kept = usize::from(kept);
    if block_size < 65536 {
        kept
    } else if kept == 65535 || kept == 0 {
        block_size
    } else {
        (kept & 65532) | ((kept & 3) << 16)
    }
}

/// The kind of file an entry says, with `filetype`.
fn kind(kept: u8) -> Option<Kind> {
    Some(match kept {
        1 => Kind::Regular,
        2 => Kind::Directory,
        3 => Kind::CharacterDevice,
        4 => Kind::BlockDevice,
        5 => Kind::Fifo,
        6 => Kind::Socket,
        7 => Kind::Symlink,
        _ => return None,
    })
}

pub(crate) fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
