//! 心跳报文与板端遥测数据结构 (严格对齐 common/inc/serial/protocol.h)

/// 板端通过心跳上报的实时设备遥测状态
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeartbeatInfo {
    /// 源流水号 (对应发送心跳包的 SN)
    pub src_sn: u16,
    /// MCU IO 综合状态
    pub mcu_io_state: u32,
    /// 电池 ADC 采样值 (mV)
    pub mcu_adc_value: u16,
    /// 锁状态 (0x31: 施封/已上锁, 0x30: 解封/未锁)
    pub mcu_lock_state: u16,
    /// 坐标/方位状态 (Direction: 1..9)
    pub mcu_gps_state: u8,
    /// 4G / GPRS 网络连通状态
    pub mcu_gprs_state: u8,
    /// 4G / GPRS 信号强度 (CSQ: 0..31)
    pub mcu_gprs_signal: u8,
    /// 蓝牙状态
    pub mcu_ble_state: u8,
    /// TF卡总容量 (KB)
    pub tf_size_total_kb: u32,
    /// TF卡可用容量 (KB)
    pub tf_size_free_kb: u32,
    /// 未上传图片/录像文件总数
    pub remain_file: u32,
    /// 设备系统时间戳 (秒)
    pub time_s: u32,
    /// 时区
    pub time_zone: u8,
    /// 本地录像状态 (0: 停止, 1: 录像中)
    pub local_record_status: u8,
    /// 国标 GB28181 状态 (0: 关闭, 1: 推流中)
    pub gb28181_status: u8,
    /// AI 检测算法状态 (0: 关闭, 1: 运行中)
    pub ai_status: u8,
    /// 异物入侵/报警计数
    pub alarm_status: u8,
    /// 系统空闲状态
    pub system_status: u8,
    /// 摄像头状态 (0: 异常, 1: 正常)
    pub camera_status: u8,
    /// TF卡状态 (0: 正常, 1: 故障)
    pub tf_status: u8,
}

impl HeartbeatInfo {
    /// 从原始字节流解析心跳应答内容
    /// 支持 40 字节带头结构 (src_sn + reserve + 36字节数据) 或 36 字节裸心跳数据
    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() >= 40 {
            let src_sn = u16::from_le_bytes([raw[0], raw[1]]);
            let d = &raw[4..40];
            Some(Self::from_heartbeat_payload(src_sn, d))
        } else if raw.len() >= 36 {
            Some(Self::from_heartbeat_payload(0, &raw[..36]))
        } else {
            None
        }
    }

    fn from_heartbeat_payload(src_sn: u16, d: &[u8]) -> Self {
        Self {
            src_sn,
            mcu_io_state: u32::from_le_bytes([d[0], d[1], d[2], d[3]]),
            mcu_adc_value: u16::from_le_bytes([d[4], d[5]]),
            mcu_lock_state: u16::from_le_bytes([d[6], d[7]]),
            mcu_gps_state: d[8],
            mcu_gprs_state: d[9],
            mcu_gprs_signal: d[10],
            mcu_ble_state: d[11],
            tf_size_total_kb: u32::from_le_bytes([d[12], d[13], d[14], d[15]]),
            tf_size_free_kb: u32::from_le_bytes([d[16], d[17], d[18], d[19]]),
            remain_file: u32::from_le_bytes([d[20], d[21], d[22], d[23]]),
            time_s: u32::from_le_bytes([d[24], d[25], d[26], d[27]]),
            time_zone: d[28],
            local_record_status: d[29],
            gb28181_status: d[30],
            ai_status: d[31],
            alarm_status: d[32],
            system_status: d[33],
            camera_status: d[34],
            tf_status: d[35],
        }
    }

    /// 格式化状态摘要用于日志与展示
    pub fn format_summary(&self) -> String {
        let tf_str = if self.tf_status == 0 { "正常" } else { "故障" };
        let tf_free_gb = self.tf_size_free_kb as f64 / 1024.0 / 1024.0;
        let tf_total_gb = self.tf_size_total_kb as f64 / 1024.0 / 1024.0;
        let lock_str = if self.mcu_lock_state == 0x31 { "施封(锁)" } else { "解封(开)" };
        let ai_str = if self.ai_status == 1 { "开启" } else { "关闭" };
        let gb_str = if self.gb28181_status == 1 { "推流中" } else { "未开启" };
        // 摄像头状态：0为正常，1为故障
        let cam_str = if self.camera_status == 0 { "正常" } else { "故障" };

        format!(
            "TF: {}({:.1}/{:.1}GB) | 待传: {} | 电池: {}mV | 信号: CSQ {} | 锁: {} | 摄像机: {} | AI: {} | 国标: {}",
            tf_str, tf_free_gb, tf_total_gb, self.remain_file, self.mcu_adc_value, self.mcu_gprs_signal,
            lock_str, cam_str, ai_str, gb_str
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_heartbeat_payload() {
        let mut raw = vec![0u8; 40];
        // src_sn = 12
        raw[0..2].copy_from_slice(&12u16.to_le_bytes());
        // reserve = 0
        raw[2..4].copy_from_slice(&0u16.to_le_bytes());
        // d[0..4] mcu_io_state = 0x12345678
        raw[4..8].copy_from_slice(&0x12345678u32.to_le_bytes());
        // d[4..6] mcu_adc_value = 1250
        raw[8..10].copy_from_slice(&1250u16.to_le_bytes());
        // d[6..8] mcu_lock_state = 0x31
        raw[10..12].copy_from_slice(&0x31u16.to_le_bytes());
        // d[12..16] tf_size_total_kb = 122092816 (116.4 GB)
        raw[16..20].copy_from_slice(&122092816u32.to_le_bytes());
        // d[16..20] tf_size_free_kb = 121987280
        raw[20..24].copy_from_slice(&121987280u32.to_le_bytes());
        // d[20..24] remain_file = 0
        raw[24..28].copy_from_slice(&0u32.to_le_bytes());
        // d[31] ai_status = 1
        raw[35] = 1;
        // d[34] camera_status = 0 (0为正常)
        raw[38] = 0;
        // d[35] tf_status = 0 (0为正常)
        raw[39] = 0;

        let info = HeartbeatInfo::parse(&raw).expect("should parse successfully");
        assert_eq!(info.src_sn, 12);
        assert_eq!(info.mcu_io_state, 0x12345678);
        assert_eq!(info.mcu_adc_value, 1250);
        assert_eq!(info.mcu_lock_state, 0x31);
        assert_eq!(info.tf_size_total_kb, 122092816);
        assert_eq!(info.tf_size_free_kb, 121987280);
        assert_eq!(info.ai_status, 1);
        assert_eq!(info.camera_status, 0);
        assert_eq!(info.tf_status, 0);

        let summary = info.format_summary();
        assert!(summary.contains("TF: 正常(116.3/116.4GB)"));
        assert!(summary.contains("摄像机: 正常"));
        assert!(summary.contains("电池: 1250mV"));
        assert!(summary.contains("锁: 施封(锁)"));
        assert!(summary.contains("AI: 开启"));
    }
}

