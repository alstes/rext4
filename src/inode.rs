//! Inodes: each file's owner, permissions, size, times, and where its
//! data is. They're numbered from 1, in the block groups' parts of the
//! inode table, `s_inodes_per_group` each; 2 is the root folder's, and
//! the first eleven are the filesystem's own.
//!
//! An inode was 128 bytes in ext2; ext4's are bigger, 256 usually, the
//! fields after the first 128 as many as `i_extra_isize` says, the rest
//! room for extended attributes. As `struct ext4_inode` in Linux's
//! `fs/ext4/ext4.h`; the kernel's documentation:
//! <https://docs.kernel.org/filesystems/ext4/inodes.html>.

use alloc::vec;
use alloc::vec::Vec;

use crate::crc32c::crc32c;
use crate::superblock::Superblock;

/// The root folder's inode.
pub const ROOT: u32 = 2;

/// The first 128 bytes, ext2's inode; what's after is optional.
const OLD_SIZE: usize = 128;

/// Where the checksum's two halves are: the low half in the first 128
/// bytes, the high after them, if `i_extra_isize` reaches it.
const CHECKSUM_LOW: usize = 0x7c;
const CHECKSUM_HIGH: usize = 0x82;

/// `i_flags`' bits that matter to reading.
pub mod flags {
    /// A hashed directory (htree).
    pub const INDEX: u32 = 0x1000;
    /// `i_blocks` counts filesystem blocks, not 512 bytes.
    pub const HUGE_FILE: u32 = 0x40000;
    /// Its data is found through extents, not a block map.
    pub const EXTENTS: u32 = 0x80000;
    /// An extended attribute's value, in an inode of its own.
    pub const EA_INODE: u32 = 0x200000;
    /// Its data is in the inode itself.
    pub const INLINE_DATA: u32 = 0x10000000;
}

/// What kind of file an inode is: the top four bits of its mode, as
/// `stat`'s `st_mode` has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A named pipe.
    Fifo,
    /// A character device.
    CharacterDevice,
    /// A folder.
    Directory,
    /// A block device.
    BlockDevice,
    /// A file.
    Regular,
    /// A symbolic link.
    Symlink,
    /// A Unix socket.
    Socket,
}

/// A time, as an inode keeps it: seconds since 1970, and nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp {
    /// Seconds since 1970-01-01 00:00 UTC; before it, negative.
    pub seconds: i64,
    /// Nanoseconds after those.
    pub nanoseconds: u32,
}

impl Timestamp {
    /// A time from its 32 bits, `base`, and, in the fields after the
    /// first 128 bytes if there, `extra`: as Linux's
    /// `ext4_decode_extra_time`, `base` signed, from 1901 to 2038, and
    /// `extra`'s low two bits adding multiples of 2³² seconds, as far as
    /// 2446; its other 30 bits the nanoseconds.
    pub fn decode(base: u32, extra: Option<u32>) -> Self {
        let extra = extra.unwrap_or(0);
        Timestamp {
            seconds: i64::from(base as i32) + (i64::from(extra & 3) << 32),
            nanoseconds: extra >> 2,
        }
    }

    /// The time as `decode` takes it: its 32 bits, and its extra bits,
    /// as Linux's `ext4_encode_extra_time`, the seconds past what 32
    /// signed bits hold, in 2³² seconds, and the nanoseconds.
    pub fn encode(&self) -> (u32, u32) {
        let base = self.seconds as u32;
        let epochs = ((self.seconds - i64::from(base as i32)) >> 32) as u32 & 3;
        (base, epochs | self.nanoseconds << 2)
    }
}

/// An inode, checked.
#[derive(Clone, Debug)]
pub struct Inode {
    number: u32,
    raw: Vec<u8>,
    /// Whether `i_blocks` has a high half, and may count filesystem
    /// blocks: `huge_file`.
    huge_file: bool,
    /// How many 512-byte sectors are in a block, as a shift.
    sectors_shift: u32,
}

impl Inode {
    /// Inode `number`, from its bytes, `raw`, as long as the superblock
    /// says inodes are; not yet checked.
    pub(crate) fn new(superblock: &Superblock, number: u32, raw: Vec<u8>) -> Self {
        Inode {
            number,
            raw,
            huge_file: superblock.features().ro_compat & crate::features::ro_compat::HUGE_FILE != 0,
            sectors_shift: superblock.block_size().trailing_zeros() - 9,
        }
    }

    /// Its number.
    pub fn number(&self) -> u32 {
        self.number
    }

    /// The bytes, as read.
    pub fn bytes(&self) -> &[u8] {
        &self.raw
    }

    /// Whether it's all zeros: never used.
    pub(crate) fn is_zeros(&self) -> bool {
        self.raw.iter().all(|&byte| byte == 0)
    }

