//! Entries added to hashed folders, as Linux's `ext4_dx_add_entry`: the
//! name's hash leads through the index to the block its entry belongs
//! in (see `directory.rs`); if that's full, it's split in two by hash,
//! as `do_split`, the upper half moved to a new block at the folder's
//! end, and the index told; if the index's block is full too, it's split
//! first, or, if every level up is, the index gets a level more, and it
//! all starts again. A plain folder whose one block is full is made
//! hashed first, as Linux's `make_indexed_dir`.

use alloc::vec;
use alloc::vec::Vec;

use crate::directory::{INDEX_ENTRY, INDEX_TAIL, entry_size, u16_at, u32_at};
use crate::features::incompat;
use crate::hash::{self, Algorithm};
use crate::inode::{Inode, Kind};
use crate::{Error, Filesystem, Writable};

/// A level of the index, on the way to a name's block: which of the
/// folder's blocks it is, the block, where its entries start, how many
/// it has and has room for, and which was taken.
struct Frame {
    number: u32,
    block: Vec<u8>,
    start: usize,
    count: usize,
    room: usize,
    at: usize,
}

impl Frame {
    fn hash(&self, index: usize) -> u32 {
        u32_at(&self.block, self.start + INDEX_ENTRY * index)
    }

    fn set_count(&mut self, count: usize) {
        self.count = count;
        let at = self.start + 2;
        self.block[at..at + 2].copy_from_slice(&(count as u16).to_le_bytes());
    }

    /// Insert an entry after the one taken, as Linux's `dx_insert_block`:
    /// those after moved up one.
    fn insert(&mut self, hash: u32, pointer: u32) {
        let from = self.start + INDEX_ENTRY * (self.at + 1);
        let end = self.start + INDEX_ENTRY * self.count;
        self.block.copy_within(from..end, from + INDEX_ENTRY);
        self.block[from..from + 4].copy_from_slice(&hash.to_le_bytes());
        self.block[from + 4..from + 8].copy_from_slice(&pointer.to_le_bytes());
        self.set_count(self.count + 1);
    }
}

impl<D: Writable> Filesystem<D> {
    /// Add an entry for `inode`, `name`, of `kind`, to hashed folder
    /// `directory`.
    pub(crate) fn add_hashed_entry(
        &mut self,
        directory: &mut Inode,
        name: &[u8],
        inode: u32,
        kind: Kind,
    ) -> Result<(), Error<D::Error>> {
        loop {
            let (algorithm, mut frames) = self.probe(directory, name)?;
            let hash = self.name_hash(algorithm, name);
            let leaf_number = {
                let frame = frames.last().unwrap();
                u32_at(&frame.block, frame.start + INDEX_ENTRY * frame.at + 4) & 0x0fff_ffff
            };
            let Some(mut leaf) = self.directory_block(directory, leaf_number)? else {
                return Err(Error::Corrupt("a folder's index"));
            };
            self.check_entries_block(directory, &leaf)?;
            if self.add_to_block(&mut leaf, name, inode, kind)? {
                return self.write_entries_block(directory, leaf_number, &mut leaf);
            }
            let last = frames.len() - 1;
            if frames[last].count == frames[last].room {
                // Room made in the index first, then again from the top.
                self.split_index(directory, &mut frames)?;
                continue;
            }
            return self.split_leaf(
                directory,
                &mut frames,
                leaf_number,
                leaf,
                hash,
                name,
                inode,
                kind,
            );
        }
    }

