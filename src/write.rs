//! Writing files' data, through extents (see `file.rs` for how they're
//! kept): written over, grown, holes filled, unwritten blocks written,
//! and cut shorter, as Linux's `ext4_file_write_iter` and `ext4_truncate`
//! leave a file. ext2 and 3's block maps aren't written.
//!
//! A file's extents are read into a list, the list changed, and the tree
//! written again from it: in the inode, if four fit, else in blocks of
//! their own, each level's entries pointing at the blocks below, as
//! Linux's would be. Linux changes the tree in place, which is faster;
//! this is simpler, and the same on the disk.

use alloc::vec;
use alloc::vec::Vec;

use crate::crc32c::crc32c;
use crate::file::{ENTRY, EXTENT_MAGIC, MOST_DEPTH, MOST_WRITTEN, u16_at, u32_at};
use crate::inode::{Inode, Kind, Timestamp, flags};
use crate::{Error, Filesystem, Writable};

/// An extent: `length` blocks of a file from its block `first`, on the
/// disk from `start`; unwritten ones read as zeros.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Extent {
    pub(crate) first: u32,
    pub(crate) start: u64,
    pub(crate) length: u32,
    pub(crate) unwritten: bool,
}

impl Extent {
    fn end(&self) -> u64 {
        u64::from(self.first) + u64::from(self.length)
    }

    /// The most blocks one extent holds: 32,768 written, one less
    /// unwritten, as its length's top values say unwritten.
    fn most(unwritten: bool) -> u32 {
        u32::from(MOST_WRITTEN) - u32::from(unwritten)
    }
}

/// A file's extents, in order, and its tree's blocks below the root.
type Tree = (Vec<Extent>, Vec<u64>);

/// How many extents, or index entries, the inode's 60 bytes hold.
const IN_INODE: usize = 4;

/// The block number past a file's last: 2³² blocks.
const BLOCKS_END: u64 = 1 << 32;

impl<D: Writable> Filesystem<D> {
    /// Write `inode` to its place in the inode table, its checksum first.
    pub(crate) fn write_inode(&mut self, inode: &mut Inode) -> Result<(), Error<D::Error>> {
        inode.seal(&self.superblock);
        let at = self.inode_place(inode.number())?;
        self.write(at, inode.bytes())
    }

    /// `inode`'s extents, in order, and its tree's blocks below the root,
    /// each node checked as reading checks it.
    pub(crate) fn extents(&self, inode: &Inode) -> Result<Tree, Error<D::Error>> {
        let mut extents = Vec::new();
        let mut blocks = Vec::new();
        let root = inode.block_area().to_vec();
        let header = self.extent_header(&root, None)?;
        if header.room > IN_INODE || header.depth > MOST_DEPTH {
            return Err(Error::Corrupt("an extent tree's root"));
        }
        // Nodes still to read, last first, each with its depth.
        let mut nodes = vec![(root, header.depth)];
        while let Some((node, depth)) = nodes.pop() {
            let header = self.extent_header(&node, Some(depth))?;
            let entry = |index: usize| &node[ENTRY * (index + 1)..ENTRY * (index + 2)];
            if depth == 0 {
                for index in 0..header.entries {
                    let entry = entry(index);
                    let length = u16_at(entry, 4);
                    let unwritten = length > MOST_WRITTEN;
                    let extent = Extent {
                        first: u32_at(entry, 0),
                        start: u64::from(u16_at(entry, 6)) << 32 | u64::from(u32_at(entry, 8)),
                        length: u32::from(if unwritten {
                            length - MOST_WRITTEN
                        } else {
                            length
                        }),
                        unwritten,
                    };
                    if extent.length == 0
                        || extents
                            .last()
                            .is_some_and(|last: &Extent| last.end() > u64::from(extent.first))
                    {
                        return Err(Error::Corrupt("an extent tree's order"));
                    }
                    extents.push(extent);
                }
                continue;
            }
            for index in (0..header.entries).rev() {
                let entry = entry(index);
                let child = u64::from(u16_at(entry, 8)) << 32 | u64::from(u32_at(entry, 4));
                let mut block = vec![0; self.superblock.block_size() as usize];
                self.read(self.offset(child, 0)?, &mut block)?;
                self.check_extent_block(inode, &block)?;
                blocks.push(child);
                nodes.push((block, depth - 1));
            }
        }
        Ok((extents, blocks))
    }

