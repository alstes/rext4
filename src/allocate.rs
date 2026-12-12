//! Allocating: blocks and inodes, taken and given back. Each group has a
//! bitmap of its blocks and one of its inodes, a bit each, set if used;
//! its descriptor counts what's free, and, with `metadata_csum`, keeps
//! each bitmap's checksum. A group never used may have neither bitmap
//! written yet (`BLOCK_UNINIT`, `INODE_UNINIT`): its bitmaps are worked
//! out, as Linux's are, the first time one is wanted, and written then.
//!
//! Where things go is Linux's way, simplified: Linux's `mballoc` and
//! Orlov allocator weigh much more. A file's blocks go from a goal on,
//! the first free run there, group by group; a file's inode in its
//! folder's group, if that has room, else the next with some; a folder's
//! in the group with room above the average, of inodes and blocks, and
//! the fewest folders, so folders spread, as Orlov's do.
//!
//! The superblock's free counts are kept up to date in memory, and
//! written when it is, as Linux writes them; the bitmaps and descriptors
//! at once (only the descriptors' first table, as Linux: the copies are
//! `fsck.ext4`'s and resizing's).

use alloc::vec;
use alloc::vec::Vec;

use crate::group::{Changing, Group, flags};
use crate::{Error, Filesystem, Writable};

/// Whether bit `bit` of `bitmap` is set: bit 0 is byte 0's lowest, as
/// Linux's `ext4_test_bit`, little-endian.
fn is_set(bitmap: &[u8], bit: u32) -> bool {
    bitmap[bit as usize / 8] & 1 << (bit % 8) != 0
}

fn set(bitmap: &mut [u8], bit: u32, value: bool) {
    let byte = &mut bitmap[bit as usize / 8];
    if value {
        *byte |= 1 << (bit % 8);
    } else {
        *byte &= !(1 << (bit % 8));
    }
}

/// Every bit from `from` to the bitmap's end set, as Linux's
/// `ext4_mark_bitmap_end`: those past a group's last block, or inode,
/// never free.
fn set_from(bitmap: &mut [u8], from: u32) {
    for bit in from..bitmap.len() as u32 * 8 {
        set(bitmap, bit, true);
    }
}

impl<D: Writable> Filesystem<D> {
    /// Group `number`'s descriptor's bytes, to change.
    fn descriptor_mut(&mut self, number: u32) -> &mut [u8] {
        let size = self.superblock.descriptor_size() as usize;
        let start = number as usize * size;
        &mut self.descriptors[start..start + size]
    }

    /// Change group `number`'s descriptor, then seal it and write it to
    /// the descriptors' table, after the superblock's block.
    fn change_group(
        &mut self,
        number: u32,
        change: impl FnOnce(&mut Changing),
    ) -> Result<(), Error<D::Error>> {
        let superblock = self.superblock.clone();
        let bytes = self.descriptor_mut(number);
        let mut changing = Changing::new(bytes);
        change(&mut changing);
        changing.seal(&superblock, number);
        let bytes = self.descriptor_mut(number).to_vec();
        let table = u64::from(superblock.first_data_block()) + 1;
        let at = self.offset(table, u64::from(number) * bytes.len() as u64)?;
        self.write(at, &bytes)
    }

    /// Write metadata: with a journal, into the transaction under way,
    /// block by block; without, straight to the disk.
    pub(crate) fn write(&mut self, offset: u64, data: &[u8]) -> Result<(), Error<D::Error>> {
        let Some(writing) = &self.writing else {
            return Err(Error::ReadOnly);
        };
        if writing.journal.is_none() {
            return self.disk.write(offset, data).map_err(Error::Disk);
        }
        let block_size = u64::from(self.superblock.block_size());
        let end = offset + data.len() as u64;
        for block in offset / block_size..end.div_ceil(block_size) {
            let mut bytes = match self.pending.get(&block) {
                Some(bytes) => bytes.clone(),
                None => {
                    let mut bytes = vec![0; block_size as usize];
                    self.disk
                        .read(block * block_size, &mut bytes)
                        .map_err(Error::Disk)?;
                    bytes
                }
            };
            let start = (block * block_size).max(offset);
            let stop = ((block + 1) * block_size).min(end);
            bytes[(start - block * block_size) as usize..(stop - block * block_size) as usize]
                .copy_from_slice(&data[(start - offset) as usize..(stop - offset) as usize]);
            self.pending.insert(block, bytes);
        }
        Ok(())
    }

