//! New files, folders, symbolic links, sockets and FIFOs, as Linux's
//! `ext4_create`, `ext4_mkdir`, `ext4_symlink` and `ext4_mknod` make
//! them: an inode taken and filled in, then an entry for it added to its
//! folder.
//!
//! An entry goes in the first block of the folder with room for it: in
//! an entry's unused space, the entry made shorter, or in an entry
//! unused; else in a new block at the folder's end. Linux turns a plain
//! folder into a hashed one when it grows past its first block; rext4
//! doesn't yet, so it stays plain, which Linux reads as well.

use alloc::vec;

use crate::directory::{TAIL, TAIL_MARK, entry_size, u32_at};
use crate::features::{incompat, ro_compat};
use crate::file::{ENTRY, EXTENT_MAGIC};
use crate::inode::{Inode, Kind, flags};
use crate::{Error, Filesystem, Writable};

/// How many entries may lead to an inode: Linux's `EXT4_LINK_MAX`. A
/// folder with more folders in it, with `dir_nlink`, counts 1.
pub(crate) const MOST_LINKS: u16 = 65000;

/// The short symbolic links' targets go in the inode, in its 60 bytes:
/// up to 59, as Linux's `ext4_symlink` keeps them.
const SHORT_LINK: usize = 60;

/// The kind of file, as an entry says it, with `filetype`.
pub(crate) fn kind_code(kind: Kind) -> u8 {
    match kind {
        Kind::Regular => 1,
        Kind::Directory => 2,
        Kind::CharacterDevice => 3,
        Kind::BlockDevice => 4,
        Kind::Fifo => 5,
        Kind::Socket => 6,
        Kind::Symlink => 7,
    }
}

/// The kind of file, as the mode says it, in its top 4 bits.
fn mode_bits(kind: Kind) -> u16 {
    match kind {
        Kind::Fifo => 0x1000,
        Kind::CharacterDevice => 0x2000,
        Kind::Directory => 0x4000,
        Kind::BlockDevice => 0x6000,
        Kind::Regular => 0x8000,
        Kind::Symlink => 0xa000,
        Kind::Socket => 0xc000,
    }
}

/// An entry's length, as kept: in 16 bits; with 64 KiB blocks, as
/// Linux's `ext4_rec_len_to_disk` keeps the longer ones.
pub(crate) fn record_length_kept(length: usize, block_size: usize) -> u16 {
    if block_size < 65536 {
        length as u16
    } else if length == 65536 {
        65535
    } else {
        ((length & 65532) | ((length >> 16) & 3)) as u16
    }
}

impl<D: Writable> Filesystem<D> {
    /// A new, empty file, `name`, in folder `parent`, with `permissions`
    /// (the mode's low 12 bits), owned by `owner`, user and group.
    pub fn create_file(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        permissions: u16,
        owner: (u32, u32),
    ) -> Result<Inode, Error<D::Error>> {
        self.transaction_taking(|filesystem| {
            filesystem.create_file_now(parent, name, permissions, owner)
        })
    }

    /// What `create_file` does, the change not yet committed.
    fn create_file_now(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        permissions: u16,
        owner: (u32, u32),
    ) -> Result<Inode, Error<D::Error>> {
        self.check_new_name(parent, name)?;
        let mut inode = self.new_inode(parent, Kind::Regular, permissions, owner, 1)?;
        let made = (|| {
            self.empty_extents(&mut inode);
            self.write_inode(&mut inode)?;
            self.add_entry(parent, name, inode.number(), Kind::Regular)
        })();
        self.undo_if_failed(made, inode)
    }

    /// A new folder, `name`, in folder `parent`: its first block with `.`
    /// and `..`; two entries leading to it, its own `.` and its name, and
    /// one more to `parent`, its `..`.
    pub fn create_directory(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        permissions: u16,
        owner: (u32, u32),
    ) -> Result<Inode, Error<D::Error>> {
        self.transaction_taking(|filesystem| {
            filesystem.create_directory_now(parent, name, permissions, owner)
        })
    }

