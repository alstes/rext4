//! Writing through the journal: each change rext4 makes, a handle in a
//! transaction, as each of Linux's system calls is a handle in one of
//! jbd2's; many changes in one transaction, as Linux gathers them.
//!
//! While changes are made, the metadata blocks they change are kept, as
//! they are now, in memory (`Filesystem::pending`), and what's read sees
//! them; a file's data goes straight to its place, as in Linux's ordered
//! mode, its default. A block changed by many changes, a bitmap, a
//! folder's, a part of the inode table, is written once for them all.
//!
//! The transaction commits, as Linux's does, once it's 5 seconds old
//! (ext4's `commit=` mount option, 5 by default), checked after each
//! change, or at `commit_if_due`, which the caller may call on a timer,
//! as rext4 has none; once it has a quarter of the journal's blocks, as
//! jbd2's `j_max_transaction_buffers`; at `sync`, as for Linux's `fsync`
//! and `sync`; and at `close`. A power cut before then loses the changes
//! since the last commit, all of them, as on Linux, never some of one.
//!
//! Blocks given back in the transaction aren't taken again until it's
//! committed, as Linux's ext4 keeps them (`ext4_mb_free_metadata`): a
//! file's data written to one, if the power went first, would be on a
//! block the removal never made free.
//!
//! It commits as jbd2's
//! `jbd2_journal_commit_transaction`: the superblock joins it, with the
//! counts; the data is made sure of; the blocks go into the journal's
//! log, after descriptor blocks saying where each belongs, and the
//! journal's superblock says where the log starts; then a commit block,
//! once all that's on the disk; then the blocks are written in place
//! (checkpointed), and the journal is empty again.
//!
//! Linux leaves transactions in the journal a while, and checkpoints
//! later; rext4 checkpoints each at once, which is slower, but simpler,
//! and as safe: a power cut before the commit block is on
//! the disk leaves the change undone, after it, replayed whole.

use alloc::vec;
use alloc::vec::Vec;

use crate::crc32c::crc32c;
use crate::journal::{Journal, MAGIC, be32, kind};
use crate::{Error, Filesystem, Writable};

/// A tag's flags (see `replay.rs`).
const ESCAPED: u32 = 0x1;
const SAME_UUID: u32 = 0x2;
const LAST_TAG: u32 = 0x8;

/// How old a transaction may get, in seconds, before it's committed: as
/// ext4's `commit=` mount option, 5 by default (`JBD2_DEFAULT_MAX_COMMIT_AGE`).
pub const COMMIT_INTERVAL: i64 = 5;

impl<D: Writable> Filesystem<D> {
    /// Make a change, `change`, in the transaction under way, even if it
    /// failed partway, as Linux keeps a handle's changes whatever
    /// happened in it; then committed if it's due: old enough, or big
    /// enough.
    pub(crate) fn transaction<T>(
        &mut self,
        change: impl FnOnce(&mut Self) -> Result<T, Error<D::Error>>,
    ) -> Result<T, Error<D::Error>> {
        let result = change(self);
        let committed = self.commit_if_due();
        let value = result?;
        committed?;
        Ok(value)
    }

    /// As `transaction`, for a change that takes blocks, and undoes
    /// itself if it fails, or can be made again: out of space while
    /// blocks given back wait for their commit, the transaction
    /// committed, and the change made again, as Linux's ext4 does for
    /// creating and writing (`ext4_should_retry_alloc`).
    pub(crate) fn transaction_taking<T>(
        &mut self,
        mut change: impl FnMut(&mut Self) -> Result<T, Error<D::Error>>,
    ) -> Result<T, Error<D::Error>> {
        let mut result = change(self);
        if matches!(result, Err(Error::NoSpace)) && !self.freed.is_empty() {
            self.commit_transaction()?;
            result = change(self);
        }
        let committed = self.commit_if_due();
        let value = result?;
        committed?;
        Ok(value)
    }

