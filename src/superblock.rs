//! The superblock: what the filesystem is, how big, and which features
//! it uses. It's always 1,024 bytes, 1,024 bytes from the start, whatever
//! the block size; copies of it are in some block groups, for
//! `fsck.ext4` when this one is lost. Its fields, little-endian, as
//! `struct ext4_super_block` in Linux's `fs/ext4/ext4.h` has them, and
//! as the kernel documents them:
//! <https://docs.kernel.org/filesystems/ext4/super.html>.
//!
//! It's kept as it was read, its fields read from the bytes when asked:
//! so writing it back later changes only what's changed.

use crate::crc32c::crc32c;
use crate::features::{Features, compat, incompat, ro_compat};
use crate::{Disk, Error};

/// Where the superblock is, in bytes from the start.
pub const OFFSET: u64 = 1024;
/// How big it is.
pub const SIZE: usize = 1024;

/// What's at byte 0x38.
const MAGIC: u16 = 0xef53;

/// The features of `incompat` that rext4 reads. Others it leaves alone,
/// as Linux leaves a filesystem with one it doesn't know.
///
/// `RECOVER` is among them: the journal has changes not yet replayed, so
/// what's read is as it was before them, as Linux's `norecovery` reads
/// it; `Superblock::needs_recovery` says so.
const READ_INCOMPAT: u32 = incompat::FILETYPE
    | incompat::RECOVER
    | incompat::EXTENTS
    | incompat::BIT64
    | incompat::MMP
    | incompat::FLEX_BG
    | incompat::EA_INODE
    | incompat::CSUM_SEED
    | incompat::LARGEDIR;

/// The features of each set rext4 writes: a filesystem with any other
/// is only read, as Linux mounts one with a `ro_compat` feature it
/// doesn't know only read-only. `mmp`, multiple-mount protection, waits
/// for its block kept up to date while mounted; `fast_commit`, for its
/// log. `orphan_present`, orphans perhaps listed, they're given back as
/// it's opened, as Linux's mount does.
pub const WRITE_COMPAT: u32 = compat::DIR_PREALLOC
    | compat::IMAGIC_INODES
    | compat::HAS_JOURNAL
    | compat::EXT_ATTR
    | compat::RESIZE_INODE
    | compat::DIR_INDEX
    | compat::LAZY_BG
    | compat::SPARSE_SUPER2
    | compat::STABLE_INODES
    | compat::ORPHAN_FILE;
pub const WRITE_INCOMPAT: u32 = incompat::FILETYPE
    | incompat::EXTENTS
    | incompat::BIT64
    | incompat::FLEX_BG
    | incompat::EA_INODE
    | incompat::CSUM_SEED
    | incompat::LARGEDIR;
pub const WRITE_RO_COMPAT: u32 = ro_compat::SPARSE_SUPER
    | ro_compat::LARGE_FILE
    | ro_compat::HUGE_FILE
    | ro_compat::GDT_CSUM
    | ro_compat::DIR_NLINK
    | ro_compat::EXTRA_ISIZE
    | ro_compat::METADATA_CSUM
    | ro_compat::ORPHAN_PRESENT;

/// How many mounts before `fsck.ext4` checks it, if it says none at all:
/// Linux's `EXT4_DFL_MAX_MNT_COUNT`.
const DEFAULT_MOST_MOUNTS: u16 = 20;

/// `s_state`'s bits: unmounted cleanly; errors found.
const STATE_CLEAN: u16 = 0x1;
const STATE_ERRORS: u16 = 0x2;

/// `s_checksum_type`'s only value: CRC32C.
const CHECKSUM_CRC32C: u8 = 1;

/// The superblock, checked.
#[derive(Clone)]
pub struct Superblock {
    raw: [u8; SIZE],
}

impl Superblock {
    /// Read the superblock from `disk`, and check it.
    pub fn read<D: Disk + ?Sized>(disk: &D) -> Result<Self, Error<D::Error>> {
        let mut raw = [0; SIZE];
        disk.read(OFFSET, &mut raw).map_err(Error::Disk)?;
        Self::from_bytes(raw)
    }