    /// How many bytes of the fields after the first 128 there are, as
    /// `i_extra_isize` says: Linux wants it to fit in the inode, and be a
    /// multiple of 4 (`ext4_iget_extra_inode`'s check).
    pub(crate) fn extra_size(&self) -> Option<usize> {
        if self.raw.len() <= OLD_SIZE {
            return Some(0);
        }
        let extra = usize::from(self.u16_at(0x80));
        (OLD_SIZE + extra <= self.raw.len() && extra.is_multiple_of(4)).then_some(extra)
    }

    /// Whether the field `size` bytes long at `at`, after the first 128
    /// bytes, is there (Linux's `EXT4_FITS_IN_INODE`).
    fn fits(&self, at: usize, size: usize) -> bool {
        self.extra_size()
            .is_some_and(|extra| at + size <= OLD_SIZE + extra)
    }

    /// The checksum kept, and the checksum as it should be: as Linux's
    /// `ext4_inode_csum`, CRC32C from a seed of the filesystem's seed,
    /// the inode's number and its generation, over all its bytes, the
    /// checksum's halves taken as 0. Only the low 16 bits, if the high
    /// half's field isn't there.
    pub(crate) fn checksums(&self, superblock: &Superblock) -> (u32, u32) {
        let seed = self.checksum_seed(superblock);
        let raw = &self.raw[..];
        let mut crc = crc32c(seed, &raw[..CHECKSUM_LOW]);
        crc = crc32c(crc, &[0, 0]);
        crc = crc32c(crc, &raw[CHECKSUM_LOW + 2..OLD_SIZE]);
        let mut kept = u32::from(self.u16_at(CHECKSUM_LOW));
        if raw.len() > OLD_SIZE {
            crc = crc32c(crc, &raw[OLD_SIZE..CHECKSUM_HIGH]);
            let mut after = CHECKSUM_HIGH;
            if self.fits(CHECKSUM_HIGH, 2) {
                crc = crc32c(crc, &[0, 0]);
                after += 2;
                kept |= u32::from(self.u16_at(CHECKSUM_HIGH)) << 16;
            }
            crc = crc32c(crc, &raw[after..]);
        }
        if !self.fits(CHECKSUM_HIGH, 2) {
            crc &= 0xffff;
        }
        (kept, crc)
    }

    /// Where the checksums of its inode and its own metadata, its extent
    /// tree's blocks, start: CRC32C from the filesystem's seed, over its
    /// number and its generation (Linux's `ei->i_csum_seed`).
    pub(crate) fn checksum_seed(&self, superblock: &Superblock) -> u32 {
        let seed = crc32c(superblock.checksum_seed(), &self.number.to_le_bytes());
        crc32c(seed, &self.generation().to_le_bytes())
    }

    /// Its mode: what kind of file it is, and its permissions.
    pub fn mode(&self) -> u16 {
        self.u16_at(0x00)
    }

    /// What kind of file it is, if the mode says one.
    pub fn kind(&self) -> Option<Kind> {
        Some(match self.mode() & 0xf000 {
            0x1000 => Kind::Fifo,
            0x2000 => Kind::CharacterDevice,
            0x4000 => Kind::Directory,
            0x6000 => Kind::BlockDevice,
            0x8000 => Kind::Regular,
            0xa000 => Kind::Symlink,
            0xc000 => Kind::Socket,
            _ => return None,
        })
    }

    /// Its permissions, with set-user-ID, set-group-ID and sticky:
    /// the mode's low 12 bits.
    pub fn permissions(&self) -> u16 {
        self.mode() & 0o7777
    }

    /// Its owner: 16 bits at 0x02, the high 16 at 0x78.
    pub fn uid(&self) -> u32 {
        u32::from(self.u16_at(0x78)) << 16 | u32::from(self.u16_at(0x02))
    }

    /// Its group: 16 bits at 0x18, the high 16 at 0x7a.
    pub fn gid(&self) -> u32 {
        u32::from(self.u16_at(0x7a)) << 16 | u32::from(self.u16_at(0x18))
    }

    /// How big it is, in bytes: 32 bits at 0x04, the high 32 at 0x6c.
    pub fn size(&self) -> u64 {
        u64::from(self.u32_at(0x6c)) << 32 | u64::from(self.u32_at(0x04))
    }

    /// How many directory entries lead to it. 0: deleted, or about to
    /// be.
    pub fn links(&self) -> u16 {
        self.u16_at(0x1a)
    }

    /// How much of the disk it takes, in 512-byte sectors, as `stat`'s
    /// `st_blocks`: as Linux's `ext4_inode_blocks`, `i_blocks`, with
    /// `huge_file` its high 16 bits at 0x74 too, and counting filesystem
    /// blocks if the inode's `HUGE_FILE` flag says so.
    pub fn sectors(&self) -> u64 {
        let low = u64::from(self.u32_at(0x1c));
        if !self.huge_file {
            return low;
        }
        let blocks = u64::from(self.u16_at(0x74)) << 32 | low;
        if self.flags() & flags::HUGE_FILE != 0 {
            blocks << self.sectors_shift
        } else {
            blocks
        }
    }

