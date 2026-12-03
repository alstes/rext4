//! A filesystem's features, as its superblock lists them, in three sets.
//! What Linux does with a feature it doesn't know depends on the set it's
//! in: one in `compat` it ignores; one in `ro_compat`, it reads the
//! filesystem but doesn't write it; one in `incompat`, it leaves the
//! filesystem alone. Names as e2fsprogs gives them (`lib/e2p/feature.c`),
//! so they read as `dumpe2fs` prints them.

use core::fmt;

/// Features any ext4 code can ignore, if it doesn't know them.
pub mod compat {
    /// Directories' blocks allocated ahead.
    pub const DIR_PREALLOC: u32 = 0x1;
    /// AFS server inodes.
    pub const IMAGIC_INODES: u32 = 0x2;
    /// A journal, ext3's and ext4's.
    pub const HAS_JOURNAL: u32 = 0x4;
    /// Extended attributes.
    pub const EXT_ATTR: u32 = 0x8;
    /// Blocks kept for the group descriptors of a filesystem grown later.
    pub const RESIZE_INODE: u32 = 0x10;
    /// Hashed directories (htree).
    pub const DIR_INDEX: u32 = 0x20;
    /// Block groups left uninitialised (an old flag).
    pub const LAZY_BG: u32 = 0x40;
    /// Snapshots' bitmaps (never merged).
    pub const EXCLUDE_BITMAP: u32 = 0x100;
    /// Backup superblocks in two groups only.
    pub const SPARSE_SUPER2: u32 = 0x200;
    /// Fast commits, beside the journal.
    pub const FAST_COMMIT: u32 = 0x400;
    /// Inode numbers that never change, as encryption wants.
    pub const STABLE_INODES: u32 = 0x800;
    /// Orphans kept in a file, not a list.
    pub const ORPHAN_FILE: u32 = 0x1000;
}

/// Features that can be read without knowing them, but not written.
pub mod ro_compat {
    /// Backup superblocks only in groups 0, 1, and powers of 3, 5 and 7.
    pub const SPARSE_SUPER: u32 = 0x1;
    /// Files of 2 GiB and more.
    pub const LARGE_FILE: u32 = 0x2;
    /// Files' sizes in blocks may be in filesystem blocks, not 512 bytes.
    pub const HUGE_FILE: u32 = 0x8;
    /// Group descriptors' checksums, before `METADATA_CSUM`.
    pub const GDT_CSUM: u32 = 0x10;
    /// Directories with more than 65,000 entries.
    pub const DIR_NLINK: u32 = 0x20;
    /// Inodes bigger than 128 bytes, with more fields.
    pub const EXTRA_ISIZE: u32 = 0x40;
    /// A snapshot (never merged).
    pub const HAS_SNAPSHOT: u32 = 0x80;
    /// Quotas, in hidden inodes.
    pub const QUOTA: u32 = 0x100;
    /// Blocks allocated in clusters of several.
    pub const BIGALLOC: u32 = 0x200;
    /// Checksums on all metadata, CRC32C.
    pub const METADATA_CSUM: u32 = 0x400;
    /// Replicas (never merged).
    pub const REPLICA: u32 = 0x800;
    /// Never to be written.
    pub const READONLY: u32 = 0x1000;
    /// Project quotas.
    pub const PROJECT: u32 = 0x2000;
    /// Blocks shared between files.
    pub const SHARED_BLOCKS: u32 = 0x4000;
    /// Files checked against a Merkle tree (fs-verity).
    pub const VERITY: u32 = 0x8000;
    /// The orphan file holds orphans.
    pub const ORPHAN_PRESENT: u32 = 0x10000;
}

/// Features without which the filesystem can't be read right.
pub mod incompat {
    /// Compression (never finished).
    pub const COMPRESSION: u32 = 0x1;
    /// Directory entries say what kind of file each is.
    pub const FILETYPE: u32 = 0x2;
    /// The journal has changes still to be replayed.
    pub const RECOVER: u32 = 0x4;
    /// This is a journal, for another filesystem.
    pub const JOURNAL_DEV: u32 = 0x8;
    /// Group descriptors spread out, in meta block groups.
    pub const META_BG: u32 = 0x10;
    /// Files' blocks found through extents.
    pub const EXTENTS: u32 = 0x40;
    /// Block numbers of 64 bits.
    pub const BIT64: u32 = 0x80;
    /// Multiple mount protection.
    pub const MMP: u32 = 0x100;
    /// Block groups' bitmaps and inode tables together, in flexible
    /// groups.
    pub const FLEX_BG: u32 = 0x200;
    /// Extended attributes' values in inodes of their own.
    pub const EA_INODE: u32 = 0x400;
    /// Directory entries with more data (Lustre's).
    pub const DIRDATA: u32 = 0x1000;
    /// The checksums' seed kept in the superblock, so the UUID can change.
    pub const CSUM_SEED: u32 = 0x2000;
    /// Directories bigger than 2 GiB, or with three levels of hashing.
    pub const LARGEDIR: u32 = 0x4000;
    /// Small files' data in the inode.
    pub const INLINE_DATA: u32 = 0x8000;
    /// Encrypted files.
    pub const ENCRYPT: u32 = 0x10000;
    /// Names compared without case, in directories marked so.
    pub const CASEFOLD: u32 = 0x20000;
}