    /// Check a superblock's bytes, as Linux does before it mounts one
    /// (`ext4_fill_super`): the magic number, the checksum, the features,
    /// and that its sizes make sense together.
    pub fn from_bytes<E>(raw: [u8; SIZE]) -> Result<Self, Error<E>> {
        let superblock = Superblock { raw };
        if superblock.u16_at(0x38) != MAGIC {
            return Err(Error::NotExt4);
        }
        let features = superblock.features();
        if features.ro_compat & ro_compat::METADATA_CSUM != 0 {
            if superblock.raw[0x175] != CHECKSUM_CRC32C {
                return Err(Error::Corrupt("an unknown checksum type"));
            }
            if superblock.u32_at(0x3fc) != superblock.checksum() {
                return Err(Error::Checksum("the superblock"));
            }
        }
        let unknown = features.incompat & !READ_INCOMPAT;
        if unknown != 0 {
            return Err(Error::Unsupported(Features {
                incompat: unknown,
                ..Features::default()
            }));
        }
        superblock.check_sizes()?;
        Ok(superblock)
    }

    /// That the sizes make sense, as Linux checks them.
    fn check_sizes<E>(&self) -> Result<(), Error<E>> {
        // Linux's blocks are 1 KiB to 64 KiB.
        if self.u32_at(0x18) > 6 {
            return Err(Error::Corrupt("the block size"));
        }
        let block_size = self.block_size();
        let inode_size = self.inode_size();
        if !inode_size.is_power_of_two() || inode_size < 128 || inode_size > block_size {
            return Err(Error::Corrupt("the inode size"));
        }
        // The first eleven are the filesystem's own: the root folder's,
        // the journal's, and others.
        if self.first_inode() < 11 {
            return Err(Error::Corrupt("the first inode"));
        }
        // A group's bitmaps are a block each, a bit for each block (or
        // cluster) and inode.
        let bits = 8 * block_size;
        let per_group = if self.features().ro_compat & ro_compat::BIGALLOC != 0 {
            self.u32_at(0x24)
        } else {
            self.blocks_per_group()
        };
        if per_group == 0 || per_group > bits {
            return Err(Error::Corrupt("the blocks in a group"));
        }
        let inodes_per_block = block_size / inode_size;
        let inodes_per_group = self.inodes_per_group();
        if inodes_per_group < inodes_per_block || inodes_per_group > bits {
            return Err(Error::Corrupt("the inodes in a group"));
        }
        if u64::from(self.first_data_block()) >= self.blocks() {
            return Err(Error::Corrupt("the first data block"));
        }
        let groups = self.groups_u64();
        if groups > u64::from(u32::MAX)
            || groups * u64::from(inodes_per_group) != u64::from(self.inodes())
        {
            return Err(Error::Corrupt("the inode count"));
        }
        if self.features().incompat & incompat::BIT64 != 0 {
            let size = self.u16_at(0xfe);
            if !size.is_power_of_two() || !(64..=1024).contains(&size) {
                return Err(Error::Corrupt("the group descriptor size"));
            }
        }
        Ok(())
    }

    /// The bytes, as read.
    pub fn bytes(&self) -> &[u8; SIZE] {
        &self.raw
    }

    /// The features it uses.
    pub fn features(&self) -> Features {
        Features {
            compat: self.u32_at(0x5c),
            incompat: self.u32_at(0x60),
            ro_compat: self.u32_at(0x64),
        }
    }

    /// How big a block is, in bytes: 1,024 shifted by `s_log_block_size`.
    pub fn block_size(&self) -> u32 {
        1024 << self.u32_at(0x18)
    }

    /// How many blocks there are: `s_blocks_count_lo`, and with 64-bit
    /// block numbers `_hi`.
    pub fn blocks(&self) -> u64 {
        self.u64_split(0x04, 0x150)
    }

    /// How many blocks are kept for root, so a full disk can still be
    /// mended.
    pub fn reserved_blocks(&self) -> u64 {
        self.u64_split(0x08, 0x154)
    }