    /// Its flags: [`flags`].
    pub fn flags(&self) -> u32 {
        self.u32_at(0x20)
    }

    /// Its generation, for NFS's file handles; in its checksum too.
    pub fn generation(&self) -> u32 {
        self.u32_at(0x64)
    }

    /// The block holding its extended attributes, if any: 32 bits at
    /// 0x68, the high 16 at 0x76.
    pub fn attributes_block(&self) -> u64 {
        u64::from(self.u16_at(0x76)) << 32 | u64::from(self.u32_at(0x68))
    }

    /// Where its data is: 60 bytes, the root of its extent tree, or ext2's
    /// block map, or a short symbolic link's target, or inline data.
    pub fn block_area(&self) -> &[u8; 60] {
        self.raw[0x28..0x64].try_into().unwrap()
    }

    /// When it was last read.
    pub fn accessed(&self) -> Timestamp {
        self.time(0x08, 0x8c)
    }

    /// When its inode last changed.
    pub fn changed(&self) -> Timestamp {
        self.time(0x0c, 0x84)
    }

    /// When its data last changed.
    pub fn modified(&self) -> Timestamp {
        self.time(0x10, 0x88)
    }

    /// When it was made, if the inode has room for it.
    pub fn created(&self) -> Option<Timestamp> {
        self.fits(0x90, 4).then(|| self.time(0x90, 0x94))
    }

    /// When it was deleted, if it was: 0 if not.
    pub fn deleted(&self) -> u32 {
        self.u32_at(0x14)
    }

    /// A new inode, `number`, never used: a file of kind `mode` says,
    /// owned by `owner`, user and group, made `now`, with `links` entries
    /// leading to it; its generation `generation`, for its checksum's seed
    /// and NFS; the fields after the first 128 bytes as long as Linux
    /// makes them (`s_want_extra_isize`, at least 32), if there's room.
    /// Its data, none: the caller's to set.
    pub(crate) fn fresh(
        superblock: &Superblock,
        number: u32,
        mode: u16,
        owner: (u32, u32),
        links: u16,
        now: Timestamp,
        generation: u32,
    ) -> Self {
        let size = superblock.inode_size() as usize;
        let mut inode = Inode::new(superblock, number, vec![0; size]);
        if size > OLD_SIZE {
            let wanted = superblock.wanted_extra_size().max(32) as usize;
            inode.set_u16(0x80, wanted.min(size - OLD_SIZE) as u16);
        }
        inode.set_u16(0x00, mode);
        inode.set_u16(0x02, owner.0 as u16);
        inode.set_u16(0x78, (owner.0 >> 16) as u16);
        inode.set_u16(0x18, owner.1 as u16);
        inode.set_u16(0x7a, (owner.1 >> 16) as u16);
        inode.set_u16(0x1a, links);
        inode.set_u32(0x64, generation);
        inode.set_time(0x08, 0x8c, now);
        inode.set_time(0x0c, 0x84, now);
        inode.set_time(0x10, 0x88, now);
        inode.set_time(0x90, 0x94, now);
        inode
    }

    /// Its flags changed.
    pub(crate) fn set_flags(&mut self, flags: u32) {
        self.set_u32(0x20, flags);
    }

    /// Who may read, write and run it changed: the mode's low 12 bits,
    /// its kind kept.
    pub(crate) fn set_permissions(&mut self, permissions: u16) {
        self.set_u16(0x00, (self.mode() & 0xf000) | (permissions & 0o7777));
    }

    /// How many entries lead to it changed.
    pub(crate) fn set_links(&mut self, links: u16) {
        self.set_u16(0x1a, links);
    }

    /// Deleted at `now`, as Linux's `ext4_evict_inode` leaves it: no
    /// entries leading to it, and when, in 32 bits.
    pub(crate) fn set_deleted(&mut self, now: Timestamp) {
        self.set_u16(0x1a, 0);
        self.set_u32(0x14, now.seconds as u32);
    }

    /// The next orphan in the list from the superblock: kept where its
    /// deletion time would be, as Linux's `NEXT_ORPHAN`.
    pub(crate) fn next_orphan(&self) -> u32 {
        self.u32_at(0x14)
    }

    /// The next orphan changed.
    pub(crate) fn set_next_orphan(&mut self, number: u32) {
        self.set_u32(0x14, number);
    }

    /// No extended attributes' block: 0 at 0x68 and 0x76.
    pub(crate) fn clear_attributes_block(&mut self) {
        self.set_u32(0x68, 0);
        self.set_u16(0x76, 0);
    }