    /// Write a file's data: straight to the disk, before the transaction
    /// that points at it commits, as Linux's ordered mode, its default.
    pub(crate) fn write_data(&mut self, offset: u64, data: &[u8]) -> Result<(), Error<D::Error>> {
        if self.writing.is_none() {
            return Err(Error::ReadOnly);
        }
        self.disk.write(offset, data).map_err(Error::Disk)
    }

    /// Group `group`'s block bitmap: read, its checksum checked; or, if
    /// it's never been written, worked out as Linux's
    /// `ext4_init_block_bitmap` does: the group's first blocks, the
    /// filesystem's own, used; its bitmaps and inode table, where
    /// they're inside it (with `flex_bg` they may be in another group);
    /// and the bits past its last block.
    fn block_bitmap(&self, group: &Group) -> Result<Vec<u8>, Error<D::Error>> {
        let superblock = &self.superblock;
        let mut bitmap = vec![0; superblock.block_size() as usize];
        if superblock.has_group_checksums() && group.flags() & flags::BLOCK_UNINIT != 0 {
            let number = group.number();
            for bit in 0..superblock.group_base_blocks(number) {
                set(&mut bitmap, bit, true);
            }
            let start = superblock.group_start(number);
            let end = start + u64::from(superblock.group_blocks(number));
            let table = group.inode_table();
            let table_end = table + u64::from(superblock.inode_table_blocks());
            for block in [group.block_bitmap(), group.inode_bitmap()]
                .into_iter()
                .chain(table..table_end)
            {
                if (start..end).contains(&block) {
                    set(&mut bitmap, (block - start) as u32, true);
                }
            }
            set_from(&mut bitmap, superblock.group_blocks(number));
            return Ok(bitmap);
        }
        let at = self.offset(group.block_bitmap(), 0)?;
        self.read(at, &mut bitmap)?;
        if superblock.has_metadata_checksums() {
            let bytes = superblock.blocks_per_group() as usize / 8;
            let checksum = crate::crc32c::crc32c(superblock.checksum_seed(), &bitmap[..bytes]);
            let kept = group.block_bitmap_checksum();
            let wide = superblock.descriptor_size() >= 64;
            if kept != if wide { checksum } else { checksum & 0xffff } {
                return Err(Error::Checksum("a block bitmap"));
            }
        }
        Ok(bitmap)
    }

    /// Group `group`'s inode bitmap: read and checked; or, never written,
    /// all free, but for the bits past its last inode, as Linux's
    /// `ext4_read_inode_bitmap` makes it.
    fn inode_bitmap(&self, group: &Group) -> Result<Vec<u8>, Error<D::Error>> {
        let superblock = &self.superblock;
        let mut bitmap = vec![0; superblock.block_size() as usize];
        if superblock.has_group_checksums() && group.flags() & flags::INODE_UNINIT != 0 {
            set_from(&mut bitmap, superblock.inodes_per_group());
            return Ok(bitmap);
        }
        let at = self.offset(group.inode_bitmap(), 0)?;
        self.read(at, &mut bitmap)?;
        if superblock.has_metadata_checksums() {
            let bytes = superblock.inodes_per_group() as usize / 8;
            let checksum = crate::crc32c::crc32c(superblock.checksum_seed(), &bitmap[..bytes]);
            let kept = group.inode_bitmap_checksum();
            let wide = superblock.descriptor_size() >= 64;
            if kept != if wide { checksum } else { checksum & 0xffff } {
                return Err(Error::Checksum("an inode bitmap"));
            }
        }
        Ok(bitmap)
    }

    /// Write group `number`'s block bitmap, and say so in its
    /// descriptor: its free count changed by `freed` (taken, if
    /// negative), initialised, its checksum.
    fn write_block_bitmap(
        &mut self,
        number: u32,
        bitmap: &[u8],
        freed: i64,
    ) -> Result<(), Error<D::Error>> {
        let group = self.group(number).unwrap();
        let at = self.offset(group.block_bitmap(), 0)?;
        self.write(at, bitmap)?;
        let superblock = self.superblock.clone();
        let free = (i64::from(group.free_blocks()) + freed) as u32;
        self.change_group(number, |changing| {
            changing.set_free_blocks(free);
            changing.set_flags(group.flags() & !flags::BLOCK_UNINIT);
            if superblock.has_metadata_checksums() {
                changing.set_block_bitmap_checksum(&superblock, bitmap);
            }
        })?;
        let total = (self.superblock.free_blocks() as i64 + freed) as u64;
        self.superblock.set_free_blocks(total);
        Ok(())
    }

