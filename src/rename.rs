//! Renaming, and more names for a file, as Linux's `ext4_rename` and
//! `ext4_link`.
//!
//! A rename adds the new name, or points it at the file if it's there
//! already, replacing what it led to, then takes the old name out. A
//! folder moved to another folder has its `..` pointed at it, and the
//! two folders' link counts, which count their folders' `..`, change.

use crate::create::{MOST_LINKS, kind_code};
use crate::directory::{u16_at, u32_at};
use crate::features::{compat, incompat, ro_compat};
use crate::inode::{Inode, Kind, ROOT, flags};
use crate::{Error, Filesystem, Writable};

impl<D: Writable> Filesystem<D> {
    /// Give `inode`, a file, another name, `name`, in folder `parent`, as
    /// `link`: its links one more. A folder can't have two.
    pub fn link(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        inode: &mut Inode,
    ) -> Result<(), Error<D::Error>> {
        self.transaction(|filesystem| filesystem.link_now(parent, name, inode))
    }

    /// What `link` does, the change not yet committed.
    fn link_now(
        &mut self,
        parent: &mut Inode,
        name: &[u8],
        inode: &mut Inode,
    ) -> Result<(), Error<D::Error>> {
        if inode.kind() == Some(Kind::Directory) {
            return Err(Error::IsDirectory);
        }
        if inode.links() >= MOST_LINKS {
            return Err(Error::TooManyLinks);
        }
        self.check_new_name(parent, name)?;
        let kind = inode.kind().ok_or(Error::Corrupt("an inode's kind"))?;
        self.add_entry(parent, name, inode.number(), kind)?;
        inode.set_links(inode.links() + 1);
        let now = self.now()?;
        inode.set_changed(now);
        self.write_inode(inode)
    }

    /// Rename `from` in folder `from_parent` to `to` in folder
    /// `to_parent`, as `rename`: what `to` led to, replaced, if it's a
    /// file and so is `from`, or an empty folder and so is `from`. The
    /// two folders may be the same; if they aren't, pass different
    /// inodes, each the folder's own.
    pub fn rename(
        &mut self,
        from_parent: &mut Inode,
        from: &[u8],
        to_parent: &mut Inode,
        to: &[u8],
    ) -> Result<(), Error<D::Error>> {
        self.transaction(|filesystem| filesystem.rename_now(from_parent, from, to_parent, to))
    }

    /// What `rename` does, the change not yet committed.
    fn rename_now(
        &mut self,
        from_parent: &mut Inode,
        from: &[u8],
        to_parent: &mut Inode,
        to: &[u8],
    ) -> Result<(), Error<D::Error>> {
        let (mut moved, _) = self.entry_to_remove(from_parent, from)?;
        let same_parent = from_parent.number() == to_parent.number();
        if to_parent.kind() != Some(Kind::Directory) {
            return Err(Error::NotDirectory);
        }
        if to.is_empty()
            || to.len() > 255
            || to == b"."
            || to == b".."
            || to.iter().any(|&b| b == b'/' || b == 0)
        {
            return Err(Error::BadName);
        }
        let is_folder = moved.kind() == Some(Kind::Directory);
        let replaced = match self.find(to_parent, to)? {
            Some(entry) if entry.inode == moved.number() => return Ok(()),
            Some(entry) => Some(self.inode(entry.inode)?),
            None => None,
        };
        if let Some(replaced) = &replaced {
            match (is_folder, replaced.kind() == Some(Kind::Directory)) {
                (true, false) => return Err(Error::NotDirectory),
                (false, true) => return Err(Error::IsDirectory),
                (true, true)
                    if self
                        .read_dir(replaced)?
                        .iter()
                        .any(|entry| entry.name != b"." && entry.name != b"..") =>
                {
                    return Err(Error::NotEmpty);
                }
                _ => {}
            }
        }
        if is_folder && !same_parent {
            self.check_not_below(to_parent, moved.number())?;
            let uncounted = self.superblock.features().ro_compat & ro_compat::DIR_NLINK != 0
                && to_parent.flags() & flags::INDEX != 0;
            if replaced.is_none() && to_parent.links() >= MOST_LINKS && !uncounted {
                return Err(Error::TooManyLinks);
            }
        }
        let kind = moved.kind().ok_or(Error::Corrupt("an inode's kind"))?;
        // The new name first, so the file always has one.
        if replaced.is_some() {
            self.set_entry(to_parent, to, moved.number(), kind)?;
        } else {
            self.add_entry(to_parent, to, moved.number(), kind)?;
        }
        let now = self.now()?;
        moved.set_changed(now);
        self.write_inode(&mut moved)?;
        // The old name out: if the folders are the same, it's through
        // `to_parent`, which has changed.
        if same_parent {
            self.delete_entry(to_parent, from)?;
            *from_parent = to_parent.clone();
        } else {
            self.delete_entry(from_parent, from)?;
        }
        if let Some(mut replaced) = replaced {
            if replaced.kind() == Some(Kind::Directory) {
                // Its `..` gone from its parent; then the folder itself.
                self.uncount(to_parent);
                self.drop_inode(&mut replaced)?;
            } else if replaced.links() > 1 {
                replaced.set_links(replaced.links() - 1);
                replaced.set_changed(now);
                self.write_inode(&mut replaced)?;
            } else {
                self.drop_inode(&mut replaced)?;
            }
        }
        if is_folder && !same_parent {
            self.set_dot_dot(&moved, to_parent.number())?;
            self.uncount(from_parent);
            self.count(to_parent);
        }
        for folder in [&mut *from_parent, &mut *to_parent] {
            folder.set_changed(now);
        }
        if !same_parent {
            self.write_inode(from_parent)?;
        }
        self.write_inode(to_parent)?;
        if same_parent {
            *from_parent = to_parent.clone();
        }
        Ok(())
    }

