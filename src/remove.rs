//! Removing: files, symbolic links and empty folders, as Linux's
//! `ext4_unlink` and `ext4_rmdir`: the entry taken out of its folder,
//! and the inode's links one fewer; with none left, its blocks and the
//! inode given back, as Linux's `ext4_evict_inode` does once nothing
//! has the file open. rext4 doesn't know what's open: whoever uses it
//! keeps a removed file's inode while it's open, and removes it after,
//! if it wants Unix's way.

use alloc::vec;
use alloc::vec::Vec;

use crate::directory::{record_length, u16_at, u32_at};
use crate::inode::{Inode, Kind, flags};
use crate::{Error, Filesystem, Writable};

/// An extended attributes block's mark, at its start.
const ATTRIBUTES_MAGIC: u32 = 0xea02_0000;

impl<D: Writable> Filesystem<D> {
    /// Remove `name`, a file or a symbolic link, from folder `parent`, as
    /// `unlink`: its inode's links one fewer, and if none are left, its
    /// blocks and itself given back. `IsDirectory` for a folder.
    pub fn remove_file(&mut self, parent: &mut Inode, name: &[u8]) -> Result<(), Error<D::Error>> {
        self.transaction(|filesystem| filesystem.remove_file_now(parent, name))
    }

    /// What `remove_file` does, the change not yet committed.
    fn remove_file_now(&mut self, parent: &mut Inode, name: &[u8]) -> Result<(), Error<D::Error>> {
        let (mut inode, _) = self.entry_to_remove(parent, name)?;
        if inode.kind() == Some(Kind::Directory) {
            return Err(Error::IsDirectory);
        }
        self.delete_entry(parent, name)?;
        let now = self.now()?;
        let links = inode.links().saturating_sub(1);
        if links > 0 {
            inode.set_links(links);
            inode.set_changed(now);
            return self.write_inode(&mut inode);
        }
        self.evict(&mut inode)
    }

    /// Remove `name`, an empty folder, from folder `parent`, as `rmdir`:
    /// its blocks and inode given back, and `parent`'s links one fewer,
    /// for its `..`. `NotEmpty` if it has entries but `.` and `..`.
    pub fn remove_directory(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
    ) -> Result<(), Error<D::Error>> {
        self.transaction(|filesystem| filesystem.remove_directory_now(parent, name))
    }

    /// What `remove_directory` does, the change not yet committed.
    fn remove_directory_now(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
    ) -> Result<(), Error<D::Error>> {
        let (mut inode, _) = self.entry_to_remove(parent, name)?;
        if inode.kind() != Some(Kind::Directory) {
            return Err(Error::NotDirectory);
        }
        if self
            .read_dir(&inode)?
            .iter()
            .any(|entry| entry.name != b"." && entry.name != b"..")
        {
            return Err(Error::NotEmpty);
        }
        self.delete_entry(parent, name)?;
        self.evict(&mut inode)?;
        // As Linux's `ext4_dec_count`: a folder's count never below 2,
        // and 1, past the most, kept.
        let links = parent.links();
        if links > 2 {
            parent.set_links(links - 1);
        }
        let now = self.now()?;
        parent.set_changed(now);
        self.write_inode(parent)
    }

    /// The inode `name` in folder `parent` leads to, if it can be
    /// removed: a name, there.
    pub(crate) fn entry_to_remove(
        &self,
        parent: &Inode,
        name: &[u8],
    ) -> Result<(Inode, u32), Error<D::Error>> {
        if self.writing.is_none() {
            return Err(Error::ReadOnly);
        }
        if parent.kind() != Some(Kind::Directory) {
            return Err(Error::NotDirectory);
        }
        if name == b"." || name == b".." || name.contains(&b'/') {
            return Err(Error::BadName);
        }
        let entry = self.find(parent, name)?.ok_or(Error::NotFound)?;
        Ok((self.inode(entry.inode)?, entry.inode))
    }

    /// Take `name`'s entry out of folder `directory`, as Linux's
    /// `ext4_generic_delete_entry`: its space joined to the entry before
    /// it, or, first in its block, its inode 0. Each block is looked
    /// through, a hashed folder's too, which is slower than through its
    /// index, but finds it all the same. The folder changed now.
    pub(crate) fn delete_entry(
        &mut self,
        directory: &mut Inode,
        name: &[u8],
    ) -> Result<(), Error<D::Error>> {
        let end = self.entries_end();
        for number in 0..self.directory_blocks(directory)? {
            let Some(mut block) = self.directory_block(directory, number)? else {
                continue;
            };
            if self.is_index_block(directory, number, &block) {
                continue;
            }
            self.check_entries_block(directory, &block)?;
            let (mut at, mut before) = (0, None);
            while at < end {
                let length = self.entry_length(&block, at)?;
                let found_name = &block[at + 8..at + 8 + usize::from(block[at + 6])];
                if u32_at(&block, at) != 0 && found_name == name {
                    match before {
                        Some(before) => {
                            let joined =
                                record_length(u16_at(&block, before + 4), block.len()) + length;
                            let kept = crate::create::record_length_kept(joined, block.len());
                            block[before + 4..before + 6].copy_from_slice(&kept.to_le_bytes());
                            block[at..at + length].fill(0);
                        }
                        None => {
                            // Its length kept, the rest wiped.
                            block[at..at + 4].fill(0);
                            block[at + 6..at + length].fill(0);
                        }
                    }
                    return self.write_entries_block(directory, number, &mut block);
                }
                before = Some(at);
                at += length;
            }
        }
        Err(Error::NotFound)
    }

