//! Directory hashes: where a name goes in a hashed directory (htree).
//! Three algorithms, each in two forms: the name's bytes taken as signed
//! or unsigned, as C's `char` was on the machine that made the filesystem
//! (x86's is signed, ARM's unsigned); the superblock's flags say which.
//! As Linux's `fs/ext4/hash.c`, `__ext4fs_dirhash`.

/// The algorithms, as a directory's index names them, 0 to 2, and their
/// unsigned forms, 3 to 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    /// ext3's first, `dx_hack_hash`: no seed.
    Legacy,
    /// Half of MD4's rounds, with the filesystem's seed: mkfs.ext4's
    /// default.
    HalfMd4,
    /// The Tiny Encryption Algorithm, with the seed.
    Tea,
}

/// MD4's start, the seed when the filesystem has none.
const DEFAULT_SEED: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];

/// The hash of `name`, and its minor hash, which no lookup uses: as
/// Linux's `__ext4fs_dirhash`. `seed` is the superblock's `s_hash_seed`,
/// all zeros for none; `unsigned` whether bytes are unsigned.
pub fn hash(algorithm: Algorithm, unsigned: bool, seed: [u32; 4], name: &[u8]) -> (u32, u32) {
    let mut buffer = if seed == [0; 4] { DEFAULT_SEED } else { seed };
    let (hash, minor) = match algorithm {
        Algorithm::Legacy => (legacy(name, unsigned), 0),
        Algorithm::HalfMd4 => {
            // 32 bytes a round.
            for start in (0..name.len()).step_by(32) {
                half_md4(&mut buffer, &words::<8>(&name[start..], unsigned));
            }
            (buffer[1], buffer[2])
        }
        Algorithm::Tea => {
            // 16 bytes a round.
            for start in (0..name.len()).step_by(16) {
                tea(&mut buffer, &words::<4>(&name[start..], unsigned));
            }
            (buffer[0], buffer[1])
        }
    };
    // The low bit marks, in an index, a hash continued from the block
    // before; 0x7fffffff << 1 means the end, when 32-bit hashes are
    // telldir's positions, so it isn't one.
    let hash = hash & !1;
    let hash = if hash == 0x7fff_ffff << 1 {
        0x7fff_fffe << 1
    } else {
        hash
    };
    (hash, minor)
}

/// A byte, as C's `char` would have it, signed or not, widened to 32 bits.
fn byte(value: u8, unsigned: bool) -> u32 {
    if unsigned {
        u32::from(value)
    } else {
        value as i8 as i32 as u32
    }
}

/// ext3's legacy hash, as Linux's `dx_hack_hash`.
fn legacy(name: &[u8], unsigned: bool) -> u32 {
    let (mut hash0, mut hash1): (u32, u32) = (0x12a3_fe2d, 0x37ab_e8f9);
    for &value in name {
        let mut hash = hash1.wrapping_add(hash0 ^ byte(value, unsigned).wrapping_mul(7_152_373));
        if hash & 0x8000_0000 != 0 {
            hash = hash.wrapping_sub(0x7fff_ffff);
        }
        hash1 = hash0;
        hash0 = hash;
    }
    hash0 << 1
}

/// What's left of the name, `rest`, its first `4 * N` bytes as `N`
/// words, as Linux's `str2hashbuf`: each word four bytes, the first
/// highest, shifted in over the padding; the padding, what's left's length
/// in each byte, where the name's run out.
fn words<const N: usize>(rest: &[u8], unsigned: bool) -> [u32; N] {
    let length = rest.len() as u32;
    let mut pad = length | length << 8;
    pad |= pad << 16;
    let mut words = [pad; N];
    let mut value = pad;
    let mut word = 0;
    for (index, &next) in rest.iter().take(4 * N).enumerate() {
        value = byte(next, unsigned).wrapping_add(value << 8);
        if index % 4 == 3 {
            words[word] = value;
            word += 1;
            value = pad;
        }
    }
    if word < N {
        words[word] = value;
    }
    words
}

