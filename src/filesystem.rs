//! A filesystem, opened: its superblock and its groups' descriptors,
//! checked, as Linux checks them when it mounts one; and its inodes, read
//! when asked. Opened to write, it's marked so on the disk until it's
//! closed, as Linux's mount marks it.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use crate::features::incompat;
use crate::group::{self, Group};
use crate::inode::{Inode, Timestamp};
use crate::{Disk, Error, Superblock, Writable};

/// What time it is, for what's written: the caller's clock, as rext4 has
/// none.
pub type Clock = Box<dyn Fn() -> Timestamp + Send + Sync>;

/// An ext4 filesystem, on a disk.
pub struct Filesystem<D> {
    pub(crate) disk: D,
    pub(crate) superblock: Superblock,
    /// The groups' descriptors, as read: `s_desc_size` bytes each.
    pub(crate) descriptors: Vec<u8>,
    /// If it's opened to write: how.
    pub(crate) writing: Option<Writing>,
    /// The blocks the transaction under way has changed, as they are
    /// now, by their numbers: not yet on the disk. Many changes go into
    /// one transaction (see `transaction.rs`).
    pub(crate) pending: alloc::collections::BTreeMap<u64, Vec<u8>>,
    /// The blocks the transaction under way has given back, each run's
    /// first and how many: not taken again until it's committed, as
    /// Linux's ext4 keeps them, since a file's data, written straight to
    /// its place, mustn't land on a block that, if the power goes first,
    /// is still another file's.
    pub(crate) freed: alloc::collections::BTreeMap<u64, u64>,
    /// When the transaction under way had its first change, in seconds:
    /// it's committed once it's `COMMIT_INTERVAL` old.
    pub(crate) started: Option<i64>,
    /// The inodes someone has open, and how many times (`hold`).
    pub(crate) held: alloc::collections::BTreeMap<u32, u32>,
    /// The inodes held when their last name went, kept until released:
    /// where each is listed.
    pub(crate) orphans: alloc::collections::BTreeMap<u32, crate::orphan::Orphan>,
}

/// A filesystem opened to write.
pub(crate) struct Writing {
    /// The superblock's state when it was opened, for when it's closed.
    state: u16,
    clock: Clock,
    /// The last generation given a new inode: each next from it, as
    /// xorshift's, from the time it was opened, as Linux's are random.
    pub(crate) generation: u32,
    /// Its journal, if it has one: changes go through it.
    pub(crate) journal: Option<crate::Journal>,
}

impl<D: Disk> Filesystem<D> {
    /// Open the filesystem on `disk`: its superblock, then its groups'
    /// descriptors, from the block after the superblock's, each checked.
    pub fn open(disk: D) -> Result<Self, Error<D::Error>> {
        let superblock = Superblock::read(&disk)?;
        let size = superblock.descriptor_size() as usize;
        let groups = superblock.groups() as usize;
        // The superblock's block is the first data block, small enough:
        // checked to be inside the filesystem.
        let first = u64::from(superblock.first_data_block()) + 1;
        let mut descriptors = vec![0; groups * size];
        disk.read(first * u64::from(superblock.block_size()), &mut descriptors)
            .map_err(Error::Disk)?;
        let filesystem = Filesystem {
            disk,
            superblock,
            descriptors,
            writing: None,
            pending: alloc::collections::BTreeMap::new(),
            freed: alloc::collections::BTreeMap::new(),
            started: None,
            held: alloc::collections::BTreeMap::new(),
            orphans: alloc::collections::BTreeMap::new(),
        };
        for number in 0..groups as u32 {
            filesystem.check_group(number)?;
        }
        Ok(filesystem)
    }

    /// Whether it's opened to write.
    pub fn writable(&self) -> bool {
        self.writing.is_some()
    }

    /// Its superblock.
    pub fn superblock(&self) -> &Superblock {
        &self.superblock
    }

    /// The disk it's on.
    pub fn disk(&self) -> &D {
        &self.disk
    }

    /// Block group `number`'s descriptor, if there's such a group.
    pub fn group(&self, number: u32) -> Option<Group> {
        self.descriptor(number)
            .map(|bytes| Group::new(number, bytes))
    }

    /// Inode `number`, read and checked, as Linux's `__ext4_iget` checks
    /// it: there, in use, its checksum right. One removed while held is
    /// still there (`hold`).
    pub fn inode(&self, number: u32) -> Result<Inode, Error<D::Error>> {
        self.read_inode(number, self.held.contains_key(&number))
    }