    /// How many blocks are free, as last written. Linux counts them again
    /// from the groups when it mounts, as this is written only now and
    /// then.
    pub fn free_blocks(&self) -> u64 {
        self.u64_split(0x0c, 0x158)
    }

    /// How many inodes there are.
    pub fn inodes(&self) -> u32 {
        self.u32_at(0x00)
    }

    /// How many inodes are free, as last written.
    pub fn free_inodes(&self) -> u32 {
        self.u32_at(0x10)
    }

    /// The first block after the superblock's: 1 with 1 KiB blocks, where
    /// block 0 is the boot block and the superblock block 1; else 0, the
    /// superblock inside block 0.
    pub fn first_data_block(&self) -> u32 {
        self.u32_at(0x14)
    }

    /// How many blocks a block group has.
    pub fn blocks_per_group(&self) -> u32 {
        self.u32_at(0x20)
    }

    /// How many inodes a block group has.
    pub fn inodes_per_group(&self) -> u32 {
        self.u32_at(0x28)
    }

    /// How many block groups there are: the blocks after the first data
    /// block, divided into groups, the last perhaps smaller.
    pub fn groups(&self) -> u32 {
        self.groups_u64() as u32
    }

    fn groups_u64(&self) -> u64 {
        (self.blocks() - u64::from(self.first_data_block()))
            .div_ceil(u64::from(self.blocks_per_group()))
    }

    /// How big an inode is, in bytes: 128 in revision 0, the first.
    pub fn inode_size(&self) -> u32 {
        if self.revision() == 0 {
            128
        } else {
            u32::from(self.u16_at(0x58))
        }
    }

    /// The first inode for files: those before are the filesystem's own.
    /// 11 in revision 0.
    pub fn first_inode(&self) -> u32 {
        if self.revision() == 0 {
            11
        } else {
            self.u32_at(0x54)
        }
    }

    /// The revision: 0, the first, with fixed inode sizes; 1, "dynamic",
    /// all since.
    fn revision(&self) -> u32 {
        self.u32_at(0x4c)
    }

    /// How big a block group's descriptor is: 32 bytes, or with 64-bit
    /// block numbers, as `s_desc_size` says, 64 usually.
    pub fn descriptor_size(&self) -> u32 {
        if self.features().incompat & incompat::BIT64 != 0 {
            u32::from(self.u16_at(0xfe))
        } else {
            32
        }
    }

    /// How many blocks a group's part of the inode table takes.
    pub fn inode_table_blocks(&self) -> u32 {
        let bytes = u64::from(self.inodes_per_group()) * u64::from(self.inode_size());
        bytes.div_ceil(u64::from(self.block_size())) as u32
    }

    /// Whether all metadata has checksums, CRC32C: `metadata_csum`.
    pub fn has_metadata_checksums(&self) -> bool {
        self.features().ro_compat & ro_compat::METADATA_CSUM != 0
    }

    /// Whether group descriptors have checksums: with `metadata_csum`, or
    /// before it, `uninit_bg` (`gdt_csum`). Groups' unused inodes are
    /// only counted, and may be left unread, with them.
    pub fn has_group_checksums(&self) -> bool {
        self.features().ro_compat & (ro_compat::METADATA_CSUM | ro_compat::GDT_CSUM) != 0
    }

    /// The seed for hashed directories' hashes: four words at 0xec, all
    /// zeros for none.
    pub fn hash_seed(&self) -> [u32; 4] {
        [0, 1, 2, 3].map(|word| self.u32_at(0xec + 4 * word))
    }

    /// The hash new hashed folders' names are sorted by,
    /// `s_def_hash_version`, at 0xfc: 0 legacy, 1 half MD4, 2 TEA.
    pub fn default_hash(&self) -> u8 {
        self.raw[0xfc]
    }

    /// Whether names' bytes are hashed unsigned, as on the ARM machine
    /// that made it, say: `s_flags`' bit 0x2; else signed, bit 0x1, as on
    /// x86, which Linux takes when neither is set.
    pub fn unsigned_hash(&self) -> bool {
        self.u32_at(0x160) & 0x2 != 0
    }