    /// What `create_directory` does, the change not yet committed.
    fn create_directory_now(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        permissions: u16,
        owner: (u32, u32),
    ) -> Result<Inode, Error<D::Error>> {
        self.check_new_name(parent, name)?;
        // A hashed folder, with `dir_nlink`, may have more folders in it
        // than its count holds: it counts 1 (Linux's `EXT4_DIR_LINK_MAX`).
        let uncounted = self.superblock.features().ro_compat & ro_compat::DIR_NLINK != 0
            && parent.flags() & flags::INDEX != 0;
        if parent.links() >= MOST_LINKS && !uncounted {
            return Err(Error::TooManyLinks);
        }
        let mut inode = self.new_inode(parent, Kind::Directory, permissions, owner, 2)?;
        let made = (|| {
            self.empty_extents(&mut inode);
            let block = self.first_directory_block(&inode, parent.number());
            self.add_block(&mut inode, &block)?;
            self.add_entry(parent, name, inode.number(), Kind::Directory)
        })();
        let inode = self.undo_if_failed(made, inode)?;
        // One more folder in it, its `..`; in a hashed one, at the most,
        // or if it already counts 1, 1, as Linux's `ext4_inc_count`.
        let links = parent.links() + 1;
        let uncounted = uncounted && (links >= MOST_LINKS || links == 2);
        parent.set_links(if uncounted { 1 } else { links });
        self.write_inode(parent)?;
        Ok(inode)
    }

    /// A new symbolic link, `name`, in folder `parent`, to `target`: in
    /// its inode if shorter than 60 bytes, else in a block.
    pub fn create_symlink(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        target: &[u8],
        owner: (u32, u32),
    ) -> Result<Inode, Error<D::Error>> {
        self.transaction_taking(|filesystem| {
            filesystem.create_symlink_now(parent, name, target, owner)
        })
    }

    /// What `create_symlink` does, the change not yet committed.
    fn create_symlink_now(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        target: &[u8],
        owner: (u32, u32),
    ) -> Result<Inode, Error<D::Error>> {
        self.check_new_name(parent, name)?;
        let block_size = self.superblock.block_size() as usize;
        if target.is_empty() || target.len() >= block_size || target.contains(&0) {
            return Err(Error::BadName);
        }
        let mut inode = self.new_inode(parent, Kind::Symlink, 0o777, owner, 1)?;
        let made = (|| {
            if target.len() < SHORT_LINK {
                inode.block_area_mut()[..target.len()].copy_from_slice(target);
            } else {
                self.empty_extents(&mut inode);
                let mut block = vec![0; block_size];
                block[..target.len()].copy_from_slice(target);
                self.add_block(&mut inode, &block)?;
            }
            inode.set_size(target.len() as u64);
            self.write_inode(&mut inode)?;
            self.add_entry(parent, name, inode.number(), Kind::Symlink)
        })();
        self.undo_if_failed(made, inode)
    }

    /// A new socket's or FIFO's inode, `name`, in folder `parent`, as
    /// Linux's `ext4_mknod` makes one for `bind` to a path, or `mkfifo`:
    /// no data, and no extent tree, which `__ext4_new_inode` makes for
    /// files, folders and links only; its 60 bytes zero, which hold a
    /// device's number, and a socket's or FIFO's has none. A device's
    /// isn't written yet: `NotWritable`.
    pub fn create_special(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        kind: Kind,
        permissions: u16,
        owner: (u32, u32),
    ) -> Result<Inode, Error<D::Error>> {
        if !matches!(kind, Kind::Socket | Kind::Fifo) {
            return Err(Error::NotWritable("device nodes"));
        }
        self.transaction_taking(|filesystem| {
            filesystem.create_special_now(parent, name, kind, permissions, owner)
        })
    }

    /// What `create_special` does, the change not yet committed.
    fn create_special_now(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        kind: Kind,
        permissions: u16,
        owner: (u32, u32),
    ) -> Result<Inode, Error<D::Error>> {
        self.check_new_name(parent, name)?;
        let mut inode = self.new_inode(parent, kind, permissions, owner, 1)?;
        let made = (|| {
            self.write_inode(&mut inode)?;
            self.add_entry(parent, name, inode.number(), kind)
        })();
        self.undo_if_failed(made, inode)
    }

