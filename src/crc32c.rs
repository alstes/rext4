//! CRC32C (Castagnoli's polynomial), which ext4's checksums use, in
//! Linux's form: `crc32c(crc, data)` neither inverts the start nor the
//! end, so a checksum can go on from another (ext4 starts each inode's
//! from the filesystem's seed). The usual CRC32C of some bytes is
//! `!crc32c(!0, bytes)`.

/// The polynomial, its bits reversed, as the bytes are taken lowest bit
/// first.
const POLYNOMIAL: u32 = 0x82f6_3b78;

/// Each byte's effect on the CRC, worked out when compiling; and, for
/// slicing by 8, as Linux's generic `crc32c` does, table `n`'s each
/// byte's effect `n` bytes further on. A `static`, so it's never copied,
/// as a `const` array indexed in an unoptimized build is, whole, at each
/// byte.
static TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0; 256]; 8];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ POLYNOMIAL
            } else {
                crc >> 1
            };
            bit += 1;
        }
        tables[0][byte] = crc;
        byte += 1;
    }
    let mut table = 1;
    while table < 8 {
        let mut byte = 0;
        while byte < 256 {
            let before = tables[table - 1][byte];
            tables[table][byte] = (before >> 8) ^ tables[0][(before & 0xff) as usize];
            byte += 1;
        }
        table += 1;
    }
    tables
};

/// `crc` carried on over `data`: 8 bytes at a time, each through its own
/// table, then the rest one at a time.
pub(crate) fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    let t = &TABLES;
    let (chunks, rest) = data.as_chunks::<8>();
    for chunk in chunks {
        let low = crc ^ u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        crc = t[7][(low & 0xff) as usize]
            ^ t[6][((low >> 8) & 0xff) as usize]
            ^ t[5][((low >> 16) & 0xff) as usize]
            ^ t[4][(low >> 24) as usize]
            ^ t[3][usize::from(chunk[4])]
            ^ t[2][usize::from(chunk[5])]
            ^ t[1][usize::from(chunk[6])]
            ^ t[0][usize::from(chunk[7])];
    }
    for &byte in rest {
        crc = t[0][((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::crc32c;

    /// The check value every CRC32C gives for "123456789".
    #[test]
    fn check_value() {
        assert_eq!(!crc32c(!0, b"123456789"), 0xe306_9283);
    }

    /// 8 bytes at a time, the same as one at a time, for every length
    /// and start.
    #[test]
    fn sliced() {
        let bytes: alloc::vec::Vec<u8> = (0..300_u32).map(|n| (n * 37 + 11) as u8).collect();
        for start in 0..9 {
            for end in start..bytes.len() {
                let mut one = 0x1234_5678_u32;
                for &byte in &bytes[start..end] {
                    one = super::TABLES[0][((one ^ u32::from(byte)) & 0xff) as usize] ^ (one >> 8);
                }
                assert_eq!(crc32c(0x1234_5678, &bytes[start..end]), one);
            }
        }
    }

    /// Carried on, it's the same as in one go.
    #[test]
    fn carried_on() {
        assert_eq!(
            crc32c(crc32c(!0, b"1234"), b"56789"),
            crc32c(!0, b"123456789")
        );
    }
}