    /// The filesystem's UUID.
    pub fn uuid(&self) -> [u8; 16] {
        self.raw[0x68..0x78].try_into().unwrap()
    }

    /// Its name, its label: up to 16 bytes, ended by a zero if shorter.
    pub fn label(&self) -> &[u8] {
        let name = &self.raw[0x78..0x88];
        let end = name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(name.len());
        &name[..end]
    }

    /// Whether it was unmounted cleanly, without errors found: else Linux
    /// wants `fsck.ext4` to look at it.
    pub fn clean(&self) -> bool {
        self.u16_at(0x3a) & (STATE_CLEAN | STATE_ERRORS) == STATE_CLEAN
    }

    /// Whether the journal has changes not yet replayed: the filesystem
    /// wasn't unmounted, and what's read is as it was before them.
    pub fn needs_recovery(&self) -> bool {
        self.features().incompat & incompat::RECOVER != 0
    }

    /// The journal's inode, if there's a journal in the filesystem.
    pub fn journal_inode(&self) -> Option<u32> {
        (self.features().compat & compat::HAS_JOURNAL != 0).then(|| self.u32_at(0xe0))
    }

    /// Where each checksum of metadata starts: CRC32C of the UUID, or, if
    /// the UUID may change, the seed kept at 0x270, worked out the same
    /// way when the filesystem was made.
    pub fn checksum_seed(&self) -> u32 {
        if self.features().incompat & incompat::CSUM_SEED != 0 {
            self.u32_at(0x270)
        } else {
            crc32c(!0, &self.uuid())
        }
    }

    /// The features it has that rext4 doesn't write: none, if it can be
    /// written.
    pub fn unwritable(&self) -> Features {
        let features = self.features();
        Features {
            compat: features.compat & !WRITE_COMPAT,
            incompat: features.incompat & !WRITE_INCOMPAT,
            ro_compat: features.ro_compat & !WRITE_RO_COMPAT,
        }
    }

    /// How many times it's been mounted since `fsck.ext4` last checked
    /// it: `s_mnt_count`, at 0x34.
    pub fn mount_count(&self) -> u16 {
        self.u16_at(0x34)
    }

    /// When it was last mounted, in seconds since 1970: `s_mtime`, at
    /// 0x2c, and its high byte at 0x275.
    pub fn mounted(&self) -> u64 {
        self.time(0x2c, 0x275)
    }

    /// When its superblock was last written: `s_wtime`, at 0x30, and its
    /// high byte at 0x274.
    pub fn written(&self) -> u64 {
        self.time(0x30, 0x274)
    }

    /// Mounted to be written, at `now`, as Linux's `ext4_setup_super`
    /// marks it: without a journal, no longer clean until it's unmounted,
    /// so that if it never is, `fsck.ext4` looks at it; with one, needing
    /// recovery, so that its journal is replayed; a mount more; its time.
    /// Its state as it was, for the unmount.
    pub(crate) fn mount_to_write(&mut self, now: u64) -> u16 {
        let state = self.u16_at(0x3a);
        if self.journal_inode().is_some() {
            self.set_u32(0x60, self.features().incompat | incompat::RECOVER);
            // Orphans may be listed in the orphan file while it's open.
            if self.features().compat & compat::ORPHAN_FILE != 0 {
                self.set_u32(0x64, self.features().ro_compat | ro_compat::ORPHAN_PRESENT);
            }
        } else {
            self.set_u16(0x3a, state & !STATE_CLEAN);
        }
        // `s_max_mnt_count`, signed: -1 for never, 0 for not said.
        if self.u16_at(0x36) == 0 {
            self.set_u16(0x36, DEFAULT_MOST_MOUNTS);
        }
        self.set_u16(0x34, self.mount_count().wrapping_add(1));
        self.set_time(0x2c, 0x275, now);
        state
    }

    /// Its journal replayed: no longer needing recovery, its checksum
    /// worked out again.
    pub(crate) fn set_recovered(&mut self) {
        let incompat = self.features().incompat & !incompat::RECOVER;
        self.set_u32(0x60, incompat);
        if self.has_metadata_checksums() {
            let checksum = self.checksum();
            self.raw[0x3fc..].copy_from_slice(&checksum.to_le_bytes());
        }
    }