    /// Take up to `most` blocks in a row, the first free from `goal` on,
    /// group by group, round to `goal`'s again: where they start, and how
    /// many. `NoSpace` if none are free.
    pub(crate) fn allocate_blocks(
        &mut self,
        goal: u64,
        most: u32,
    ) -> Result<(u64, u32), Error<D::Error>> {
        let groups = self.superblock.groups();
        let first = u64::from(self.superblock.first_data_block());
        let per_group = u64::from(self.superblock.blocks_per_group());
        let goal = goal.clamp(first, self.superblock.blocks() - 1);
        let goal_group = ((goal - first) / per_group) as u32;
        // The goal's group from the goal, the others from their start,
        // then the goal's group from its start.
        for round in 0..=groups {
            let number = (goal_group + round) % groups;
            let group = self.group(number).unwrap();
            if group.free_blocks() == 0 {
                continue;
            }
            let from = if round == 0 {
                (goal - self.superblock.group_start(number)) as u32
            } else {
                0
            };
            let mut bitmap = self.block_bitmap(&group)?;
            let end = self.superblock.group_blocks(number);
            // Free, and not given back in the transaction under way.
            let group_start = self.superblock.group_start(number);
            let free = |bit: u32| {
                let block = group_start + u64::from(bit);
                !is_set(&bitmap, bit)
                    && !self
                        .freed
                        .range(..=block)
                        .next_back()
                        .is_some_and(|(&first, &count)| block < first + count)
            };
            let Some(start) = (from..end).find(|&bit| free(bit)) else {
                continue;
            };
            let length = (start..end)
                .take(most as usize)
                .take_while(|&bit| free(bit))
                .count() as u32;
            for bit in start..start + length {
                set(&mut bitmap, bit, true);
            }
            self.write_block_bitmap(number, &bitmap, -i64::from(length))?;
            return Ok((
                self.superblock.group_start(number) + u64::from(start),
                length,
            ));
        }
        Err(Error::NoSpace)
    }

    /// Give back `count` blocks from `start`: they may span groups.
    pub(crate) fn free_blocks(&mut self, start: u64, count: u64) -> Result<(), Error<D::Error>> {
        let first = u64::from(self.superblock.first_data_block());
        let per_group = u64::from(self.superblock.blocks_per_group());
        if start < first || start + count > self.superblock.blocks() {
            return Err(Error::Corrupt("blocks freed past the filesystem"));
        }
        let mut block = start;
        while block < start + count {
            let number = ((block - first) / per_group) as u32;
            let group_start = self.superblock.group_start(number);
            let end = (start + count).min(group_start + per_group);
            let group = self.group(number).unwrap();
            let mut bitmap = self.block_bitmap(&group)?;
            for bit in (block - group_start) as u32..(end - group_start) as u32 {
                if !is_set(&bitmap, bit) {
                    return Err(Error::Corrupt("a block freed twice"));
                }
                set(&mut bitmap, bit, false);
            }
            self.write_block_bitmap(number, &bitmap, (end - block) as i64)?;
            block = end;
        }
        // Not to be taken again until the transaction's committed.
        if self.writing.as_ref().is_some_and(|w| w.journal.is_some()) {
            self.freed.insert(start, count);
        }
        Ok(())
    }

    /// Which group a new inode goes in (see the module's comment), its
    /// folder's inode `parent`'s group the start.
    fn inode_group(&self, parent: u32, directory: bool) -> Result<u32, Error<D::Error>> {
        let superblock = &self.superblock;
        let groups = superblock.groups();
        let parent_group = (parent.max(1) - 1) / superblock.inodes_per_group();
        let all: Vec<Group> = (0..groups).map(|n| self.group(n).unwrap()).collect();
        if directory {
            let free_inodes = u64::from(superblock.free_inodes()) / u64::from(groups);
            let free_blocks = superblock.free_blocks() / u64::from(groups);
            let roomy = all.iter().filter(|group| {
                group.free_inodes() > 0
                    && u64::from(group.free_inodes()) >= free_inodes
                    && u64::from(group.free_blocks()) >= free_blocks
            });
            if let Some(group) = roomy.min_by_key(|group| group.directories()) {
                return Ok(group.number());
            }
        } else {
            let group = &all[parent_group as usize];
            if group.free_inodes() > 0 && group.free_blocks() > 0 {
                return Ok(parent_group);
            }
        }
        (0..groups)
            .map(|round| (parent_group + round) % groups)
            .find(|&number| all[number as usize].free_inodes() > 0)
            .ok_or(Error::NoSpace)
    }