    /// Give back `inode`, no entry leading to it now, as Linux's
    /// `ext4_evict_inode`: its data cut to nothing, its blocks and its
    /// extended attributes' block given back, then marked deleted, and
    /// freed.
    pub(crate) fn evict(&mut self, inode: &mut Inode) -> Result<(), Error<D::Error>> {
        let fast = self.is_fast_symlink(inode);
        let extents = inode.flags() & flags::EXTENTS != 0;
        self.release_blocks(inode)?;
        self.release_attributes(inode)?;
        inode.set_size(0);
        inode.set_sectors(0);
        let area = inode.block_area_mut();
        if extents {
            // The empty tree's header kept: no entries, depth 0.
            area[2..4].fill(0);
            area[6..].fill(0);
        } else if !fast {
            // A short link's target is left, as Linux leaves it.
            area.fill(0);
        }
        let now = self.now()?;
        inode.set_deleted(now);
        self.write_inode(inode)?;
        self.free_inode(inode.number(), inode.kind() == Some(Kind::Directory))
    }

    /// Give back the blocks of `inode`'s data: its extents and their
    /// tree's blocks, or its block map's blocks and the blocks of block
    /// numbers. A short symbolic link has none.
    fn release_blocks(&mut self, inode: &Inode) -> Result<(), Error<D::Error>> {
        if self.is_fast_symlink(inode) || inode.flags() & flags::INLINE_DATA != 0 {
            return Ok(());
        }
        if inode.flags() & flags::EXTENTS != 0 {
            let (extents, tree) = self.extents(inode)?;
            for extent in extents {
                self.free_blocks(extent.start, u64::from(extent.length))?;
            }
            for block in tree {
                self.free_blocks(block, 1)?;
            }
            return Ok(());
        }
        let area = *inode.block_area();
        for slot in 0..15 {
            let pointer = u64::from(u32_at(&area, slot * 4));
            // The 13th, 14th and 15th: one, two and three levels of
            // blocks of block numbers.
            let levels = slot.saturating_sub(11);
            self.release_map(pointer, levels)?;
        }
        Ok(())
    }

    /// Give back block `pointer`, and, if it's a block of block numbers
    /// `levels` above the data, each it points at, first.
    fn release_map(&mut self, pointer: u64, levels: usize) -> Result<(), Error<D::Error>> {
        if pointer == 0 {
            return Ok(());
        }
        if levels > 0 {
            let mut block = vec![0; self.superblock.block_size() as usize];
            self.read(self.offset(pointer, 0)?, &mut block)?;
            let pointers: Vec<u64> = block
                .chunks(4)
                .map(|number| u64::from(u32_at(number, 0)))
                .collect();
            for below in pointers {
                self.release_map(below, levels - 1)?;
            }
        }
        self.free_blocks(pointer, 1)
    }

    /// `inode`'s extended attributes' block, if it has one, one inode
    /// fewer sharing it: given back if none is left, as Linux's
    /// `ext4_xattr_release_block`; else its count written, and its
    /// checksum, with `metadata_csum`, CRC32C from the filesystem's seed
    /// over the block's number, then the block, its checksum taken as 0.
    fn release_attributes(&mut self, inode: &mut Inode) -> Result<(), Error<D::Error>> {
        let pointer = inode.attributes_block();
        if pointer == 0 {
            return Ok(());
        }
        let mut block = vec![0; self.superblock.block_size() as usize];
        self.read(self.offset(pointer, 0)?, &mut block)?;
        if u32_at(&block, 0) != ATTRIBUTES_MAGIC {
            return Err(Error::Corrupt("an extended attributes block"));
        }
        let sharing = u32_at(&block, 4);
        if sharing <= 1 {
            self.free_blocks(pointer, 1)?;
        } else {
            block[4..8].copy_from_slice(&(sharing - 1).to_le_bytes());
            if self.superblock.has_metadata_checksums() {
                block[0x10..0x14].fill(0);
                let mut crc =
                    crate::crc32c::crc32c(self.superblock.checksum_seed(), &pointer.to_le_bytes());
                crc = crate::crc32c::crc32c(crc, &block);
                block[0x10..0x14].copy_from_slice(&crc.to_le_bytes());
            }
            self.write(self.offset(pointer, 0)?, &block)?;
        }
        inode.clear_attributes_block();
        Ok(())
    }
}