    /// Unmounted, as Linux's `ext4_put_super`: its state as it was when
    /// it was mounted, so clean if it was.
    pub(crate) fn unmount(&mut self, state: u16) {
        self.set_u16(0x3a, state);
        self.set_u32(0x60, self.features().incompat & !incompat::RECOVER);
        self.set_u32(0x64, self.features().ro_compat & !ro_compat::ORPHAN_PRESENT);
    }

    /// The first orphan in the list, `s_last_orphan`: 0 for none.
    pub fn last_orphan(&self) -> u32 {
        self.u32_at(0xe8)
    }

    /// The first orphan in the list changed.
    pub(crate) fn set_last_orphan(&mut self, number: u32) {
        self.set_u32(0xe8, number);
    }

    /// The orphan file's inode, `s_orphan_file_inum`.
    pub fn orphan_file_inode(&self) -> u32 {
        self.u32_at(0x280)
    }

    /// Ready to be written, at `now`, as Linux's `ext4_commit_super`: its
    /// time, and its checksum.
    pub(crate) fn seal(&mut self, now: u64) {
        self.set_time(0x30, 0x274, now);
        if self.has_metadata_checksums() {
            let checksum = self.checksum();
            self.raw[0x3fc..].copy_from_slice(&checksum.to_le_bytes());
        }
    }

    /// A time, as Linux keeps the superblock's: 32 bits at `low`, and 8
    /// more, the high ones, at `high`; unsigned, to 2446.
    fn time(&self, low: usize, high: usize) -> u64 {
        u64::from(self.raw[high]) << 32 | u64::from(self.u32_at(low))
    }

    fn set_time(&mut self, low: usize, high: usize, seconds: u64) {
        self.set_u32(low, seconds as u32);
        self.raw[high] = (seconds >> 32) as u8;
    }

    fn set_u16(&mut self, at: usize, value: u16) {
        self.raw[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn set_u32(&mut self, at: usize, value: u32) {
        self.raw[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// Group `group`'s first block.
    pub fn group_start(&self, group: u32) -> u64 {
        u64::from(self.first_data_block()) + u64::from(group) * u64::from(self.blocks_per_group())
    }

    /// How many blocks group `group` has: the last may have fewer.
    pub fn group_blocks(&self, group: u32) -> u32 {
        (self.blocks() - self.group_start(group)).min(u64::from(self.blocks_per_group())) as u32
    }

    /// Whether group `group` has a copy of the superblock, and so of the
    /// descriptors, as Linux's `ext4_bg_has_super`: group 0 always; with
    /// `sparse_super2`, the two groups it names, at 0x24c; with
    /// `sparse_super`, group 1 and the powers of 3, 5 and 7; else all.
    pub fn has_backup(&self, group: u32) -> bool {
        let compat = self.features().compat;
        if group == 0 {
            return true;
        }
        if compat & compat::SPARSE_SUPER2 != 0 {
            return group == self.u32_at(0x24c) || group == self.u32_at(0x250);
        }
        if group == 1 || self.features().ro_compat & ro_compat::SPARSE_SUPER == 0 {
            return true;
        }
        let power_of = |base: u32| {
            let mut n = base;
            while n < group {
                n = n.saturating_mul(base);
            }
            n == group
        };
        group % 2 == 1 && (power_of(3) || power_of(5) || power_of(7))
    }

    /// How many blocks the descriptors take: Linux's `s_gdb_count`.
    pub fn descriptor_blocks(&self) -> u32 {
        (self.groups() * self.descriptor_size()).div_ceil(self.block_size())
    }

    /// How many blocks after the descriptors are kept for them to grow,
    /// as the filesystem does: `s_reserved_gdt_blocks`, at 0xce.
    pub fn reserved_descriptor_blocks(&self) -> u32 {
        u32::from(self.u16_at(0xce))
    }

    /// How many blocks at a group's start are the filesystem's own, as
    /// Linux's `ext4_num_base_meta_blocks`, without `meta_bg`, which
    /// rext4 doesn't write: a copy of the superblock and the descriptors,
    /// and those kept for them to grow, if it has a copy.
    pub fn group_base_blocks(&self, group: u32) -> u32 {
        if self.has_backup(group) {
            1 + self.descriptor_blocks() + self.reserved_descriptor_blocks()
        } else {
            0
        }
    }

    /// How long new inodes' fields after the first 128 bytes should be:
    /// `s_want_extra_isize`, at 0x15e.
    pub fn wanted_extra_size(&self) -> u16 {
        self.u16_at(0x15e)
    }

    pub(crate) fn set_free_blocks(&mut self, count: u64) {
        self.set_u32(0x0c, count as u32);
        if self.features().incompat & incompat::BIT64 != 0 {
            self.set_u32(0x158, (count >> 32) as u32);
        }
    }

    pub(crate) fn set_free_inodes(&mut self, count: u32) {
        self.set_u32(0x10, count);
    }

    /// The superblock's own checksum, as it should be: CRC32C of all
    /// before the checksum, at 0x3fc.
    fn checksum(&self) -> u32 {
        crc32c(!0, &self.raw[..0x3fc])
    }

    fn u16_at(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.raw[at], self.raw[at + 1]])
    }

    fn u32_at(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.raw[at..at + 4].try_into().unwrap())
    }

    /// A count whose low 32 bits are at `low`, and with 64-bit block
    /// numbers its high 32 at `high`.
    fn u64_split(&self, low: usize, high: usize) -> u64 {
        let high = if self.features().incompat & incompat::BIT64 != 0 {
            u64::from(self.u32_at(high))
        } else {
            0
        };
        high << 32 | u64::from(self.u32_at(low))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::vec::Vec;

    use super::*;
    use crate::PastEnd;

    /// A test image's superblock's bytes.
    fn image_superblock(name: &str) -> [u8; SIZE] {
        let path = std::format!("{}/tests/images/{name}.img.gz", env!("CARGO_MANIFEST_DIR"));
        let mut image = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).unwrap())
            .read_to_end(&mut image)
            .unwrap();
        image[1024..2048].try_into().unwrap()
    }