    /// Take an inode, for a folder if `directory`, beside the folder
    /// `parent`: its number. Its group's bitmap, counts and unused
    /// inodes changed as Linux's `__ext4_new_inode` changes them; the
    /// inode itself is the caller's to write.
    pub(crate) fn allocate_inode(
        &mut self,
        parent: u32,
        directory: bool,
    ) -> Result<u32, Error<D::Error>> {
        let number = self.inode_group(parent, directory)?;
        let superblock = self.superblock.clone();
        let per_group = superblock.inodes_per_group();
        let group = self.group(number).unwrap();
        let mut bitmap = self.inode_bitmap(&group)?;
        let Some(bit) = (0..per_group).find(|&bit| !is_set(&bitmap, bit)) else {
            return Err(Error::Corrupt("a group's free inodes"));
        };
        set(&mut bitmap, bit, true);
        let at = self.offset(group.inode_bitmap(), 0)?;
        self.write(at, &bitmap)?;
        // A group whose inodes were never used may not have its block
        // bitmap written either: Linux writes it now.
        if superblock.has_group_checksums() && group.flags() & flags::BLOCK_UNINIT != 0 {
            let blocks = self.block_bitmap(&group)?;
            self.write_block_bitmap(number, &blocks, 0)?;
        }
        let group = self.group(number).unwrap();
        let mut unused = group.unused_inodes();
        let mut flags = group.flags();
        if superblock.has_group_checksums() {
            // The inodes from the first never used on: none, if the
            // table's never been used at all.
            let mut used = per_group - unused;
            if flags & flags::INODE_UNINIT != 0 {
                flags &= !flags::INODE_UNINIT;
                used = 0;
            }
            if bit + 1 > used {
                unused = per_group - (bit + 1);
            }
        }
        let directories = group.directories() + u32::from(directory);
        let free = group.free_inodes() - 1;
        self.change_group(number, |changing| {
            changing.set_free_inodes(free);
            changing.set_directories(directories);
            changing.set_flags(flags);
            changing.set_unused_inodes(unused);
            if superblock.has_metadata_checksums() {
                changing.set_inode_bitmap_checksum(&superblock, &bitmap);
            }
        })?;
        let total = self.superblock.free_inodes() - 1;
        self.superblock.set_free_inodes(total);
        Ok(number * per_group + bit + 1)
    }

