//! Files removed while open, as Linux keeps them: orphans.
//!
//! Unix lets a program keep a file it has open after its last name is
//! removed, until it closes it. Whoever uses rext4 says which inodes are
//! open, `hold` and `release`, as Linux's `iget` and `iput` count them. A
//! held inode whose last name goes isn't given back, but kept, with no
//! links, and put on the orphan list; its last `release` gives it back.
//!
//! The list is on the disk, so that if the power goes before then, the
//! next mount gives its inodes back, as Linux's `ext4_orphan_cleanup`
//! does: in the orphan file, as `mkfs.ext4` makes it today, its blocks
//! each a row of inode numbers, 0 for none, its mark and checksum at the
//! end; else, or if that's full, the old list, from the superblock's
//! `s_last_orphan`, each inode's deletion time holding the next's number.
//! Without a journal, as Linux, none of it: the inode is only kept, and
//! `fsck.ext4` finds it if the power goes.

use alloc::vec;
use alloc::vec::Vec;

use crate::crc32c::crc32c;
use crate::features::compat;
use crate::file::Mapped;
use crate::inode::{Inode, Kind};
use crate::{Error, Filesystem, Writable};

/// An orphan block's mark, before its checksum at its end.
const ORPHAN_BLOCK_MAGIC: u32 = 0x0b10_ca04;

/// Where an orphan is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Orphan {
    /// In the orphan file: its block, by number in the file, and the slot.
    File { block: u32, slot: usize },
    /// In the list from the superblock.
    List,
    /// Nowhere on the disk: without a journal.
    Kept,
}

impl<D: Writable> Filesystem<D> {
    /// Say inode `number` is open, once more: its last name removed, it's
    /// kept until it's released as many times.
    pub fn hold(&mut self, number: u32) {
        *self.held.entry(number).or_insert(0) += 1;
    }

    /// Say inode `number` is open once fewer, as Linux's `iput`: if no one
    /// has it now and no name leads to it, it's given back, in a
    /// transaction.
    pub fn release(&mut self, number: u32) -> Result<(), Error<D::Error>> {
        let Some(count) = self.held.get_mut(&number) else {
            return Ok(());
        };
        *count -= 1;
        if *count > 0 {
            return Ok(());
        }
        self.held.remove(&number);
        if !self.orphans.contains_key(&number) {
            return Ok(());
        }
        self.transaction(|filesystem| filesystem.give_back(number))
    }

    /// Orphan `number`, held no more, given back, as Linux's
    /// `ext4_evict_inode`: off the orphan list, then evicted.
    fn give_back(&mut self, number: u32) -> Result<(), Error<D::Error>> {
        let Some(orphan) = self.orphans.remove(&number) else {
            return Ok(());
        };
        let mut inode = self.read_inode(number, true)?;
        self.unlist(&mut inode, orphan)?;
        self.evict(&mut inode)
    }

    /// Every orphan given back, held or not, as when it's closed.
    pub(crate) fn give_back_all(&mut self) -> Result<(), Error<D::Error>> {
        self.held.clear();
        let numbers: Vec<u32> = self.orphans.keys().copied().collect();
        if numbers.is_empty() {
            return Ok(());
        }
        self.transaction(|filesystem| {
            for number in numbers {
                filesystem.give_back(number)?;
            }
            Ok(())
        })
    }

    /// `inode`, its last name gone: given back, unless it's held, as
    /// Linux's `ext4_unlink` and `ext4_rmdir` leave it to `iput`. Then
    /// it's kept, no links, its inode changed now, on the orphan list.
    pub(crate) fn drop_inode(&mut self, inode: &mut Inode) -> Result<(), Error<D::Error>> {
        if !self.held.contains_key(&inode.number()) {
            return self.evict(inode);
        }
        inode.set_links(0);
        let now = self.now()?;
        inode.set_changed(now);
        let orphan = self.list(inode)?;
        self.orphans.insert(inode.number(), orphan);
        self.write_inode(inode)
    }

    /// Put `inode` on the orphan list, as Linux's `ext4_orphan_add`: in
    /// the orphan file, if it has one with room; else first in the list
    /// from the superblock, its deletion time the old first's number.
    fn list(&mut self, inode: &mut Inode) -> Result<Orphan, Error<D::Error>> {
        if self
            .writing
            .as_ref()
            .is_none_or(|writing| writing.journal.is_none())
        {
            return Ok(Orphan::Kept);
        }
        if let Some(file) = self.orphan_file()? {
            for block in 0..self.orphan_blocks(&file) {
                let (place, mut bytes) = self.orphan_block(&file, block)?;
                let slots = self.orphan_slots();
                if let Some(slot) = (0..slots).find(|&slot| u32_at(&bytes, slot * 4) == 0) {
                    bytes[slot * 4..slot * 4 + 4].copy_from_slice(&inode.number().to_le_bytes());
                    self.write_orphan_block(&file, place, &mut bytes)?;
                    return Ok(Orphan::File { block, slot });
                }
            }
        }
        inode.set_next_orphan(self.superblock.last_orphan());
        self.superblock.set_last_orphan(inode.number());
        Ok(Orphan::List)
    }