    /// Its checksum put right again, after a change.
    fn sign(raw: &mut [u8; SIZE]) {
        let checksum = crc32c(!0, &raw[..0x3fc]);
        raw[0x3fc..].copy_from_slice(&checksum.to_le_bytes());
    }

    fn check(raw: [u8; SIZE]) -> Result<Superblock, Error<PastEnd>> {
        Superblock::from_bytes(raw)
    }

    #[test]
    fn as_made() {
        assert!(check(image_superblock("4k")).is_ok());
    }

    #[test]
    fn not_ext4() {
        let mut raw = image_superblock("4k");
        raw[0x38] = 0;
        assert!(matches!(check(raw), Err(Error::NotExt4)));
    }

    #[test]
    fn changed_without_its_checksum() {
        let mut raw = image_superblock("4k");
        raw[0x78] = b'R';
        assert!(matches!(check(raw), Err(Error::Checksum("the superblock"))));
        sign(&mut raw);
        assert_eq!(check(raw).unwrap().label(), b"Rext4");
    }

    #[test]
    fn a_feature_it_cant_read() {
        let mut raw = image_superblock("4k");
        raw[0x60] |= incompat::COMPRESSION as u8;
        raw[0x62] |= 0x40; // incompat's bit 22, which has no name yet.
        sign(&mut raw);
        let Err(Error::Unsupported(features)) = check(raw) else {
            panic!("compression read");
        };
        assert_eq!(std::format!("{features}"), "compression FEATURE_I22");
    }

    #[test]
    fn inodes_that_dont_add_up() {
        let mut raw = image_superblock("4k");
        raw[0x00] += 1;
        sign(&mut raw);
        assert!(matches!(check(raw), Err(Error::Corrupt("the inode count"))));
    }

    #[test]
    fn blocks_too_big() {
        let mut raw = image_superblock("4k");
        raw[0x18] = 7;
        sign(&mut raw);
        assert!(matches!(check(raw), Err(Error::Corrupt("the block size"))));
    }
}