    /// Give back inode `inode`, a folder's if `directory`.
    pub(crate) fn free_inode(
        &mut self,
        inode: u32,
        directory: bool,
    ) -> Result<(), Error<D::Error>> {
        let superblock = self.superblock.clone();
        if inode < superblock.first_inode() || inode > superblock.inodes() {
            return Err(Error::Corrupt("an inode freed that can't be"));
        }
        let per_group = superblock.inodes_per_group();
        let (number, bit) = ((inode - 1) / per_group, (inode - 1) % per_group);
        let group = self.group(number).unwrap();
        let mut bitmap = self.inode_bitmap(&group)?;
        if !is_set(&bitmap, bit) {
            return Err(Error::Corrupt("an inode freed twice"));
        }
        set(&mut bitmap, bit, false);
        let at = self.offset(group.inode_bitmap(), 0)?;
        self.write(at, &bitmap)?;
        let directories = group.directories() - u32::from(directory);
        let free = group.free_inodes() + 1;
        self.change_group(number, |changing| {
            changing.set_free_inodes(free);
            changing.set_directories(directories);
            if superblock.has_metadata_checksums() {
                changing.set_inode_bitmap_checksum(&superblock, &bitmap);
            }
        })?;
        let total = self.superblock.free_inodes() + 1;
        self.superblock.set_free_inodes(total);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::boxed::Box;
    use alloc::format;
    use alloc::string::String;

    use crate::{Filesystem, Timestamp};

    use crate::common;

    fn clock() -> crate::Clock {
        Box::new(|| Timestamp {
            seconds: 1_796_299_200,
            nanoseconds: 0,
        })
    }

    /// How `fsck.ext4` writes blocks or inodes it finds marked used, but
    /// owned by nothing: `-N`, or `-(N--M)`.
    fn unowned(start: u64, count: u64) -> String {
        if count == 1 {
            format!("-{start}")
        } else {
            format!("-({start}--{})", start + count - 1)
        }
    }

    /// Blocks and inodes taken, and nothing told of them: exactly those
    /// are what `fsck.ext4` finds marked used, but owned by nothing. A
    /// file's inode in its folder's group, the root's, 0; a folder's in
    /// the group with the fewest folders of those with room; blocks from
    /// a goal in group 2, never used, its bitmap worked out first.
    fn taken(name: &str) {
        let mut image = common::image(name);
        let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
        // The root's group, 0, if it has room: the images' 3,000 files
        // fill it, so the next.
        let roomy = (0..filesystem.superblock().groups())
            .find(|&n| filesystem.group(n).unwrap().free_inodes() > 0)
            .unwrap();
        let file = filesystem.allocate_inode(2, false).unwrap();
        let folder = filesystem.allocate_inode(2, true).unwrap();
        let per_group = filesystem.superblock().inodes_per_group();
        assert_eq!((file - 1) / per_group, roomy, "{name}: the file's group");
        let goal = filesystem.superblock().group_start(2) + 100;
        let (start, count) = filesystem.allocate_blocks(goal, 50).unwrap();
        // From the goal, or past the group's own bitmaps and inode table,
        // without flex_bg at its start.
        assert!(start >= goal && count == 50, "{name}: {start}, {count}");
        filesystem.close().unwrap();
        let (_, said) = common::e2fsprogs(&format!("{name}-taken"), &image, &["e2fsck", "-fn"]);
        assert!(
            said.contains(&format!(
                "Block bitmap differences:  {}",
                unowned(start, 50)
            )),
            "{name}: {said}"
        );
        for inode in [file, folder] {
            assert!(
                said.contains(&unowned(u64::from(inode), 1)),
                "{name}: {inode}: {said}"
            );
        }
        assert!(!said.to_lowercase().contains("checksum"), "{name}: {said}");
    }

    #[test]
    fn plain_taken() {
        taken("plain");
    }

    #[test]
    fn plain_old_taken() {
        taken("plain-old");
    }

    /// Taken in every group, and given back: `fsck.ext4` finds nothing
    /// wrong, the groups never used now with bitmaps written, as Linux
    /// leaves them.
    fn given_back(name: &str) {
        let mut image = common::image(name);
        let mut filesystem = Filesystem::open_to_write(&mut image[..], clock()).unwrap();
        let free = filesystem.superblock().free_blocks();
        let mut blocks = alloc::vec::Vec::new();
        let mut inodes = alloc::vec::Vec::new();
        for group in 0..filesystem.superblock().groups() {
            let goal = filesystem.superblock().group_start(group);
            blocks.push(filesystem.allocate_blocks(goal, 300).unwrap());
            let parent = group * filesystem.superblock().inodes_per_group() + 1;
            inodes.push((filesystem.allocate_inode(parent, false).unwrap(), false));
            inodes.push((filesystem.allocate_inode(parent, true).unwrap(), true));
        }
        let taken: u64 = blocks.iter().map(|&(_, count)| u64::from(count)).sum();
        assert_eq!(filesystem.superblock().free_blocks(), free - taken);
        for (start, count) in blocks {
            filesystem.free_blocks(start, u64::from(count)).unwrap();
        }
        for (inode, directory) in inodes {
            filesystem.free_inode(inode, directory).unwrap();
        }
        assert_eq!(filesystem.superblock().free_blocks(), free);
        filesystem.close().unwrap();
        common::fsck(&format!("{name}-given-back"), &image);
        let opened = Filesystem::open(&image[..]).unwrap();
        assert_eq!(
            opened.group(2).unwrap().flags() & super::flags::BLOCK_UNINIT,
            0
        );
    }

    #[test]
    fn plain_given_back() {
        given_back("plain");
    }

    #[test]
    fn plain_old_given_back() {
        given_back("plain-old");
    }
}