    /// Take `inode` off the orphan list, as Linux's `ext4_orphan_del`: its
    /// slot in the orphan file 0; or out of the list, the superblock, or
    /// the orphan before it, leading to the one after.
    fn unlist(&mut self, inode: &mut Inode, orphan: Orphan) -> Result<(), Error<D::Error>> {
        match orphan {
            Orphan::Kept => {}
            Orphan::File { block, slot } => {
                let file = self
                    .orphan_file()?
                    .ok_or(Error::Corrupt("the orphan file"))?;
                let (place, mut bytes) = self.orphan_block(&file, block)?;
                bytes[slot * 4..slot * 4 + 4].fill(0);
                self.write_orphan_block(&file, place, &mut bytes)?;
            }
            Orphan::List => {
                let next = inode.next_orphan();
                let mut at = self.superblock.last_orphan();
                if at == inode.number() {
                    self.superblock.set_last_orphan(next);
                } else {
                    // Each orphan before it, from the first, to find the
                    // one leading to it: as many as there are.
                    for _ in 0..self.superblock.inodes() {
                        if at == 0 {
                            return Err(Error::Corrupt("the orphan list"));
                        }
                        let mut before = self.read_inode(at, true)?;
                        if before.next_orphan() == inode.number() {
                            before.set_next_orphan(next);
                            self.write_inode(&mut before)?;
                            break;
                        }
                        at = before.next_orphan();
                    }
                }
                inode.set_next_orphan(0);
            }
        }
        Ok(())
    }

    /// Give back what the orphan list holds, as Linux's mount does after a
    /// power cut (`ext4_orphan_cleanup`): each inode without links
    /// evicted. One with links is an orphan only while it was cut
    /// shorter, which rext4 doesn't list; it's only taken off, its blocks
    /// past its end, if any, kept, as `fsck.ext4` allows.
    pub(crate) fn clean_orphans(&mut self) -> Result<(), Error<D::Error>> {
        let mut found: Vec<(u32, Orphan)> = Vec::new();
        if let Some(file) = self.orphan_file()? {
            for block in 0..self.orphan_blocks(&file) {
                let (_, bytes) = self.orphan_block(&file, block)?;
                for slot in 0..self.orphan_slots() {
                    let number = u32_at(&bytes, slot * 4);
                    if number != 0 {
                        found.push((number, Orphan::File { block, slot }));
                    }
                }
            }
        }
        let mut at = self.superblock.last_orphan();
        while at != 0 && found.len() < self.superblock.inodes() as usize {
            found.push((at, Orphan::List));
            at = self.read_inode(at, true)?.next_orphan();
        }
        if found.is_empty() {
            return Ok(());
        }
        self.transaction(|filesystem| {
            for (number, orphan) in found {
                let mut inode = filesystem.read_inode(number, true)?;
                filesystem.unlist(&mut inode, orphan)?;
                if inode.links() == 0 {
                    filesystem.evict(&mut inode)?;
                } else {
                    filesystem.write_inode(&mut inode)?;
                }
            }
            Ok(())
        })
    }

    /// The orphan file's inode, if it has one, and a journal to use it
    /// with.
    fn orphan_file(&self) -> Result<Option<Inode>, Error<D::Error>> {
        if self.superblock.features().compat & compat::ORPHAN_FILE == 0 {
            return Ok(None);
        }
        let number = self.superblock.orphan_file_inode();
        let file = self.read_inode(number, false)?;
        if file.kind() != Some(Kind::Regular) {
            return Err(Error::Corrupt("the orphan file"));
        }
        Ok(Some(file))
    }

    /// How many blocks the orphan file has: its size's.
    fn orphan_blocks(&self, file: &Inode) -> u32 {
        (file.size() / u64::from(self.superblock.block_size())) as u32
    }

    /// How many inode numbers an orphan block holds: all but its mark and
    /// checksum.
    fn orphan_slots(&self) -> usize {
        (self.superblock.block_size() as usize - 8) / 4
    }

    /// Block `block` of the orphan file: where it is, and its bytes,
    /// checked: its mark, and its checksum, as Linux's
    /// `ext4_orphan_file_block_csum_verify`.
    fn orphan_block(&self, file: &Inode, block: u32) -> Result<(u64, Vec<u8>), Error<D::Error>> {
        let Mapped::Data { start, .. } = self.map(file, block)? else {
            return Err(Error::Corrupt("the orphan file's blocks"));
        };
        let size = self.superblock.block_size() as usize;
        let mut bytes = vec![0; size];
        self.read(start * size as u64, &mut bytes)?;
        if u32_at(&bytes, size - 8) != ORPHAN_BLOCK_MAGIC {
            return Err(Error::Corrupt("an orphan block's mark"));
        }
        if self.superblock.has_metadata_checksums()
            && u32_at(&bytes, size - 4) != self.orphan_checksum(file, start, &bytes)
        {
            return Err(Error::Checksum("an orphan block"));
        }
        Ok((start, bytes))
    }

    /// Write orphan block `bytes` at `place`, its checksum worked out.
    fn write_orphan_block(
        &mut self,
        file: &Inode,
        place: u64,
        bytes: &mut [u8],
    ) -> Result<(), Error<D::Error>> {
        let size = bytes.len();
        if self.superblock.has_metadata_checksums() {
            let checksum = self.orphan_checksum(file, place, bytes);
            bytes[size - 4..].copy_from_slice(&checksum.to_le_bytes());
        }
        self.write(place * size as u64, bytes)
    }

    /// An orphan block's checksum: CRC32C from the orphan file's seed,
    /// over its place on the disk, 64 bits, then its inode numbers.
    fn orphan_checksum(&self, file: &Inode, place: u64, bytes: &[u8]) -> u32 {
        let seed = crc32c(file.checksum_seed(&self.superblock), &place.to_le_bytes());
        crc32c(seed, &bytes[..self.orphan_slots() * 4])
    }
}

/// A little-endian `u32` at `at`.
fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