    /// The new `inode`, if it was `made`; else given back, its blocks
    /// too, as Linux gives back a new inode it couldn't finish, and the
    /// error.
    fn undo_if_failed(
        &mut self,
        made: Result<(), Error<D::Error>>,
        inode: Inode,
    ) -> Result<Inode, Error<D::Error>> {
        let Err(error) = made else {
            return Ok(inode);
        };
        if inode.flags() & flags::EXTENTS != 0
            && let Ok((extents, tree)) = self.extents(&inode)
        {
            for extent in extents {
                let _ = self.free_blocks(extent.start, u64::from(extent.length));
            }
            for block in tree {
                let _ = self.free_blocks(block, 1);
            }
        }
        let mut inode = inode;
        if let Ok(now) = self.now() {
            inode.set_deleted(now);
            let _ = self.write_inode(&mut inode);
        }
        let _ = self.free_inode(inode.number(), inode.kind() == Some(Kind::Directory));
        Err(error)
    }

    /// That `name` can be a new entry in folder `parent`: a name, and
    /// not there yet.
    pub(crate) fn check_new_name(
        &self,
        parent: &Inode,
        name: &[u8],
    ) -> Result<(), Error<D::Error>> {
        if self.writing.is_none() {
            return Err(Error::ReadOnly);
        }
        if parent.kind() != Some(Kind::Directory) {
            return Err(Error::NotDirectory);
        }
        // A folder removed while held: nothing more goes in, as Linux's.
        if parent.links() == 0 {
            return Err(Error::NotFound);
        }
        if name.is_empty()
            || name.len() > 255
            || name == b"."
            || name == b".."
            || name.iter().any(|&byte| byte == b'/' || byte == 0)
        {
            return Err(Error::BadName);
        }
        if self.find(parent, name)?.is_some() {
            return Err(Error::Exists);
        }
        Ok(())
    }

    /// A new inode, of `kind`, beside folder `parent`: taken, and filled
    /// in as Linux's `__ext4_new_inode` does, made now, its generation
    /// the next.
    fn new_inode(
        &mut self,
        parent: &Inode,
        kind: Kind,
        permissions: u16,
        owner: (u32, u32),
        links: u16,
    ) -> Result<Inode, Error<D::Error>> {
        let now = self.now()?;
        let number = self.allocate_inode(parent.number(), kind == Kind::Directory)?;
        let writing = self.writing.as_mut().ok_or(Error::ReadOnly)?;
        let mut generation = writing.generation;
        generation ^= generation << 13;
        generation ^= generation >> 17;
        generation ^= generation << 5;
        writing.generation = generation;
        let mode = mode_bits(kind) | (permissions & 0o7777);
        Ok(Inode::fresh(
            &self.superblock,
            number,
            mode,
            owner,
            links,
            now,
            generation,
        ))
    }

    /// An empty extent tree, in the inode, as Linux's
    /// `ext4_ext_tree_init`, if the filesystem has extents.
    fn empty_extents(&self, inode: &mut Inode) {
        if self.superblock.features().incompat & incompat::EXTENTS == 0 {
            return;
        }
        inode.set_flags(inode.flags() | flags::EXTENTS);
        let area = inode.block_area_mut();
        area[0..2].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
        area[4..6].copy_from_slice(&((60 - ENTRY) as u16 / ENTRY as u16).to_le_bytes());
    }

    /// How long a block's entries may go: to its end, or to its checksum's
    /// entry, with `metadata_csum`.
    pub(crate) fn entries_end(&self) -> usize {
        let block_size = self.superblock.block_size() as usize;
        if self.superblock.has_metadata_checksums() {
            block_size - TAIL
        } else {
            block_size
        }
    }

    /// Write an entry at `at` in `block`: `length` long, for `inode`,
    /// `name`, of `kind`.
    fn put_entry(
        &self,
        block: &mut [u8],
        at: usize,
        length: usize,
        inode: u32,
        name: &[u8],
        kind: Kind,
    ) {
        let kept = record_length_kept(length, block.len());
        block[at..at + 4].copy_from_slice(&inode.to_le_bytes());
        block[at + 4..at + 6].copy_from_slice(&kept.to_le_bytes());
        block[at + 6] = name.len() as u8;
        // Without `filetype`, the name's length is 16 bits: its high byte.
        block[at + 7] = if self.superblock.features().incompat & incompat::FILETYPE != 0 {
            kind_code(kind)
        } else {
            0
        };
        block[at + 8..at + 8 + name.len()].copy_from_slice(name);
    }