/// The three sets of features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Features {
    /// Those that can be ignored.
    pub compat: u32,
    /// Those without which the filesystem can't be read.
    pub incompat: u32,
    /// Those that can be read without knowing them, not written.
    pub ro_compat: u32,
}

/// e2fsprogs' names for the three sets' bits, by bit number.
const COMPAT_NAMES: [(u32, &str); 12] = [
    (compat::DIR_PREALLOC, "dir_prealloc"),
    (compat::IMAGIC_INODES, "imagic_inodes"),
    (compat::HAS_JOURNAL, "has_journal"),
    (compat::EXT_ATTR, "ext_attr"),
    (compat::RESIZE_INODE, "resize_inode"),
    (compat::DIR_INDEX, "dir_index"),
    (compat::LAZY_BG, "lazy_bg"),
    (compat::EXCLUDE_BITMAP, "snapshot_bitmap"),
    (compat::SPARSE_SUPER2, "sparse_super2"),
    (compat::FAST_COMMIT, "fast_commit"),
    (compat::STABLE_INODES, "stable_inodes"),
    (compat::ORPHAN_FILE, "orphan_file"),
];
const INCOMPAT_NAMES: [(u32, &str); 16] = [
    (incompat::COMPRESSION, "compression"),
    (incompat::FILETYPE, "filetype"),
    (incompat::RECOVER, "needs_recovery"),
    (incompat::JOURNAL_DEV, "journal_dev"),
    (incompat::META_BG, "meta_bg"),
    (incompat::EXTENTS, "extent"),
    (incompat::BIT64, "64bit"),
    (incompat::MMP, "mmp"),
    (incompat::FLEX_BG, "flex_bg"),
    (incompat::EA_INODE, "ea_inode"),
    (incompat::DIRDATA, "dirdata"),
    (incompat::CSUM_SEED, "metadata_csum_seed"),
    (incompat::LARGEDIR, "large_dir"),
    (incompat::INLINE_DATA, "inline_data"),
    (incompat::ENCRYPT, "encrypt"),
    (incompat::CASEFOLD, "casefold"),
];
const RO_COMPAT_NAMES: [(u32, &str); 15] = [
    (ro_compat::SPARSE_SUPER, "sparse_super"),
    (ro_compat::LARGE_FILE, "large_file"),
    (ro_compat::HUGE_FILE, "huge_file"),
    (ro_compat::GDT_CSUM, "uninit_bg"),
    (ro_compat::DIR_NLINK, "dir_nlink"),
    (ro_compat::EXTRA_ISIZE, "extra_isize"),
    (ro_compat::QUOTA, "quota"),
    (ro_compat::BIGALLOC, "bigalloc"),
    (ro_compat::METADATA_CSUM, "metadata_csum"),
    (ro_compat::REPLICA, "replica"),
    (ro_compat::READONLY, "read-only"),
    (ro_compat::PROJECT, "project"),
    (ro_compat::SHARED_BLOCKS, "shared_blocks"),
    (ro_compat::VERITY, "verity"),
    (ro_compat::ORPHAN_PRESENT, "orphan_present"),
];

impl Features {
    /// Whether nothing's set.
    pub fn is_empty(&self) -> bool {
        self.compat == 0 && self.incompat == 0 && self.ro_compat == 0
    }
}

/// The features' names, as `dumpe2fs` lists them: `compat`'s, then
/// `incompat`'s, then `ro_compat`'s, each by bit, separated by spaces; a
/// bit without a name as e2fsprogs writes it, `FEATURE_I11` for
/// `incompat`'s bit 11.
impl fmt::Display for Features {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut first = true;
        for (set, letter, names) in [
            (self.compat, 'C', &COMPAT_NAMES[..]),
            (self.incompat, 'I', &INCOMPAT_NAMES[..]),
            (self.ro_compat, 'R', &RO_COMPAT_NAMES[..]),
        ] {
            for bit in 0..32 {
                let mask = 1 << bit;
                if set & mask == 0 {
                    continue;
                }
                if !first {
                    f.write_str(" ")?;
                }
                first = false;
                match names.iter().find(|(named, _)| *named == mask) {
                    Some((_, name)) => f.write_str(name)?,
                    None => write!(f, "FEATURE_{letter}{bit}")?,
                }
            }
        }
        Ok(())
    }
}