    /// Commit the transaction under way if it's due: `COMMIT_INTERVAL`
    /// seconds since its first change, or a quarter of the journal's
    /// blocks changed. For a caller's timer, so that changes don't wait
    /// for the next to be committed.
    pub fn commit_if_due(&mut self) -> Result<(), Error<D::Error>> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let now = self.now()?.seconds;
        let started = *self.started.get_or_insert(now);
        let most = self
            .writing
            .as_ref()
            .and_then(|writing| writing.journal.as_ref())
            .map_or(0, |journal| {
                (journal.blocks() - journal.first()) as usize / 4
            });
        if now - started >= COMMIT_INTERVAL || now < started || self.pending.len() >= most {
            self.commit_transaction()?;
        }
        Ok(())
    }

    /// Commit the transaction under way, whatever its age, as Linux's
    /// `fsync` and `sync`: every change made so far on the disk, safe
    /// from a power cut.
    pub fn sync(&mut self) -> Result<(), Error<D::Error>> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.commit_transaction()
    }

    /// Whether there are changes not yet committed.
    pub fn uncommitted(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Commit the transaction under way, and checkpoint it.
    fn commit_transaction(&mut self) -> Result<(), Error<D::Error>> {
        let Some(journal) = self
            .writing
            .as_ref()
            .and_then(|writing| writing.journal.clone())
        else {
            self.pending.clear();
            self.freed.clear();
            self.started = None;
            return Ok(());
        };
        // The superblock too, as it is now, its counts right.
        let now = self.now()?;
        self.superblock
            .seal(u64::try_from(now.seconds).unwrap_or(0));
        let bytes = *self.superblock.bytes();
        self.write(crate::superblock::OFFSET, &bytes)?;
        let blocks: Vec<(u64, Vec<u8>)> = core::mem::take(&mut self.pending).into_iter().collect();
        self.started = None;

        let block_size = self.superblock.block_size() as usize;
        let sequence = journal.sequence();
        let seed = journal.checksum_seed();
        let tail = if journal.has_checksums() { 4 } else { 0 };
        let tag_size = journal.tag_size();
        // The log: descriptor blocks, each followed by the blocks its
        // tags list.
        let mut log: Vec<Vec<u8>> = Vec::new();
        let mut index = 0;
        while index < blocks.len() {
            let mut descriptor = header(block_size, kind::DESCRIPTOR, sequence);
            let at_descriptor = log.len();
            log.push(Vec::new());
            let mut at = 12;
            let mut last_tag = 0;
            let mut first = true;
            while index < blocks.len()
                && at + tag_size + if first { 16 } else { 0 } + tail <= block_size
            {
                let (number, data) = &blocks[index];
                let mut stored = data.clone();
                // A block starting with the journal's mark: zeroed there,
                // and its tag says so, so replay doesn't take it for one.
                let escaped = be32(&stored, 0) == MAGIC;
                if escaped {
                    stored[0..4].fill(0);
                }
                let mut checksum = crc32c(seed, &sequence.to_be_bytes());
                checksum = crc32c(checksum, &stored);
                let flags = if escaped { ESCAPED } else { 0 } | if first { 0 } else { SAME_UUID };
                let tag = &mut descriptor[at..at + tag_size];
                tag[0..4].copy_from_slice(&(*number as u32).to_be_bytes());
                if journal.is_v3() {
                    tag[4..8].copy_from_slice(&flags.to_be_bytes());
                    tag[8..12].copy_from_slice(&((*number >> 32) as u32).to_be_bytes());
                    tag[12..16].copy_from_slice(&checksum.to_be_bytes());
                } else {
                    if journal.has_checksums() {
                        tag[4..6].copy_from_slice(&(checksum as u16).to_be_bytes());
                    }
                    tag[6..8].copy_from_slice(&(flags as u16).to_be_bytes());
                    if journal.is_64bit() {
                        tag[8..12].copy_from_slice(&((*number >> 32) as u32).to_be_bytes());
                    }
                }
                if !journal.is_64bit() && *number >> 32 != 0 {
                    return Err(Error::Corrupt("a block past a 32-bit journal's reach"));
                }
                last_tag = at;
                at += tag_size;
                if first {
                    // The journal's UUID, after the first tag.
                    descriptor[at..at + 16].copy_from_slice(&journal.raw[0x30..0x40]);
                    at += 16;
                }
                first = false;
                log.push(stored);
                index += 1;
            }
            // The last tag says so.
            let tag = &mut descriptor[last_tag..last_tag + tag_size];
            if journal.is_v3() {
                let flags = be32(tag, 4) | LAST_TAG;
                tag[4..8].copy_from_slice(&flags.to_be_bytes());
            } else {
                let flags = u16::from_be_bytes([tag[6], tag[7]]) | LAST_TAG as u16;
                tag[6..8].copy_from_slice(&flags.to_be_bytes());
            }
            seal_tail(&journal, &mut descriptor);
            log[at_descriptor] = descriptor;
        }
        if log.len() + 1 > (journal.blocks() - journal.first()) as usize {
            return Err(Error::NotWritable("a change bigger than the journal"));
        }

        // The data, then the log, and the journal's superblock saying
        // where it starts, all on the disk before the commit block.
        self.disk.flush().map_err(Error::Disk)?;
        for (offset, block) in log.iter().enumerate() {
            self.write_journal_block(&journal, journal.first() + offset as u32, block)?;
        }
        let mut started = journal.clone();
        set_be32(&mut started.raw, 0x18, sequence);
        set_be32(&mut started.raw, 0x1c, journal.first());
        self.write_journal_superblock(&mut started)?;
        self.disk.flush().map_err(Error::Disk)?;

        // The commit block: when, and its checksum, as Linux's
        // `jbd2_commit_block_csum_set`.
        let mut commit = header(block_size, kind::COMMIT, sequence);
        commit[0x30..0x38].copy_from_slice(&(now.seconds as u64).to_be_bytes());
        commit[0x38..0x3c].copy_from_slice(&now.nanoseconds.to_be_bytes());
        if journal.has_checksums() {
            let checksum = crc32c(seed, &commit);
            commit[0x10..0x14].copy_from_slice(&checksum.to_be_bytes());
        }
        self.write_journal_block(&journal, journal.first() + log.len() as u32, &commit)?;
        self.disk.flush().map_err(Error::Disk)?;

        // Checkpointed: in place, then the journal empty.
        for (number, data) in &blocks {
            self.disk
                .write(*number * block_size as u64, data)
                .map_err(Error::Disk)?;
        }
        self.disk.flush().map_err(Error::Disk)?;
        let mut empty = started;
        set_be32(&mut empty.raw, 0x18, sequence.wrapping_add(1));
        set_be32(&mut empty.raw, 0x1c, 0);
        self.write_journal_superblock(&mut empty)?;
        self.disk.flush().map_err(Error::Disk)?;
        if let Some(writing) = &mut self.writing {
            writing.journal = Some(empty);
        }
        // What it gave back free to take again.
        self.freed.clear();
        Ok(())
    }

    fn write_journal_block(
        &mut self,
        journal: &Journal,
        block: u32,
        data: &[u8],
    ) -> Result<(), Error<D::Error>> {
        let at = self.journal_block_of(&journal.inode, block)?;
        let at = self.offset(at, 0)?;
        self.disk.write(at, data).map_err(Error::Disk)
    }

    /// The journal's superblock, its checksum worked out again, written.
    fn write_journal_superblock(&mut self, journal: &mut Journal) -> Result<(), Error<D::Error>> {
        if journal.has_checksums() {
            journal.raw[0xfc..0x100].fill(0);
            let checksum = crc32c(!0, &journal.raw);
            journal.raw[0xfc..0x100].copy_from_slice(&checksum.to_be_bytes());
        }
        let raw = journal.raw.clone();
        self.write_journal_block(journal, 0, &raw)
    }
}

/// A journal block's header: the mark, its kind, its transaction.
fn header(block_size: usize, kind: u32, sequence: u32) -> Vec<u8> {
    let mut block = vec![0; block_size];
    set_be32(&mut block, 0, MAGIC);
    set_be32(&mut block, 4, kind);
    set_be32(&mut block, 8, sequence);
    block
}

/// A descriptor or revoke block's checksum, in its last 4 bytes, with v2
/// or v3: CRC32C from the journal's seed over the block, those taken as
/// 0, as Linux's `jbd2_descriptor_block_csum_set`.
fn seal_tail(journal: &Journal, block: &mut [u8]) {
    if !journal.has_checksums() {
        return;
    }
    let end = block.len() - 4;
    block[end..].fill(0);
    let checksum = crc32c(journal.checksum_seed(), block);
    block[end..].copy_from_slice(&checksum.to_be_bytes());
}

fn set_be32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}