    /// A folder's block's checksum entry, with `metadata_csum`: inode 0,
    /// 12 bytes long, no name, its mark, then CRC32C from the folder's
    /// inode's seed over the block before it.
    pub(crate) fn seal_entries_block(&self, directory: &Inode, block: &mut [u8]) {
        if !self.superblock.has_metadata_checksums() {
            return;
        }
        let tail = block.len() - TAIL;
        block[tail..tail + 4].fill(0);
        block[tail + 4..tail + 6].copy_from_slice(&(TAIL as u16).to_le_bytes());
        block[tail + 6] = 0;
        block[tail + 7] = TAIL_MARK;
        let checksum =
            crate::crc32c::crc32c(directory.checksum_seed(&self.superblock), &block[..tail]);
        block[tail + 8..tail + 12].copy_from_slice(&checksum.to_le_bytes());
    }

    /// A new folder's first block: `.`, itself, and `..`, `parent`, the
    /// rest of the block's entries.
    fn first_directory_block(&self, directory: &Inode, parent: u32) -> vec::Vec<u8> {
        let mut block = vec![0; self.superblock.block_size() as usize];
        let dot = entry_size(1);
        self.put_entry(
            &mut block,
            0,
            dot,
            directory.number(),
            b".",
            Kind::Directory,
        );
        let rest = self.entries_end() - dot;
        self.put_entry(&mut block, dot, rest, parent, b"..", Kind::Directory);
        self.seal_entries_block(directory, &mut block);
        block
    }

    /// Add an entry for `inode`, `name`, of `kind`, to a folder's block
    /// of entries, `block`, if it has room: in an entry's unused space,
    /// the entry made shorter, or in an entry unused. Whether it had.
    pub(crate) fn add_to_block(
        &self,
        block: &mut [u8],
        name: &[u8],
        inode: u32,
        kind: Kind,
    ) -> Result<bool, Error<D::Error>> {
        let needed = entry_size(name.len());
        let end = self.entries_end();
        let mut at = 0;
        while at < end {
            let length = self.entry_length(block, at)?;
            let used = if u32_at(block, at) == 0 {
                0
            } else {
                entry_size(usize::from(block[at + 6]))
            };
            if length - used >= needed {
                if used > 0 {
                    // The entry there made as short as it can be.
                    let kept = record_length_kept(used, block.len());
                    block[at + 4..at + 6].copy_from_slice(&kept.to_le_bytes());
                }
                self.put_entry(block, at + used, length - used, inode, name, kind);
                return Ok(true);
            }
            at += length;
        }
        Ok(false)
    }

    /// Write `directory`'s block of entries `number`, sealed, and say the
    /// folder changed now.
    pub(crate) fn write_entries_block(
        &mut self,
        directory: &mut Inode,
        number: u32,
        block: &mut [u8],
    ) -> Result<(), Error<D::Error>> {
        self.seal_entries_block(directory, block);
        let crate::Mapped::Data { start, .. } = self.map(directory, number)? else {
            return Err(Error::Corrupt("a folder's block"));
        };
        self.write(self.offset(start, 0)?, block)?;
        let now = self.now()?;
        directory.set_modified(now);
        self.write_inode(directory)
    }

    /// Add an entry for `inode`, `name`, of `kind`, to folder
    /// `directory`, as Linux's `add_dirent_to_buf`: in the first room
    /// for it, else in a new block; the folder changed now.
    pub(crate) fn add_entry(
        &mut self,
        directory: &mut Inode,
        name: &[u8],
        inode: u32,
        kind: Kind,
    ) -> Result<(), Error<D::Error>> {
        let hashed = self.superblock.features().compat & crate::features::compat::DIR_INDEX != 0
            && directory.flags() & flags::INDEX != 0;
        if hashed {
            return self.add_hashed_entry(directory, name, inode, kind);
        }
        let end = self.entries_end();
        let blocks = self.directory_blocks(directory)?;
        for number in 0..blocks {
            let Some(mut block) = self.directory_block(directory, number)? else {
                continue;
            };
            self.check_entries_block(directory, &block)?;
            if self.add_to_block(&mut block, name, inode, kind)? {
                return self.write_entries_block(directory, number, &mut block);
            }
            // Its one block full: hashed from now on, with `dir_index`,
            // as Linux's `ext4_add_entry` makes it.
            if blocks == 1
                && self.superblock.features().compat & crate::features::compat::DIR_INDEX != 0
            {
                return self.make_indexed(directory, block, name, inode, kind);
            }
        }
        let mut block = vec![0; self.superblock.block_size() as usize];
        self.put_entry(&mut block, 0, end, inode, name, kind);
        self.seal_entries_block(directory, &mut block);
        self.add_block(directory, &block)
    }
}