    /// Plain folder `directory`, whose one block, `block`, is full, made
    /// hashed, as Linux's `make_indexed_dir`: the entries after `.` and
    /// `..` moved to a new block, the second; the first, the index's root,
    /// `..` taking the rest of it, then the index's information, its hash
    /// the filesystem's default, and one entry, for the second block; then
    /// that block split in two by hash, as a full one is, and the new
    /// entry, `name`, for `inode`, of `kind`, added to its half.
    pub(crate) fn make_indexed(
        &mut self,
        directory: &mut Inode,
        mut block: Vec<u8>,
        name: &[u8],
        inode: u32,
        kind: Kind,
    ) -> Result<(), Error<D::Error>> {
        let block_size = block.len();
        let end = self.entries_end();
        // `.`, then `..`, each where Linux puts them.
        let dot = self.entry_length(&block, 0)?;
        let dot_dot = self.entry_length(&block, dot)?;
        let after = dot + dot_dot;
        if &block[8..8 + usize::from(block[6])] != b"."
            || &block[dot + 8..dot + 8 + usize::from(block[dot + 6])] != b".."
            || after >= end
        {
            return Err(Error::Corrupt("a folder's first block"));
        }
        // The rest, as they are, at the start of a new block; its last
        // entry reaching to its end, which is `after` bytes further.
        let mut leaf = vec![0; block_size];
        leaf[..end - after].copy_from_slice(&block[after..end]);
        let mut at = 0;
        loop {
            let length = self.entry_length(&leaf, at)?;
            if at + length >= end - after {
                let kept = crate::create::record_length_kept(end - at, block_size);
                leaf[at + 4..at + 6].copy_from_slice(&kept.to_le_bytes());
                break;
            }
            at += length;
        }
        self.seal_entries_block(directory, &mut leaf);
        // The root: `.` as it was, 12 bytes; `..` to the block's end.
        let dot_size = entry_size(1);
        block[4..6].copy_from_slice(&(dot_size as u16).to_le_bytes());
        let rest = crate::create::record_length_kept(block_size - dot_size, block_size);
        block[dot_size + 4..dot_size + 6].copy_from_slice(&rest.to_le_bytes());
        if dot != dot_size {
            block.copy_within(dot..dot + entry_size(2), dot_size);
        }
        block[dot_size * 2..].fill(0);
        // The index's information: none reserved, the hash, its length,
        // no levels below; then its first entry, room and count, for
        // block 1.
        let algorithm = self.superblock.default_hash();
        block[0x18..0x1c].fill(0);
        block[0x1c] = algorithm;
        block[0x1d] = 8;
        block[0x1e] = 0;
        block[0x1f] = 0;
        let start = 0x20;
        let tail = if self.superblock.has_metadata_checksums() {
            INDEX_TAIL
        } else {
            0
        };
        let room = (block_size - start - tail) / INDEX_ENTRY;
        block[start..start + 2].copy_from_slice(&(room as u16).to_le_bytes());
        block[start + 4..start + 8].copy_from_slice(&1_u32.to_le_bytes());
        let mut root = Frame {
            number: 0,
            block,
            start,
            count: 0,
            room,
            at: 0,
        };
        root.set_count(1);
        directory.set_flags(directory.flags() | crate::inode::flags::INDEX);
        self.add_block(directory, &leaf)?;
        self.write_index(directory, &mut root)?;
        self.write_inode(directory)?;
        let algorithm = match algorithm {
            0 => Algorithm::Legacy,
            1 => Algorithm::HalfMd4,
            _ => Algorithm::Tea,
        };
        let hash = self.name_hash(algorithm, name);
        self.split_leaf(directory, &mut [root], 1, leaf, hash, name, inode, kind)
    }

    /// A name's hash, as the folder's index sorts them.
    fn name_hash(&self, algorithm: Algorithm, name: &[u8]) -> u32 {
        let superblock = &self.superblock;
        hash::hash(
            algorithm,
            superblock.unsigned_hash(),
            superblock.hash_seed(),
            name,
        )
        .0
    }

    /// The index's levels from the root to the one pointing at `name`'s
    /// block, as Linux's `dx_probe`, and its hash's algorithm. An index
    /// Linux wouldn't use is corrupt: with checksums, Linux won't fall
    /// back to treating the folder as plain, nor does rext4.
    fn probe(
        &self,
        directory: &Inode,
        name: &[u8],
    ) -> Result<(Algorithm, Vec<Frame>), Error<D::Error>> {
        let corrupt = Error::Corrupt("a folder's index");
        let root = self
            .directory_block(directory, 0)?
            .ok_or(Error::Corrupt("a folder's index"))?;
        let algorithm = match root[0x1c] {
            0 => Algorithm::Legacy,
            1 => Algorithm::HalfMd4,
            2 => Algorithm::Tea,
            _ => return Err(corrupt),
        };
        let levels = usize::from(root[0x1e]);
        if u32_at(&root, 0x18) != 0 || root[0x1d] != 8 || levels >= self.most_levels() {
            return Err(corrupt);
        }
        let hash = self.name_hash(algorithm, name);
        let mut frames = Vec::new();
        let (mut number, mut block) = (0, root);
        loop {
            self.check_index_block(directory, &block)?;
            let start = self.index_start(number == 0, &block);
            let room = usize::from(u16_at(&block, start));
            let level = self
                .index_level(block, start, hash)
                .ok_or(Error::Corrupt("a folder's index"))?;
            let pointer = level.pointer(level.at);
            frames.push(Frame {
                number,
                block: level.block,
                start,
                count: level.count,
                room,
                at: level.at,
            });
            if frames.len() > levels {
                return Ok((algorithm, frames));
            }
            number = pointer;
            block = self
                .directory_block(directory, number)?
                .ok_or(Error::Corrupt("a folder's index"))?;
            if !self.is_index_block(directory, number, &block) {
                return Err(Error::Corrupt("a folder's index"));
            }
        }
    }