    /// Inode `number`, as `inode` reads it; if `orphan`, it may have no
    /// links and a deletion time, which an orphan in the list from the
    /// superblock has, the next one's number.
    pub(crate) fn read_inode(&self, number: u32, orphan: bool) -> Result<Inode, Error<D::Error>> {
        let superblock = &self.superblock;
        if number == 0 || number > superblock.inodes() {
            return Err(Error::Corrupt("an inode number"));
        }
        let per_group = superblock.inodes_per_group();
        let index = (number - 1) % per_group;
        let group = self
            .group((number - 1) / per_group)
            .ok_or(Error::Corrupt("an inode number"))?;
        // With group checksums, a group's inodes never used aren't read:
        // the table may never have been written there.
        if superblock.has_group_checksums()
            && (group.flags() & group::flags::INODE_UNINIT != 0
                || index >= per_group.saturating_sub(group.unused_inodes()))
        {
            return Err(Error::Corrupt("an unused inode"));
        }
        let mut raw = vec![0; superblock.inode_size() as usize];
        self.read(self.inode_place(number)?, &mut raw)?;
        let inode = Inode::new(superblock, number, raw);
        if inode.is_zeros() {
            return Err(Error::Corrupt("an unused inode"));
        }
        if inode.extra_size().is_none() {
            return Err(Error::Corrupt("an inode's extra size"));
        }
        if superblock.has_metadata_checksums() {
            let (kept, worked_out) = inode.checksums(superblock);
            if kept != worked_out {
                return Err(Error::Checksum("an inode"));
            }
        }
        // No directory entry leads to it, and it isn't an orphan, still
        // open when it was deleted: deleted, or never used.
        if inode.links() == 0 && (inode.mode() == 0 || (inode.deleted() != 0 && !orphan)) {
            return Err(Error::Corrupt("a deleted inode"));
        }
        Ok(inode)
    }

    /// Where inode `number` is, in bytes: in its group's part of the
    /// inode table.
    pub(crate) fn inode_place(&self, number: u32) -> Result<u64, Error<D::Error>> {
        let per_group = self.superblock.inodes_per_group();
        let group = self
            .group((number.max(1) - 1) / per_group)
            .ok_or(Error::Corrupt("an inode number"))?;
        let index = u64::from((number - 1) % per_group);
        self.offset(
            group.inode_table(),
            index * u64::from(self.superblock.inode_size()),
        )
    }

    /// Group `number`'s descriptor's bytes, all of them.
    fn descriptor(&self, number: u32) -> Option<&[u8]> {
        let size = self.superblock.descriptor_size() as usize;
        let start = number as usize * size;
        self.descriptors.get(start..start + size)
    }

    /// Check group `number`'s descriptor, as Linux's
    /// `ext4_check_descriptors` does: its checksum, and that its bitmaps
    /// and inode table are inside the group, or, with `flex_bg`, inside
    /// the filesystem, and not on the superblock or the descriptors.
    fn check_group(&self, number: u32) -> Result<(), Error<D::Error>> {
        let superblock = &self.superblock;
        let bytes = self.descriptor(number).unwrap();
        let group = Group::new(number, bytes);
        if let Some(checksum) = Group::checksum_of(superblock, number, bytes)
            && checksum != group.checksum()
        {
            return Err(Error::Checksum("a group descriptor"));
        }
        let superblock_block = u64::from(superblock.first_data_block());
        let descriptors_end = superblock_block
            + (self.descriptors.len() as u64).div_ceil(u64::from(superblock.block_size()));
        let (first, last) = if superblock.features().incompat & incompat::FLEX_BG != 0 {
            (superblock_block, superblock.blocks() - 1)
        } else {
            let first =
                superblock_block + u64::from(number) * u64::from(superblock.blocks_per_group());
            let last = if number == superblock.groups() - 1 {
                superblock.blocks() - 1
            } else {
                first + u64::from(superblock.blocks_per_group()) - 1
            };
            (first, last)
        };
        let table_end = group.inode_table() + u64::from(superblock.inode_table_blocks()) - 1;
        for (start, end, what) in [
            (
                group.block_bitmap(),
                group.block_bitmap(),
                "a group's block bitmap's place",
            ),
            (
                group.inode_bitmap(),
                group.inode_bitmap(),
                "a group's inode bitmap's place",
            ),
            (
                group.inode_table(),
                table_end,
                "a group's inode table's place",
            ),
        ] {
            if start < first || end > last || start <= descriptors_end && end >= superblock_block {
                return Err(Error::Corrupt(what));
            }
        }
        Ok(())
    }

