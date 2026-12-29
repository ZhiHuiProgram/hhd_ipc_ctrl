//! 文件传输协议头定义与 CRC32 实现 (对齐 630 端 FileHeader 结构)

use super::constants::{FILE_HEADER_SIZE, FILE_TRANSFER_MAGIC};

/// 文件传输头结构体 (大小严格为 232 字节，对齐 C 端结构)
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FileHeader {
    pub magic: u32,          // 0x55AA55AA
    pub axis: u16,           // 坐标轴位置
    pub file_status: u16,    // 0: 请求, 1: 确认/成功
    pub sn: u64,             // 流水号
    pub src_sn: u64,         // 源流水号
    pub file_size: u64,      // 文件字节数
    pub crc32: u32,          // CRC32 校验码
    pub result_class: u16,   // 识别类别
    pub result: [u8; 64],    // 识别结果 (例如车牌号字符串)
    pub filename: [u8; 128], // 文件名 (例如 01_2026-11-02T15-20-00.jpeg)
    pub _pad: [u8; 2],       // 结构体尾部对齐填充
}

impl Default for FileHeader {
    fn default() -> Self {
        Self {
            magic: FILE_TRANSFER_MAGIC,
            axis: 0,
            file_status: 0,
            sn: 0,
            src_sn: 0,
            file_size: 0,
            crc32: 0,
            result_class: 0,
            result: [0; 64],
            filename: [0; 128],
            _pad: [0; 2],
        }
    }
}

impl FileHeader {
    /// 从 232 字节数组反序列化
    pub fn from_bytes(bytes: &[u8; FILE_HEADER_SIZE]) -> Self {
        let magic = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let axis = u16::from_le_bytes(bytes[4..6].try_into().unwrap());
        let file_status = u16::from_le_bytes(bytes[6..8].try_into().unwrap());
        let sn = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
        let src_sn = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
        let file_size = u64::from_le_bytes(bytes[24..32].try_into().unwrap());
        let crc32 = u32::from_le_bytes(bytes[32..36].try_into().unwrap());
        let result_class = u16::from_le_bytes(bytes[36..38].try_into().unwrap());

        let mut result = [0u8; 64];
        result.copy_from_slice(&bytes[38..102]);

        let mut filename = [0u8; 128];
        filename.copy_from_slice(&bytes[102..230]);

        let mut pad = [0u8; 2];
        pad.copy_from_slice(&bytes[230..232]);

        Self {
            magic,
            axis,
            file_status,
            sn,
            src_sn,
            file_size,
            crc32,
            result_class,
            result,
            filename,
            _pad: pad,
        }
    }

    /// 序列化为 232 字节数组
    pub fn to_bytes(&self) -> [u8; FILE_HEADER_SIZE] {
        let mut buf = [0u8; FILE_HEADER_SIZE];
        buf[0..4].copy_from_slice(&self.magic.to_le_bytes());
        buf[4..6].copy_from_slice(&self.axis.to_le_bytes());
        buf[6..8].copy_from_slice(&self.file_status.to_le_bytes());
        buf[8..16].copy_from_slice(&self.sn.to_le_bytes());
        buf[16..24].copy_from_slice(&self.src_sn.to_le_bytes());
        buf[24..32].copy_from_slice(&self.file_size.to_le_bytes());
        buf[32..36].copy_from_slice(&self.crc32.to_le_bytes());
        buf[36..38].copy_from_slice(&self.result_class.to_le_bytes());
        buf[38..102].copy_from_slice(&self.result);
        buf[102..230].copy_from_slice(&self.filename);
        buf[230..232].copy_from_slice(&self._pad);
        buf
    }

    /// 获取识别结果字符串 (去空字符)
    pub fn get_result_str(&self) -> String {
        let end = self.result.iter().position(|&c| c == 0).unwrap_or(self.result.len());
        String::from_utf8_lossy(&self.result[..end]).trim().to_string()
    }

    /// 获取文件名字符串 (去空字符)
    pub fn get_filename_str(&self) -> String {
        let end = self.filename.iter().position(|&c| c == 0).unwrap_or(self.filename.len());
        String::from_utf8_lossy(&self.filename[..end]).trim().to_string()
    }
}

/// 计算 IEEE 802.3 CRC32 校验码 (与 C 语言 zlib crc32 完全一致)
pub fn calculate_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_header_size() {
        assert_eq!(std::mem::size_of::<FileHeader>(), FILE_HEADER_SIZE);
        assert_eq!(FILE_HEADER_SIZE, 232);
    }

    #[test]
    fn test_file_header_serde() {
        let mut h = FileHeader::default();
        h.magic = FILE_TRANSFER_MAGIC;
        h.file_size = 12345;
        h.file_status = 1;
        h.crc32 = 0x12345678;
        let test_name = b"01_test.jpg";
        h.filename[..test_name.len()].copy_from_slice(test_name);
        let test_res = "粤B12345".as_bytes();
        h.result[..test_res.len()].copy_from_slice(test_res);

        let bytes = h.to_bytes();
        let h2 = FileHeader::from_bytes(&bytes);

        assert_eq!(h.magic, h2.magic);
        assert_eq!(h.file_size, h2.file_size);
        assert_eq!(h.crc32, h2.crc32);
        assert_eq!(h2.get_filename_str(), "01_test.jpg");
        assert_eq!(h2.get_result_str(), "粤B12345");
    }

    #[test]
    fn test_crc32() {
        // "123456789" 的标准 CRC32 值为 0xCBF43926
        let data = b"123456789";
        assert_eq!(calculate_crc32(data), 0xCBF43926);
    }
}