    /// How many levels an index may have: 2, or 3 with `large_dir`.
    fn most_levels(&self) -> usize {
        if self.superblock.features().incompat & incompat::LARGEDIR != 0 {
            3
        } else {
            2
        }
    }

    /// How many entries an index block below the root has room for: the
    /// block, less its one unused entry's 8 bytes and the checksum's
    /// tail (Linux's `dx_node_limit`).
    fn node_room(&self) -> usize {
        let tail = if self.superblock.has_metadata_checksums() {
            INDEX_TAIL
        } else {
            0
        };
        (self.superblock.block_size() as usize - 8 - tail) / INDEX_ENTRY
    }

    /// An index block's checksum, with `metadata_csum`, as reading checks
    /// it: CRC32C from the folder's inode's seed over its entries, then
    /// the 4 bytes kept zero, then a zero checksum, in its tail.
    fn seal_index(&self, directory: &Inode, frame: &mut Frame) {
        if !self.superblock.has_metadata_checksums() {
            return;
        }
        let tail = frame.start + INDEX_ENTRY * frame.room;
        frame.block[tail..tail + INDEX_TAIL].fill(0);
        let seed = directory.checksum_seed(&self.superblock);
        let mut crc = crate::crc32c::crc32c(
            seed,
            &frame.block[..frame.start + INDEX_ENTRY * frame.count],
        );
        crc = crate::crc32c::crc32c(crc, &[0; 8]);
        frame.block[tail + 4..tail + 8].copy_from_slice(&crc.to_le_bytes());
    }

    /// A hashed folder's first block, its index's root, sealed again,
    /// as after its `..` changed.
    pub(crate) fn seal_root(&self, directory: &Inode, block: &mut Vec<u8>) {
        let start = self.index_start(true, block);
        let mut frame = Frame {
            number: 0,
            start,
            count: usize::from(u16_at(block, start + 2)),
            room: usize::from(u16_at(block, start)),
            block: core::mem::take(block),
            at: 0,
        };
        self.seal_index(directory, &mut frame);
        *block = frame.block;
    }

    /// Write an index block, sealed.
    fn write_index(&mut self, directory: &Inode, frame: &mut Frame) -> Result<(), Error<D::Error>> {
        self.seal_index(directory, frame);
        let crate::Mapped::Data { start, .. } = self.map(directory, frame.number)? else {
            return Err(Error::Corrupt("a folder's index"));
        };
        self.write(self.offset(start, 0)?, &frame.block)
    }

    /// A new index block, at the folder's end, holding `entries`, the
    /// bytes of so many entries: its one unused entry, the whole block,
    /// then its room and count, as Linux's `dx_node`. Its frame.
    fn new_index_block(
        &mut self,
        directory: &mut Inode,
        entries: &[u8],
    ) -> Result<Frame, Error<D::Error>> {
        let block_size = self.superblock.block_size() as usize;
        let number = (directory.size() / block_size as u64) as u32;
        let mut block = vec![0; block_size];
        let whole = crate::create::record_length_kept(block_size, block_size);
        block[4..6].copy_from_slice(&whole.to_le_bytes());
        block[8..8 + entries.len()].copy_from_slice(entries);
        let room = self.node_room();
        block[8..10].copy_from_slice(&(room as u16).to_le_bytes());
        let mut frame = Frame {
            number,
            block,
            start: 8,
            count: 0,
            room,
            at: 0,
        };
        frame.set_count(entries.len() / INDEX_ENTRY);
        self.seal_index(directory, &mut frame);
        self.add_block(directory, &frame.block)?;
        Ok(frame)
    }