    /// Write `extents` as `inode`'s tree, the blocks of its old one,
    /// `old`, given back first: how many blocks the new one takes.
    fn store_extents(
        &mut self,
        inode: &mut Inode,
        extents: &[Extent],
        old: &[u64],
    ) -> Result<u64, Error<D::Error>> {
        for &block in old {
            self.free_blocks(block, 1)?;
        }
        // Next to each other on the disk and in the file, and alike:
        // one extent, as long as one holds.
        let mut merged: Vec<Extent> = Vec::with_capacity(extents.len());
        for &extent in extents {
            if let Some(last) = merged.last_mut()
                && last.unwritten == extent.unwritten
                && last.end() == u64::from(extent.first)
                && last.start + u64::from(last.length) == extent.start
                && last.length + extent.length <= Extent::most(extent.unwritten)
            {
                last.length += extent.length;
                continue;
            }
            merged.push(extent);
        }
        let block_size = self.superblock.block_size() as usize;
        let per_block = (block_size - ENTRY) / ENTRY;
        // Each level's entries, from the extents up: an entry's first
        // block, and its bytes.
        let mut level: Vec<(u32, [u8; ENTRY])> = merged
            .iter()
            .map(|extent| {
                let mut bytes = [0; ENTRY];
                let length = extent.length as u16 + if extent.unwritten { MOST_WRITTEN } else { 0 };
                bytes[0..4].copy_from_slice(&extent.first.to_le_bytes());
                bytes[4..6].copy_from_slice(&length.to_le_bytes());
                bytes[6..8].copy_from_slice(&((extent.start >> 32) as u16).to_le_bytes());
                bytes[8..12].copy_from_slice(&(extent.start as u32).to_le_bytes());
                (extent.first, bytes)
            })
            .collect();
        let mut depth = 0;
        let mut blocks = 0;
        // Near the file's data, or its inode's group.
        let mut goal = merged
            .first()
            .map_or_else(|| self.inode_goal(inode), |extent| extent.start);
        while level.len() > IN_INODE {
            if depth == MOST_DEPTH {
                return Err(Error::TooBig);
            }
            let mut above = Vec::new();
            for chunk in level.chunks(per_block) {
                let (block, _) = self.allocate_blocks(goal, 1)?;
                goal = block + 1;
                blocks += 1;
                let mut node = vec![0; block_size];
                header(&mut node, chunk.len(), per_block, depth);
                for (index, (_, bytes)) in chunk.iter().enumerate() {
                    node[ENTRY * (index + 1)..ENTRY * (index + 2)].copy_from_slice(bytes);
                }
                // The checksum, after the room for entries.
                if self.superblock.has_metadata_checksums() {
                    let tail = ENTRY * (per_block + 1);
                    let checksum = crc32c(inode.checksum_seed(&self.superblock), &node[..tail]);
                    node[tail..tail + 4].copy_from_slice(&checksum.to_le_bytes());
                }
                self.write(self.offset(block, 0)?, &node)?;
                // An index entry: its first block, the child's block's
                // low 32 bits, then its high 16.
                let first = chunk[0].0;
                let mut bytes = [0; ENTRY];
                bytes[0..4].copy_from_slice(&first.to_le_bytes());
                bytes[4..8].copy_from_slice(&(block as u32).to_le_bytes());
                bytes[8..10].copy_from_slice(&((block >> 32) as u16).to_le_bytes());
                above.push((first, bytes));
            }
            level = above;
            depth += 1;
        }
        let area = inode.block_area_mut();
        area.fill(0);
        header(area, level.len(), IN_INODE, depth);
        for (index, (_, bytes)) in level.iter().enumerate() {
            area[ENTRY * (index + 1)..ENTRY * (index + 2)].copy_from_slice(bytes);
        }
        Ok(blocks)
    }

