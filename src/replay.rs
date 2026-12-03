//! Replaying the journal, as Linux's jbd2 does when it mounts a
//! filesystem that wasn't unmounted (`fs/jbd2/recovery.c`): three passes
//! over its log, from where its superblock says it starts.
//!
//! The log is transactions, one after another, round the journal's file:
//! each a descriptor block, listing where on the filesystem each of the
//! blocks after it goes (its tags), more descriptors and their blocks,
//! perhaps revoke blocks, listing blocks not to replay from earlier
//! transactions, as they were freed and used again since; then a commit
//! block, which says it's whole. Each block starts with the journal's
//! mark, its kind and its transaction's number; a block of data that
//! starts with the mark itself has it zeroed, and its tag says so
//! (escaped).
//!
//! The first pass finds where the log ends: the last transaction with a
//! commit block, its checksum right. The second gathers the revoked
//! blocks. The third writes each block in place, unless a transaction
//! as late or later revoked it. Then the journal is empty.

use alloc::collections::BTreeMap;

use crate::crc32c::crc32c;
use crate::journal::{Journal, MAGIC, be32, kind};
use crate::{Error, Filesystem, Writable};

/// A tag's flags: the block's first 4 bytes were the mark, zeroed; the
/// same journal as the tag before, so no UUID after it; the last tag.
const ESCAPED: u32 = 0x1;
const SAME_UUID: u32 = 0x2;
const LAST_TAG: u32 = 0x8;

/// The three passes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    Scan,
    Revoke,
    Replay,
}

/// What a pass found: where the log ends, and the revoked blocks, each
/// with the latest transaction revoking it.
#[derive(Default)]
struct Found {
    end: u32,
    revoked: BTreeMap<u64, u32>,
}

/// Whether transaction `a` is after or the same as `b`, round 2³², as
/// Linux's `tid_geq`.
fn after_or_same(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) as i32 >= 0
}

impl<D: Writable> Filesystem<D> {
    /// Replay the journal on `disk`, if it has changes left in it, as
    /// Linux does when it mounts the filesystem, even read-only: then the
    /// filesystem no longer needs recovery. Its disk back, for opening.
    pub fn recover(disk: D) -> Result<D, Error<D::Error>> {
        let mut filesystem = Self::open(disk)?;
        let Some(journal) = filesystem.journal()? else {
            return Ok(filesystem.disk);
        };
        if journal.start() != 0 {
            let mut found = Found::default();
            for pass in [Pass::Scan, Pass::Revoke, Pass::Replay] {
                filesystem.pass(&journal, pass, &mut found)?;
            }
            filesystem.disk.flush().map_err(Error::Disk)?;
            // Empty: nothing to replay, the next transaction one after
            // the last replayed, as Linux's `jbd2_journal_recover`.
            let mut raw = journal.raw.clone();
            raw[0x18..0x1c].copy_from_slice(&found.end.wrapping_add(1).to_be_bytes());
            raw[0x1c..0x20].fill(0);
            if journal.has_checksums() {
                raw[0xfc..0x100].fill(0);
                let checksum = crc32c(!0, &raw);
                raw[0xfc..0x100].copy_from_slice(&checksum.to_be_bytes());
            }
            let at = filesystem.journal_block_of(&journal.inode, 0)?;
            let at = filesystem.offset(at, 0)?;
            filesystem.disk.write(at, &raw).map_err(Error::Disk)?;
        }
        // The superblock again, as the journal may have had it: then no
        // longer needing recovery.
        let mut filesystem = Self::open(filesystem.disk)?;
        if filesystem.superblock.needs_recovery() {
            filesystem.superblock.set_recovered();
            let bytes = *filesystem.superblock.bytes();
            filesystem
                .disk
                .write(crate::superblock::OFFSET, &bytes)
                .map_err(Error::Disk)?;
        }
        filesystem.disk.flush().map_err(Error::Disk)?;
        Ok(filesystem.disk)
    }

