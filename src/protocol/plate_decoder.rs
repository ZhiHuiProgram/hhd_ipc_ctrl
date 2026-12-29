//! 车牌与集装箱字符识别索引解码器
//!
//! 设备端（Fullhan w630 NPU）在执行车牌识别（LPR）或集装箱检测后，
//! 会将字符分类索引以空格分隔的字符串形式存入 `FileHeader.result`，
//! 本模块负责将该索引列表精确转换为人类可读的文字（如 "粤A12345"）。

/// 车牌字符标签（共 68 类，精确对应 w630 npu/src/lpr_parser.c 的 nna_label）
pub const LPR_LABELS: &[&str] = &[
    // 0..30: 31个省份行政简称
    "京", "沪", "津", "渝", "冀", "晋", "蒙", "辽", "吉", "黑", // 0-9
    "苏", "浙", "皖", "闽", "赣", "鲁", "豫", "鄂", "湘", "粤", // 10-19
    "桂", "琼", "川", "贵", "云", "藏", "陕", "甘", "青", "宁", // 20-29
    "新",                                                       // 30
    // 31..40: 10个阿拉伯数字
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9",         // 31-40
    // 41..66: 26个英文字母与特殊字符
    "A", "B", "C", "D", "E", "F", "G", "H", "J", "K",         // 41-50
    "L", "M", "N", "P", "Q", "R", "S", "T", "U", "V",         // 51-60
    "W", "X", "Y", "Z", "1", "0",                             // 61-66
    // 67: 分隔符
    "-",                                                       // 67
];

/// 集装箱箱号映射字符集（共 35 类，对应 w630 npu/src/npu.c 的 container_numbers）
pub const CONTAINER_CHARACTERS: &[char] = &[
    'M', 'R', 'K', 'U', '5', '2', '4', '6', '8', '0', // 0-9
    'F', 'C', 'I', '1', 'H', 'L', 'B', '7', 'S', '3', // 10-19
    '9', 'A', 'N', 'T', 'W', 'O', 'D', 'E', 'G', 'Z', // 20-29
    'X', 'J', 'V', 'Y', 'P',                           // 30-34
];

/// 解码后的车牌/字符结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPlate {
    /// 最终人类可读的文字（如 "粤A12345"）
    pub text: String,
    /// 原始字符串（如 "19 41 32 33 34 35 36"）
    pub raw: String,
    /// 解析出的整型类别索引
    pub indices: Vec<usize>,
    /// 是否由索引数组成功翻译而来
    pub is_translated_from_indices: bool,
    /// 备用集装箱号翻译（若所有索引均在集装箱字符表范围内）
    pub container_text: Option<String>,
}

impl DecodedPlate {
    /// 格式化用于 UI 显示的标题
    pub fn display_summary(&self) -> String {
        if self.text.is_empty() {
            "📷 手动抓拍图片 (无算法识别字符)".to_string()
        } else if self.is_translated_from_indices {
            self.text.clone()
        } else {
            self.raw.clone()
        }
    }
}

/// 解析并翻译识别结果字符串
///
/// 兼容以下情况：
/// 1. 空格或逗号分隔的纯数字类别索引，例如 `"19 41 32 33 34 35 36"` -> `"粤A12345"`
/// 2. 已经是文字形式的车牌字符串，例如 `"粤B12345"` -> 直接保留
/// 3. 空白或无效数据 -> 友好默认提示
pub fn decode_plate_result(raw_result: &str) -> DecodedPlate {
    let trimmed = raw_result.trim();
    if trimmed.is_empty() {
        return DecodedPlate {
            text: String::new(),
            raw: String::new(),
            indices: Vec::new(),
            is_translated_from_indices: false,
            container_text: None,
        };
    }

    // 尝试将所有 token 解析为非负整数
    let tokens: Vec<&str> = trimmed
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .collect();

    // 智能识别：如果是抓拍生成的全0或含越界负数栈垃圾，直接标记为空结果（在UI上友好展示为手动抓拍）
    let is_dummy_capture = !tokens.is_empty() && tokens.iter().all(|t| {
        t.starts_with('-') || *t == "0"
    });
    if is_dummy_capture {
        return DecodedPlate {
            text: String::new(),
            raw: trimmed.to_string(),
            indices: Vec::new(),
            is_translated_from_indices: false,
            container_text: None,
        };
    }

    let mut indices = Vec::new();
    let mut all_integers = !tokens.is_empty();

    for token in &tokens {
        if let Ok(idx) = token.parse::<usize>() {
            indices.push(idx);
        } else {
            all_integers = false;
            break;
        }
    }

    if all_integers && !indices.is_empty() {
        // 1. 优先按中国车牌字符表 (LPR_LABELS, 0..67) 解码
        let mut lpr_chars = String::new();
        let mut lpr_valid = true;

        for &idx in &indices {
            if idx < LPR_LABELS.len() {
                let lbl = LPR_LABELS[idx];
                if lbl != "-" {
                    lpr_chars.push_str(lbl);
                }
            } else {
                lpr_valid = false;
                break;
            }
        }

        // 2. 检查是否可翻译为集装箱字符 (CONTAINER_CHARACTERS, 0..34)
        let mut container_chars = String::new();
        let mut container_valid = true;
        for &idx in &indices {
            if idx < CONTAINER_CHARACTERS.len() {
                container_chars.push(CONTAINER_CHARACTERS[idx]);
            } else {
                container_valid = false;
                break;
            }
        }

        let container_text = if container_valid && !container_chars.is_empty() {
            Some(container_chars)
        } else {
            None
        };

        if lpr_valid && !lpr_chars.is_empty() {
            return DecodedPlate {
                text: lpr_chars,
                raw: trimmed.to_string(),
                indices,
                is_translated_from_indices: true,
                container_text,
            };
        }
    }

    // 如果不能按索引翻译，或者已经是文字，则直接作为文本结果
    DecodedPlate {
        text: trimmed.to_string(),
        raw: trimmed.to_string(),
        indices: Vec::new(),
        is_translated_from_indices: false,
        container_text: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_guangdong_plate() {
        // 19: 粤, 41: A, 32: 1, 33: 2, 34: 3, 35: 4, 36: 5
        let raw = "19 41 32 33 34 35 36";
        let res = decode_plate_result(raw);
        assert!(res.is_translated_from_indices);
        assert_eq!(res.text, "粤A12345");
        assert_eq!(res.indices, vec![19, 41, 32, 33, 34, 35, 36]);
    }

    #[test]
    fn test_decode_beijing_plate() {
        // 0: 京, 42: B, 39: 8, 39: 8, 39: 8, 39: 8, 39: 8
        let raw = "0 42 39 39 39 39 39";
        let res = decode_plate_result(raw);
        assert!(res.is_translated_from_indices);
        assert_eq!(res.text, "京B88888");
    }

    #[test]
    fn test_decode_with_separator() {
        // 19: 粤, 67: -, 41: A, 32: 1
        let raw = "19 67 41 32";
        let res = decode_plate_result(raw);
        assert_eq!(res.text, "粤A1");
    }

    #[test]
    fn test_decode_already_plain_text() {
        let raw = "粤B12345";
        let res = decode_plate_result(raw);
        assert!(!res.is_translated_from_indices);
        assert_eq!(res.text, "粤B12345");
    }

    #[test]
    fn test_decode_empty() {
        let res = decode_plate_result("   ");
        assert_eq!(res.text, "");
        assert!(!res.is_translated_from_indices);
    }
}

