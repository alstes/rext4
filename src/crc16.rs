//! CRC16 (the ANSI polynomial, 0x8005), which group descriptors' checksums
//! used before `metadata_csum` (`uninit_bg`, or `gdt_csum`), in Linux's
//! form (`lib/crc16.c`): neither the start nor the end inverted.

/// The polynomial, its bits reversed, as the bytes are taken lowest bit
/// first.
const POLYNOMIAL: u16 = 0xa001;

/// Each byte's effect on the CRC, worked out when compiling: a `static`,
/// so it's never copied, as a `const` array indexed in an unoptimized
/// build is, whole, at each byte.
static TABLE: [u16; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u16;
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
pub(crate) fn crc16(mut crc: u16, data: &[u8]) -> u16 {
    for &byte in data {
        crc = TABLE[((crc ^ u16::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::crc16;

    /// The check value of this CRC16 started from all ones (CRC-16/MODBUS)
    /// for "123456789".
    #[test]
    fn check_value() {
        assert_eq!(crc16(!0, b"123456789"), 0x4b37);
    }
}