    /// Add a block to the end of `inode`'s data, holding `data`, a
    /// block's worth: as a folder grows. Its size a block more.
    pub(crate) fn add_block(
        &mut self,
        inode: &mut Inode,
        data: &[u8],
    ) -> Result<(), Error<D::Error>> {
        if inode.flags() & flags::EXTENTS == 0 {
            return Err(Error::NotWritable(
                "a file through block maps, as ext2 and 3 kept them",
            ));
        }
        let block_size = u64::from(self.superblock.block_size());
        let block = inode.size().div_ceil(block_size);
        if block >= BLOCKS_END {
            return Err(Error::TooBig);
        }
        let (mut extents, tree) = self.extents(inode)?;
        let goal = extents.last().map_or_else(
            || self.inode_goal(inode),
            |extent| extent.start + u64::from(extent.length),
        );
        let (start, _) = self.allocate_blocks(goal, 1)?;
        self.write(self.offset(start, 0)?, data)?;
        extents.push(Extent {
            first: block as u32,
            start,
            length: 1,
            unwritten: false,
        });
        let tree = self.store_extents(inode, &extents, &tree)?;
        self.finish(inode, &extents, tree, (block + 1) * block_size)
    }

    /// Where a file's first blocks go: its inode's group's first.
    pub(crate) fn inode_goal(&self, inode: &Inode) -> u64 {
        let group = (inode.number() - 1) / self.superblock.inodes_per_group();
        self.superblock.group_start(group)
    }

    /// That `inode` is a file whose data rext4 writes: through extents.
    fn writable_file(&self, inode: &Inode) -> Result<(), Error<D::Error>> {
        if self.writing.is_none() {
            return Err(Error::ReadOnly);
        }
        match inode.kind() {
            Some(Kind::Regular) => {}
            Some(Kind::Directory) => return Err(Error::NotWritable("a folder as a file")),
            _ => return Err(Error::NotWritable("this kind of file's data")),
        }
        if inode.flags() & flags::INLINE_DATA != 0 {
            return Err(Error::NotWritable("inline data"));
        }
        if inode.flags() & flags::EXTENTS == 0 {
            return Err(Error::NotWritable(
                "a file through block maps, as ext2 and 3 kept them",
            ));
        }
        Ok(())
    }

    /// `inode`'s size in sectors again, from its extents and its tree's
    /// blocks, its times now, and the inode written.
    fn finish(
        &mut self,
        inode: &mut Inode,
        extents: &[Extent],
        tree: u64,
        size: u64,
    ) -> Result<(), Error<D::Error>> {
        let data: u64 = extents.iter().map(|extent| u64::from(extent.length)).sum();
        let per_block = u64::from(self.superblock.block_size() / 512);
        if !inode.set_sectors((data + tree) * per_block) {
            return Err(Error::TooBig);
        }
        inode.set_size(size);
        let now = self.now()?;
        inode.set_modified(now);
        self.write_inode(inode)
    }

    /// Write `data` into `inode`'s file at byte `offset`, as `pwrite`:
    /// over what's there, into holes, past its end, which grows it. Its
    /// times are now; `inode` is changed as it's written. How many bytes
    /// were written: all, or, if the space ran out partway, those before
    /// it, kept, as Linux's `write` returns fewer; `NoSpace` if none.
    pub fn write_at(
        &mut self,
        inode: &mut Inode,
        offset: u64,
        data: &[u8],
    ) -> Result<usize, Error<D::Error>> {
        self.transaction_taking(|filesystem| filesystem.write_at_now(inode, offset, data))
    }