    /// Its times set, as `utimensat`: when it was last read, `accessed`,
    /// and when its data last changed, `modified`, each if given; its
    /// inode changed at `now`.
    pub(crate) fn set_times(
        &mut self,
        accessed: Option<Timestamp>,
        modified: Option<Timestamp>,
        now: Timestamp,
    ) {
        if let Some(accessed) = accessed {
            self.set_time(0x08, 0x8c, accessed);
        }
        if let Some(modified) = modified {
            self.set_time(0x10, 0x88, modified);
        }
        self.set_changed(now);
    }

    /// Its inode changed at `now`.
    pub(crate) fn set_changed(&mut self, now: Timestamp) {
        self.set_time(0x0c, 0x84, now);
    }

    /// Its size changed.
    pub(crate) fn set_size(&mut self, size: u64) {
        self.set_u32(0x04, size as u32);
        self.set_u32(0x6c, (size >> 32) as u32);
    }

    /// How much of the disk it takes changed, in 512-byte sectors: with
    /// `huge_file`, up to 2⁴⁸; else 2³². Linux's `ext4_inode_blocks_set`,
    /// but for counting in filesystem blocks, past 2⁴⁸ sectors, 128 TiB,
    /// which rext4 doesn't.
    pub(crate) fn set_sectors(&mut self, sectors: u64) -> bool {
        let most = if self.huge_file { 1 << 48 } else { 1 << 32 };
        if sectors >= most {
            return false;
        }
        self.set_u32(0x1c, sectors as u32);
        if self.huge_file {
            self.set_u16(0x74, (sectors >> 32) as u16);
            self.set_u32(0x20, self.flags() & !flags::HUGE_FILE);
        }
        true
    }

    /// Its data changed at `now`, so its inode too.
    pub(crate) fn set_modified(&mut self, now: Timestamp) {
        self.set_time(0x10, 0x88, now);
        self.set_time(0x0c, 0x84, now);
    }

    /// Its 60 bytes, where its data is.
    pub(crate) fn block_area_mut(&mut self) -> &mut [u8] {
        &mut self.raw[0x28..0x64]
    }

    /// Its checksum worked out again, if the filesystem has them, so it
    /// can be written.
    pub(crate) fn seal(&mut self, superblock: &Superblock) {
        if !superblock.has_metadata_checksums() {
            return;
        }
        let (_, checksum) = self.checksums(superblock);
        self.set_u16(CHECKSUM_LOW, checksum as u16);
        if self.fits(CHECKSUM_HIGH, 2) {
            self.set_u16(CHECKSUM_HIGH, (checksum >> 16) as u16);
        }
    }

    /// A time: its 32 bits at `base`, its extra bits at `extra` if
    /// there's room.
    fn set_time(&mut self, base: usize, extra: usize, time: Timestamp) {
        let (low, high) = time.encode();
        self.set_u32(base, low);
        if self.fits(extra, 4) {
            self.set_u32(extra, high);
        }
    }

    fn set_u16(&mut self, at: usize, value: u16) {
        self.raw[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn set_u32(&mut self, at: usize, value: u32) {
        self.raw[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// The time whose 32 bits are at `base`, and whose extra bits at
    /// `extra`, if the inode has room for them.
    fn time(&self, base: usize, extra: usize) -> Timestamp {
        let extra = self.fits(extra, 4).then(|| self.u32_at(extra));
        Timestamp::decode(self.u32_at(base), extra)
    }

    fn u16_at(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.raw[at], self.raw[at + 1]])
    }

    fn u32_at(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.raw[at..at + 4].try_into().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::Timestamp;

    /// Before 1970: its 32 bits signed.
    #[test]
    fn before_1970() {
        assert_eq!(
            Timestamp::decode(0xff27_95e4, Some(0)).seconds,
            -14_182_940 // 1969-07-20 20:17:40
        );
    }

    /// After 2038: the extra bits' epoch, and nanoseconds.
    #[test]
    fn after_2038() {
        // 2040-01-01 00:00:00.5: 2,208,988,800 s, past 2³¹, so its 32
        // bits are negative, and the epoch, 1, adds 2³².
        let seconds: i64 = 2_208_988_800;
        let base = seconds as u32;
        assert_eq!(
            Timestamp::decode(base, Some(500_000_000 << 2 | 1)),
            Timestamp {
                seconds,
                nanoseconds: 500_000_000
            }
        );
    }

    /// Without the extra field: 1901 to 2038.
    #[test]
    fn without_extra() {
        assert_eq!(Timestamp::decode(0x7fff_ffff, None).seconds, 0x7fff_ffff);
        assert_eq!(Timestamp::decode(0x8000_0000, None).seconds, -0x8000_0000);
    }
}
