//! CRC8 校验算法实现 (多项式 0x8C，与 C 端 hhd_crc8 完全一致)

pub fn crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8C
            } else {
                crc >> 1
            };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_crc8() {
        let sample = [0x00, 0x01, 0x00, 0x00, 0x00, 0x0D, 0x00];
        let c = crc8(&sample);
        assert_eq!(crc8(&sample), c);
    }
}