    /// What `write_at` does, the change not yet committed.
    fn write_at_now(
        &mut self,
        inode: &mut Inode,
        offset: u64,
        data: &[u8],
    ) -> Result<usize, Error<D::Error>> {
        self.writable_file(inode)?;
        if data.is_empty() {
            return Ok(0);
        }
        let block_size = u64::from(self.superblock.block_size());
        let end = offset.checked_add(data.len() as u64).ok_or(Error::TooBig)?;
        if end.div_ceil(block_size) > BLOCKS_END {
            return Err(Error::TooBig);
        }
        let (mut extents, tree) = self.extents(inode)?;
        let mut changed = false;
        let last = (end - 1) / block_size;
        let mut block = offset / block_size;
        // The blocks taken by this write, to give back if its extents
        // can't be kept; and what stopped it partway, if anything.
        let mut taken: Vec<(u64, u32)> = Vec::new();
        let mut stopped = None;
        while block <= last {
            // The extent with the block, or else the one before it.
            let at = extents.partition_point(|extent| u64::from(extent.first) <= block);
            let before = at.checked_sub(1);
            let within = before.filter(|&index| extents[index].end() > block);
            let Some(index) = within else {
                // A hole, up to the next extent: blocks for it.
                let next = extents
                    .get(at)
                    .map_or(BLOCKS_END, |extent| u64::from(extent.first));
                let wanted =
                    (next.min(last + 1) - block).min(u64::from(Extent::most(false))) as u32;
                let goal = before.map_or_else(
                    || self.inode_goal(inode),
                    |index| extents[index].start + (block - u64::from(extents[index].first)),
                );
                let (start, length) = match self.allocate_blocks(goal, wanted) {
                    Ok(taken) => taken,
                    Err(error) => {
                        stopped = Some(error);
                        break;
                    }
                };
                if let Err(error) =
                    self.write_blocks(start, block, u64::from(length), offset, data, true)
                {
                    self.free_blocks(start, u64::from(length))?;
                    stopped = Some(error);
                    break;
                }
                extents.insert(
                    at,
                    Extent {
                        first: block as u32,
                        start,
                        length,
                        unwritten: false,
                    },
                );
                taken.push((start, length));
                changed = true;
                block += u64::from(length);
                continue;
            };
            let extent = extents[index];
            let into = block - u64::from(extent.first);
            let count = (extent.end().min(last + 1)) - block;
            let start = extent.start + into;
            if extent.unwritten {
                // Those written split off, the rest still unwritten.
                let mut pieces = Vec::with_capacity(3);
                if into > 0 {
                    pieces.push(Extent {
                        length: into as u32,
                        ..extent
                    });
                }
                pieces.push(Extent {
                    first: block as u32,
                    start,
                    length: count as u32,
                    unwritten: false,
                });
                let after = u64::from(extent.length) - into - count;
                if after > 0 {
                    pieces.push(Extent {
                        first: (block + count) as u32,
                        start: start + count,
                        length: after as u32,
                        unwritten: true,
                    });
                }
                extents.splice(index..=index, pieces);
                changed = true;
            }
            self.write_blocks(start, block, count, offset, data, extent.unwritten)?;
            block += count;
        }
        // Written up to where it stopped, if it did.
        let written = match stopped {
            Some(_) => (block * block_size).clamp(offset, end),
            None => end,
        };
        if written == offset
            && !changed
            && let Some(error) = stopped
        {
            return Err(error);
        }
        let tree = if changed {
            match self.store_extents(inode, &extents, &tree) {
                Ok(tree) => tree,
                Err(error) => {
                    for (start, length) in taken {
                        self.free_blocks(start, u64::from(length))?;
                    }
                    return Err(error);
                }
            }
        } else {
            tree.len() as u64
        };
        let size = inode.size().max(written);
        self.finish(inode, &extents, tree, size)?;
        Ok((written - offset) as usize)
    }

    /// Write the part of `data`, which belongs at byte `offset` of the
    /// file, that falls in its `count` blocks from block `first`, on the
    /// disk from `start`. The rest of a block only partly written is
    /// kept as it is, or zeros if the blocks are `fresh`.
    fn write_blocks(
        &mut self,
        start: u64,
        first: u64,
        count: u64,
        offset: u64,
        data: &[u8],
        fresh: bool,
    ) -> Result<(), Error<D::Error>> {
        let block_size = u64::from(self.superblock.block_size());
        let from = (first * block_size).max(offset);
        let to = ((first + count) * block_size).min(offset + data.len() as u64);
        let mut at = from;
        while at < to {
            let block = at / block_size;
            let disk = self.offset(start + (block - first), 0)?;
            let block_end = (block + 1) * block_size;
            let piece = &data[(at - offset) as usize..(to.min(block_end) - offset) as usize];
            if at.is_multiple_of(block_size) && piece.len() as u64 == block_size {
                // Whole blocks, as many as follow: written at once.
                let whole = (to - at) / block_size * block_size;
                self.write_data(
                    disk,
                    &data[(at - offset) as usize..(at - offset + whole) as usize],
                )?;
                at += whole;
                continue;
            }
            let mut buffer = vec![0; block_size as usize];
            if !fresh {
                self.read(disk, &mut buffer)?;
            }
            let within = (at % block_size) as usize;
            buffer[within..within + piece.len()].copy_from_slice(piece);
            self.write_data(disk, &buffer)?;
            at += piece.len() as u64;
        }
        Ok(())
    }