/// Half of MD4's transform, three rounds of eight, as Linux's
/// `half_md4_transform`.
fn half_md4(buffer: &mut [u32; 4], input: &[u32; 8]) {
    const K2: u32 = 0x5a82_7999;
    const K3: u32 = 0x6ed9_eba1;
    let f = |x: u32, y: u32, z: u32| z ^ (x & (y ^ z));
    let g = |x: u32, y: u32, z: u32| (x & y).wrapping_add((x ^ y) & z);
    let h = |x: u32, y: u32, z: u32| x ^ y ^ z;
    let [mut a, mut b, mut c, mut d] = *buffer;
    // a += f(b, c, d) + x, rotated left by s.
    macro_rules! round {
        ($f:expr, $a:ident, $b:ident, $c:ident, $d:ident, $x:expr, $s:expr) => {
            $a = $a
                .wrapping_add($f($b, $c, $d))
                .wrapping_add($x)
                .rotate_left($s);
        };
    }
    round!(f, a, b, c, d, input[0], 3);
    round!(f, d, a, b, c, input[1], 7);
    round!(f, c, d, a, b, input[2], 11);
    round!(f, b, c, d, a, input[3], 19);
    round!(f, a, b, c, d, input[4], 3);
    round!(f, d, a, b, c, input[5], 7);
    round!(f, c, d, a, b, input[6], 11);
    round!(f, b, c, d, a, input[7], 19);

    round!(g, a, b, c, d, input[1].wrapping_add(K2), 3);
    round!(g, d, a, b, c, input[3].wrapping_add(K2), 5);
    round!(g, c, d, a, b, input[5].wrapping_add(K2), 9);
    round!(g, b, c, d, a, input[7].wrapping_add(K2), 13);
    round!(g, a, b, c, d, input[0].wrapping_add(K2), 3);
    round!(g, d, a, b, c, input[2].wrapping_add(K2), 5);
    round!(g, c, d, a, b, input[4].wrapping_add(K2), 9);
    round!(g, b, c, d, a, input[6].wrapping_add(K2), 13);

    round!(h, a, b, c, d, input[3].wrapping_add(K3), 3);
    round!(h, d, a, b, c, input[7].wrapping_add(K3), 9);
    round!(h, c, d, a, b, input[2].wrapping_add(K3), 11);
    round!(h, b, c, d, a, input[6].wrapping_add(K3), 15);
    round!(h, a, b, c, d, input[1].wrapping_add(K3), 3);
    round!(h, d, a, b, c, input[5].wrapping_add(K3), 9);
    round!(h, c, d, a, b, input[0].wrapping_add(K3), 11);
    round!(h, b, c, d, a, input[4].wrapping_add(K3), 15);

    buffer[0] = buffer[0].wrapping_add(a);
    buffer[1] = buffer[1].wrapping_add(b);
    buffer[2] = buffer[2].wrapping_add(c);
    buffer[3] = buffer[3].wrapping_add(d);
}

/// TEA's transform, sixteen rounds, as Linux's `TEA_transform`.
fn tea(buffer: &mut [u32; 4], input: &[u32; 4]) {
    const DELTA: u32 = 0x9e37_79b9;
    let (mut sum, mut b0, mut b1) = (0u32, buffer[0], buffer[1]);
    let [a, b, c, d] = *input;
    for _ in 0..16 {
        sum = sum.wrapping_add(DELTA);
        b0 = b0.wrapping_add(
            (b1 << 4).wrapping_add(a) ^ b1.wrapping_add(sum) ^ (b1 >> 5).wrapping_add(b),
        );
        b1 = b1.wrapping_add(
            (b0 << 4).wrapping_add(c) ^ b0.wrapping_add(sum) ^ (b0 >> 5).wrapping_add(d),
        );
    }
    buffer[0] = buffer[0].wrapping_add(b0);
    buffer[1] = buffer[1].wrapping_add(b1);
}
