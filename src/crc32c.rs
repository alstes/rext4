//! CRC32C (Castagnoli's polynomial), which ext4's checksums use, in
//! Linux's form: `crc32c(crc, data)` neither inverts the start nor the
//! end, so a checksum can go on from another (ext4 starts each inode's
//! from the filesystem's seed). The usual CRC32C of some bytes is
//! `!crc32c(!0, bytes)`.

/// The polynomial, its bits reversed, as the bytes are taken lowest bit
/// first.
const POLYNOMIAL: u32 = 0x82f6_3b78;

/// Each byte's effect on the CRC, worked out when compiling.
const TABLE: [u32; 256] = {
    let mut table = [0; 256];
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
        table[byte] = crc;
        byte += 1;
    }
    table
};

/// `crc` carried on over `data`.
pub(crate) fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc = TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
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

    /// Carried on, it's the same as in one go.
    #[test]
    fn carried_on() {
        assert_eq!(
            crc32c(crc32c(!0, b"1234"), b"56789"),
            crc32c(!0, b"123456789")
        );
    }
}