    /// Change who may read, write and run `inode`, as `chmod`: the low 12
    /// bits of `permissions`, its kind kept, and its inode changed now,
    /// as Linux's `ext4_setattr`.
    pub fn set_permissions(
        &mut self,
        inode: &mut Inode,
        permissions: u16,
    ) -> Result<(), Error<D::Error>> {
        self.transaction(|filesystem| {
            inode.set_permissions(permissions);
            let now = filesystem.now()?;
            inode.set_changed(now);
            filesystem.write_inode(inode)
        })
    }

    /// Set when `inode` was last read, `accessed`, and when its data last
    /// changed, `modified`, each if given, as `utimensat`, `touch`'s: its
    /// inode changed now, as Linux's `ext4_setattr`.
    pub fn set_times(
        &mut self,
        inode: &mut Inode,
        accessed: Option<Timestamp>,
        modified: Option<Timestamp>,
    ) -> Result<(), Error<D::Error>> {
        self.transaction(|filesystem| {
            let now = filesystem.now()?;
            inode.set_times(accessed, modified, now);
            filesystem.write_inode(inode)
        })
    }

    /// Make `inode`'s file `size` bytes long, as `truncate`: shorter,
    /// the blocks past its end given back, and the rest of its last block
    /// zeroed, so it reads as zeros if it grows again; longer, a hole.
    pub fn set_len(&mut self, inode: &mut Inode, size: u64) -> Result<(), Error<D::Error>> {
        self.transaction(|filesystem| filesystem.set_len_now(inode, size))
    }

    /// What `set_len` does, the change not yet committed.
    fn set_len_now(&mut self, inode: &mut Inode, size: u64) -> Result<(), Error<D::Error>> {
        self.writable_file(inode)?;
        let block_size = u64::from(self.superblock.block_size());
        if size.div_ceil(block_size) > BLOCKS_END {
            return Err(Error::TooBig);
        }
        let (mut extents, tree) = self.extents(inode)?;
        let mut tree_blocks = tree.len() as u64;
        if size < inode.size() {
            let kept = size.div_ceil(block_size);
            let mut cut = Vec::new();
            extents.retain_mut(|extent| {
                if extent.end() <= kept {
                    return true;
                }
                if u64::from(extent.first) >= kept {
                    cut.push((extent.start, u64::from(extent.length)));
                    return false;
                }
                let keep = (kept - u64::from(extent.first)) as u32;
                cut.push((
                    extent.start + u64::from(keep),
                    u64::from(extent.length - keep),
                ));
                extent.length = keep;
                true
            });
            for &(start, count) in &cut {
                self.free_blocks(start, count)?;
            }
            // The rest of the last block, zeroed, if it's written data.
            let within = size % block_size;
            if within != 0
                && let Some(extent) = extents
                    .iter()
                    .find(|extent| extent.end() == kept && !extent.unwritten)
            {
                let block = extent.start + u64::from(extent.length) - 1;
                let zeros = vec![0; (block_size - within) as usize];
                self.write_data(self.offset(block, within)?, &zeros)?;
            }
            if !cut.is_empty() {
                tree_blocks = self.store_extents(inode, &extents, &tree)?;
            }
        }
        self.finish(inode, &extents, tree_blocks, size)
    }
}

/// An extent node's header: its mark, how many entries, how many it has
/// room for, its depth; its generation, 0, as Linux leaves it.
fn header(node: &mut [u8], entries: usize, room: usize, depth: u16) {
    node[0..2].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
    node[2..4].copy_from_slice(&(entries as u16).to_le_bytes());
    node[4..6].copy_from_slice(&(room as u16).to_le_bytes());
    node[6..8].copy_from_slice(&depth.to_le_bytes());
    node[8..12].fill(0);
}