    /// Where byte `within` of block `block` is, from the start.
    pub(crate) fn offset(&self, block: u64, within: u64) -> Result<u64, Error<D::Error>> {
        block
            .checked_mul(u64::from(self.superblock.block_size()))
            .and_then(|start| start.checked_add(within))
            .ok_or(Error::Corrupt("a block number"))
    }

    /// Read from the disk, as the transaction under way has changed it.
    pub(crate) fn read(&self, offset: u64, buffer: &mut [u8]) -> Result<(), Error<D::Error>> {
        self.disk.read(offset, buffer).map_err(Error::Disk)?;
        if self.pending.is_empty() {
            return Ok(());
        }
        let block_size = u64::from(self.superblock.block_size());
        let end = offset + buffer.len() as u64;
        // Only the changed blocks among them, found at once: there may be
        // many changed, from many changes.
        for (&block, changed) in self
            .pending
            .range(offset / block_size..end.div_ceil(block_size))
        {
            let start = (block * block_size).max(offset);
            let stop = ((block + 1) * block_size).min(end);
            buffer[(start - offset) as usize..(stop - offset) as usize].copy_from_slice(
                &changed
                    [(start - block * block_size) as usize..(stop - block * block_size) as usize],
            );
        }
        Ok(())
    }
}

impl<D: Writable> Filesystem<D> {
    /// Open the filesystem on `disk` to write, as Linux mounts one
    /// read-write: checked as `open` checks it, and then only if rext4
    /// writes all its features (a journal, not yet: `Unsupported`); then
    /// marked on the disk as mounted, not clean until `close`, so that
    /// if it never is, as after a power cut, `fsck.ext4` looks at it.
    /// `clock` says what time it is, for the times written.
    pub fn open_to_write(disk: D, clock: Clock) -> Result<Self, Error<D::Error>> {
        let filesystem = Self::open(disk)?;
        let unwritable = filesystem.superblock.unwritable();
        let unwritable = crate::Features {
            incompat: unwritable.incompat & !crate::features::incompat::RECOVER,
            ..unwritable
        };
        if !unwritable.is_empty() {
            return Err(Error::Unsupported(unwritable));
        }
        // A journal left with changes replayed first, as Linux's mount.
        let disk = Self::recover(filesystem.disk)?;
        let mut filesystem = Self::open(disk)?;
        let journal = filesystem.journal()?;
        if let Some(journal) = &journal
            && journal.features().0 & crate::journal::features::CHECKSUM != 0
        {
            return Err(Error::NotWritable("a journal with jbd2's first checksums"));
        }
        let now = seconds(clock());
        let state = filesystem.superblock.mount_to_write(now);
        let time = clock();
        let generation = (time.seconds as u32 ^ time.nanoseconds.rotate_left(16)) | 1;
        filesystem.writing = Some(Writing {
            state,
            clock,
            generation,
            journal,
        });
        filesystem.commit()?;
        // What a power cut left on the orphan list given back, as Linux's
        // mount does.
        filesystem.clean_orphans()?;
        Ok(filesystem)
    }

    /// Close it: if it was opened to write, the transaction under way
    /// committed, then marked on the disk as unmounted, clean if it was
    /// when opened, as Linux's unmount, and everything written made sure
    /// of. Its disk back.
    pub fn close(mut self) -> Result<D, Error<D::Error>> {
        if self.writing.is_some() {
            self.give_back_all()?;
            self.sync()?;
        }
        if let Some(writing) = &self.writing {
            self.superblock.unmount(writing.state);
            self.commit()?;
        }
        Ok(self.disk)
    }

    /// Write the superblock, sealed, as Linux's `ext4_commit_super`, and
    /// make sure it's on the disk: straight there, not through the
    /// journal, as when Linux mounts and unmounts.
    fn commit(&mut self) -> Result<(), Error<D::Error>> {
        let now = self.now()?;
        self.superblock.seal(seconds(now));
        let bytes = *self.superblock.bytes();
        self.disk
            .write(crate::superblock::OFFSET, &bytes)
            .map_err(Error::Disk)?;
        self.disk.flush().map_err(Error::Disk)
    }

    /// What time it is, if it's opened to write.
    pub(crate) fn now(&self) -> Result<Timestamp, Error<D::Error>> {
        self.writing
            .as_ref()
            .map(|writing| (writing.clock)())
            .ok_or(Error::ReadOnly)
    }
}

/// A time's seconds, as the superblock keeps them: none before 1970.
fn seconds(time: Timestamp) -> u64 {
    u64::try_from(time.seconds).unwrap_or(0)
}