    /// That folder `folder` isn't `inode` or below it: up its `..` to
    /// the root, as Linux's VFS checks before a folder moves.
    fn check_not_below(&self, folder: &Inode, inode: u32) -> Result<(), Error<D::Error>> {
        let mut at = folder.clone();
        loop {
            if at.number() == inode {
                return Err(Error::IntoItself);
            }
            if at.number() == ROOT {
                return Ok(());
            }
            let up = self
                .find(&at, b"..")?
                .ok_or(Error::Corrupt("a folder's .."))?;
            at = self.inode(up.inode)?;
        }
    }

    /// One more folder in `folder`, as Linux's `ext4_inc_count`.
    fn count(&self, folder: &mut Inode) {
        let uncounted = self.superblock.features().ro_compat & ro_compat::DIR_NLINK != 0
            && folder.flags() & flags::INDEX != 0;
        let links = folder.links() + 1;
        folder.set_links(if uncounted && (links >= MOST_LINKS || links == 2) {
            1
        } else {
            links
        });
    }

    /// One folder fewer in `folder`, as Linux's `ext4_dec_count`: never
    /// below 2, and 1, uncounted, kept.
    fn uncount(&self, folder: &mut Inode) {
        let links = folder.links();
        if links > 2 {
            folder.set_links(links - 1);
        }
    }

    /// Point `name`'s entry in folder `directory` at `inode`, of `kind`,
    /// as Linux's `ext4_setent`.
    fn set_entry(
        &mut self,
        directory: &mut Inode,
        name: &[u8],
        inode: u32,
        kind: Kind,
    ) -> Result<(), Error<D::Error>> {
        let end = self.entries_end();
        let with_kinds = self.superblock.features().incompat & incompat::FILETYPE != 0;
        for number in 0..self.directory_blocks(directory)? {
            let Some(mut block) = self.directory_block(directory, number)? else {
                continue;
            };
            if self.is_index_block(directory, number, &block) {
                continue;
            }
            self.check_entries_block(directory, &block)?;
            let mut at = 0;
            while at < end {
                let length = self.entry_length(&block, at)?;
                let found = &block[at + 8..at + 8 + usize::from(block[at + 6])];
                if u32_at(&block, at) != 0 && found == name {
                    block[at..at + 4].copy_from_slice(&inode.to_le_bytes());
                    if with_kinds {
                        block[at + 7] = kind_code(kind);
                    }
                    return self.write_entries_block(directory, number, &mut block);
                }
                at += length;
            }
        }
        Err(Error::NotFound)
    }

    /// Point folder `folder`'s `..` at `parent`: the second entry of its
    /// first block, 12 bytes in, after `.`. That block is a hashed
    /// folder's index's root, sealed as one, or a block of entries.
    fn set_dot_dot(&mut self, folder: &Inode, parent: u32) -> Result<(), Error<D::Error>> {
        let mut block = self
            .directory_block(folder, 0)?
            .ok_or(Error::Corrupt("a folder's first block"))?;
        if u16_at(&block, 12 + 6) & 0xff != 2 || &block[12 + 8..12 + 10] != b".." {
            return Err(Error::Corrupt("a folder's .."));
        }
        block[12..16].copy_from_slice(&parent.to_le_bytes());
        let hashed = self.superblock.features().compat & compat::DIR_INDEX != 0
            && folder.flags() & flags::INDEX != 0;
        if hashed {
            self.seal_root(folder, &mut block);
        } else {
            self.seal_entries_block(folder, &mut block);
        }
        let crate::Mapped::Data { start, .. } = self.map(folder, 0)? else {
            return Err(Error::Corrupt("a folder's first block"));
        };
        self.write(self.offset(start, 0)?, &block)
    }
}