    /// One pass over the log, as Linux's `do_one_pass`.
    fn pass(
        &mut self,
        journal: &Journal,
        pass: Pass,
        found: &mut Found,
    ) -> Result<(), Error<D::Error>> {
        let block_size = self.superblock.block_size() as usize;
        let mut sequence = journal.sequence();
        let mut next = journal.start();
        let advance = |block: &mut u32| {
            *block += 1;
            if *block >= journal.blocks() {
                *block = journal.first();
            }
        };
        // Each block's checksum, as a descriptor's tail and a revoke
        // block's keep it: CRC32C from the journal's seed over the block,
        // the tail taken as 0.
        let tail_right = |block: &[u8]| {
            if !journal.has_checksums() {
                return true;
            }
            let mut copy = block.to_vec();
            copy[block_size - 4..].fill(0);
            crc32c(journal.checksum_seed(), &copy) == be32(block, block_size - 4)
        };
        loop {
            if pass != Pass::Scan && after_or_same(sequence, found.end) {
                break;
            }
            let block = self.journal_block(journal, next)?;
            advance(&mut next);
            if be32(&block, 0) != MAGIC || be32(&block, 8) != sequence {
                break;
            }
            match be32(&block, 4) {
                kind::DESCRIPTOR => {
                    if !tail_right(&block) {
                        break;
                    }
                    let tail = if journal.has_checksums() { 4 } else { 0 };
                    let size = journal.tag_size();
                    let mut at = 12;
                    while at + size + tail <= block_size {
                        let tag = &block[at..at + size];
                        let (number, flags, checksum) = if journal.is_v3() {
                            let high = if journal.is_64bit() { be32(tag, 8) } else { 0 };
                            (
                                u64::from(high) << 32 | u64::from(be32(tag, 0)),
                                be32(tag, 4),
                                be32(tag, 12),
                            )
                        } else {
                            let high = if journal.is_64bit() { be32(tag, 8) } else { 0 };
                            let checksum = u32::from(u16::from_be_bytes([tag[4], tag[5]]));
                            let flags = u32::from(u16::from_be_bytes([tag[6], tag[7]]));
                            (
                                u64::from(high) << 32 | u64::from(be32(tag, 0)),
                                flags,
                                checksum,
                            )
                        };
                        at += size;
                        if flags & SAME_UUID == 0 {
                            at += 16;
                        }
                        let logged = next;
                        advance(&mut next);
                        if pass == Pass::Replay
                            && !found
                                .revoked
                                .get(&number)
                                .is_some_and(|&by| after_or_same(by, sequence))
                        {
                            let mut data = self.journal_block(journal, logged)?;
                            // Its checksum, from the transaction's number:
                            // if wrong, not written, as Linux skips it.
                            let mut crc = crc32c(journal.checksum_seed(), &sequence.to_be_bytes());
                            crc = crc32c(crc, &data);
                            let right = !journal.has_checksums()
                                || if journal.is_v3() {
                                    crc == checksum
                                } else {
                                    crc & 0xffff == checksum
                                };
                            if right {
                                if flags & ESCAPED != 0 {
                                    data[0..4].copy_from_slice(&MAGIC.to_be_bytes());
                                }
                                let at = self.offset(number, 0)?;
                                if number >= self.superblock.blocks() {
                                    return Err(Error::Corrupt("a block the journal logged"));
                                }
                                self.disk.write(at, &data).map_err(Error::Disk)?;
                            }
                        }
                        if flags & LAST_TAG != 0 {
                            break;
                        }
                    }
                }
                kind::COMMIT => {
                    if pass == Pass::Scan && journal.has_checksums() {
                        // CRC32C from the journal's seed over the block,
                        // its checksum's first word, at 0x10, taken as 0,
                        // as Linux's `jbd2_commit_block_csum_verify`.
                        let mut copy = block.clone();
                        copy[0x10..0x14].fill(0);
                        let kept = be32(&block, 0x10);
                        if crc32c(journal.checksum_seed(), &copy) != kept {
                            break;
                        }
                    }
                    sequence = sequence.wrapping_add(1);
                }
                kind::REVOKE => {
                    if !tail_right(&block) {
                        break;
                    }
                    if pass == Pass::Revoke {
                        // How many bytes are used, its header's 16 too,
                        // then the blocks, 4 or 8 bytes each.
                        let used = (be32(&block, 12) as usize).min(block_size);
                        let each = if journal.is_64bit() { 8 } else { 4 };
                        let mut at = 16;
                        while at + each <= used {
                            let number = if each == 8 {
                                u64::from(be32(&block, at)) << 32 | u64::from(be32(&block, at + 4))
                            } else {
                                u64::from(be32(&block, at))
                            };
                            let by = found.revoked.entry(number).or_insert(sequence);
                            if after_or_same(sequence, *by) {
                                *by = sequence;
                            }
                            at += each;
                        }
                    }
                }
                _ => break,
            }
        }
        if pass == Pass::Scan {
            found.end = sequence;
        }
        Ok(())
    }
}