    /// Room made in the deepest index block, full, as Linux does: the
    /// first level up with room gets an entry for a new block holding the
    /// full one's upper half; if none has, the root's entries move to a
    /// new block below it, a level more. `NoSpace` past the most levels.
    fn split_index(
        &mut self,
        directory: &mut Inode,
        frames: &mut [Frame],
    ) -> Result<(), Error<D::Error>> {
        // The highest full level, below one with room, if any.
        let mut full = frames.len() - 1;
        while full > 0 && frames[full - 1].count == frames[full - 1].room {
            full -= 1;
        }
        if full == 0 {
            // Every level full, the root too: a level more.
            if frames.len() == self.most_levels() {
                return Err(Error::NoSpace);
            }
            let root = &frames[0];
            let entries = root.block[root.start..root.start + INDEX_ENTRY * root.count].to_vec();
            let mut node = self.new_index_block(directory, &entries)?;
            // Its room and count, where the root kept its own.
            let room = self.node_room() as u16;
            node.block[8..10].copy_from_slice(&room.to_le_bytes());
            self.write_index(directory, &mut node)?;
            let root = &mut frames[0];
            root.set_count(1);
            let at = root.start + 4;
            root.block[at..at + 4].copy_from_slice(&node.number.to_le_bytes());
            root.block[0x1e] += 1;
            self.write_index(directory, root)?;
            return Ok(());
        }
        let frame = &frames[full];
        let first = frame.count / 2;
        let hash = frame.hash(first);
        let upper = frame.block
            [frame.start + INDEX_ENTRY * first..frame.start + INDEX_ENTRY * frame.count]
            .to_vec();
        let mut node = self.new_index_block(directory, &upper)?;
        let room = self.node_room() as u16;
        node.block[8..10].copy_from_slice(&room.to_le_bytes());
        self.write_index(directory, &mut node)?;
        frames[full].set_count(first);
        self.write_index(directory, &mut frames[full])?;
        let parent = &mut frames[full - 1];
        parent.insert(hash, node.number);
        self.write_index(directory, parent)
    }

    /// Split the full leaf `number`, `block`, as Linux's `do_split`: its
    /// entries sorted by hash, the upper ones, about half the bytes, moved
    /// to a new block; the index told where it starts, its hash with the
    /// low bit set if the hash before it is the same, so a search
    /// continues into it; and the new entry added to whichever half its
    /// hash belongs in.
    #[allow(clippy::too_many_arguments)]
    fn split_leaf(
        &mut self,
        directory: &mut Inode,
        frames: &mut [Frame],
        number: u32,
        block: Vec<u8>,
        hash: u32,
        name: &[u8],
        inode: u32,
        kind: Kind,
    ) -> Result<(), Error<D::Error>> {
        let block_size = block.len();
        let end = self.entries_end();
        let algorithm = match frames[0].block[0x1c] {
            0 => Algorithm::Legacy,
            1 => Algorithm::HalfMd4,
            _ => Algorithm::Tea,
        };
        // The entries in use: hash, and bytes as they are, shortened.
        let mut map: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut at = 0;
        while at < end {
            let length = self.entry_length(&block, at)?;
            if u32_at(&block, at) != 0 {
                let size = entry_size(usize::from(block[at + 6]));
                let entry_name = &block[at + 8..at + 8 + usize::from(block[at + 6])];
                map.push((
                    self.name_hash(algorithm, entry_name),
                    block[at..at + size].to_vec(),
                ));
            }
            at += length;
        }
        map.sort_by_key(|(hash, _)| *hash);
        // From the top, while more than half of an entry would be in the
        // block's upper half.
        let count = map.len();
        let mut size = 0;
        let mut moved = 0;
        let mut index = count;
        while index > 0 {
            let entry = map[index - 1].1.len();
            if size + entry / 2 > block_size / 2 {
                break;
            }
            size += entry;
            moved += 1;
            index -= 1;
        }
        // A full block has at least two entries; each half keeps one.
        let split = if index > 0 { count - moved } else { count / 2 };
        let split = split.clamp(1, count - 1);
        let split_hash = map[split].0;
        let continued = u32::from(split_hash == map[split - 1].0);
        let pack = |entries: &[(u32, Vec<u8>)]| {
            let mut packed = vec![0; block_size];
            let mut at = 0;
            for (index, (_, bytes)) in entries.iter().enumerate() {
                packed[at..at + bytes.len()].copy_from_slice(bytes);
                let length = if index + 1 == entries.len() {
                    end - at
                } else {
                    bytes.len()
                };
                let kept = crate::create::record_length_kept(length, block_size);
                packed[at + 4..at + 6].copy_from_slice(&kept.to_le_bytes());
                at += bytes.len();
            }
            packed
        };
        let mut lower = pack(&map[..split]);
        let mut upper = pack(&map[split..]);
        let new_number = (directory.size() / block_size as u64) as u32;
        if hash >= split_hash {
            if !self.add_to_block(&mut upper, name, inode, kind)? {
                return Err(Error::Corrupt("a folder's split block"));
            }
        } else if !self.add_to_block(&mut lower, name, inode, kind)? {
            return Err(Error::Corrupt("a folder's split block"));
        }
        self.seal_entries_block(directory, &mut upper);
        self.add_block(directory, &upper)?;
        self.write_entries_block(directory, number, &mut lower)?;
        let frame = frames.last_mut().unwrap();
        frame.insert(split_hash + continued, new_number);
        self.write_index(directory, frame)
    }
}
