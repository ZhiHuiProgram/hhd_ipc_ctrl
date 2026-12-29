//! 协议帧构建与流式解析器

use super::constants::*;
use super::crc::crc8;

/// 解析出的协议数据包
#[derive(Debug, Clone)]
pub struct ParsedPacket {
    pub msg_type: u16,
    pub cmd_type: u16,
    pub data_str: String,
    pub raw_data: Vec<u8>,
}

/// 协议帧构建器
#[derive(Debug, Default)]
pub struct PacketBuilder {
    sn: u16,
}

impl PacketBuilder {
    pub fn new() -> Self {
        Self { sn: 0 }
    }

    /// 构建一帧通用命令：帧头 + payload(cmd_type + cmd_data)
    /// 帧头布局（小端序，与 C 端 mcucom_package_head_t 一致）：
    ///   u16 pack_head_flg  (0xAA55 字节交换后 = 0x55AA)
    ///   u16 data_len
    ///   u8  crc            (对 mcu_id 起的所有字节校验)
    ///   u8  mcu_id         (固定 0)
    ///   u16 sn
    ///   u16 src_sn         (固定 0)
    ///   u16 msg_type
    pub fn build(&mut self, cmd_type: u16, cmd_data: &str) -> Vec<u8> {
        let cmd_bytes = cmd_data.as_bytes();
        let payload_len = (2 + 2 + cmd_bytes.len()) as u16; // type + len + data

        let mcu_id: u8 = 0;
        let sn = self.sn;
        self.sn = self.sn.wrapping_add(1);
        let src_sn: u16 = 0;

        // CRC 计算范围：mcu_id 开始到帧尾
        let mut crc_region: Vec<u8> = Vec::with_capacity(12 + cmd_bytes.len());
        crc_region.push(mcu_id);
        crc_region.extend_from_slice(&sn.to_le_bytes());
        crc_region.extend_from_slice(&src_sn.to_le_bytes());
        crc_region.extend_from_slice(&MCUCOM_MSG_CMD.to_le_bytes());
        crc_region.extend_from_slice(&cmd_type.to_le_bytes());
        crc_region.extend_from_slice(&(cmd_bytes.len() as u16).to_le_bytes());
        crc_region.extend_from_slice(cmd_bytes);

        let crc = crc8(&crc_region);

        // 拼装完整帧
        let mut frame: Vec<u8> = Vec::with_capacity(7 + crc_region.len());
        frame.extend_from_slice(&PACK_HEAD_FLG.swap_bytes().to_le_bytes()); // 0x55AA
        frame.extend_from_slice(&payload_len.to_le_bytes());
        frame.push(crc);
        frame.extend_from_slice(&crc_region);
        frame
    }

    /// 构建向板端广播/单播的心跳维持帧 (MCUCOM_MSG_HEART_BEAT)
    /// 负载为 36 字节的 mcucom_msg_heart_beat_t 结构体，携带当前系统时间戳
    /// 板端收到后重置 last_heartbeat 并回复 MCUCOM_MSG_HEART_BEAT_RESP，彻底避免45秒超时断开
    pub fn build_heartbeat(&mut self) -> Vec<u8> {
        let mcu_id: u8 = 0;
        let sn = self.sn;
        self.sn = self.sn.wrapping_add(1);
        let src_sn: u16 = 0;

        // 36 字节心跳数据体 (对齐 C 端 mcucom_msg_heart_beat_t)
        let mut heart_beat_data = vec![0u8; 36];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as u32;
        // offset 24..28 为 time_s
        heart_beat_data[24..28].copy_from_slice(&now.to_le_bytes());

        let payload_len = heart_beat_data.len() as u16; // 36

        let mut crc_region: Vec<u8> = Vec::with_capacity(7 + heart_beat_data.len());
        crc_region.push(mcu_id);
        crc_region.extend_from_slice(&sn.to_le_bytes());
        crc_region.extend_from_slice(&src_sn.to_le_bytes());
        crc_region.extend_from_slice(&MCUCOM_MSG_HEART_BEAT.to_le_bytes());
        crc_region.extend_from_slice(&heart_beat_data);

        let crc = crc8(&crc_region);

        let mut frame: Vec<u8> = Vec::with_capacity(7 + crc_region.len());
        frame.extend_from_slice(&PACK_HEAD_FLG.swap_bytes().to_le_bytes()); // 0x55AA
        frame.extend_from_slice(&payload_len.to_le_bytes());
        frame.push(crc);
        frame.extend_from_slice(&crc_region);
        frame
    }

    /// 构建心跳应答帧 (MCUCOM_MSG_HEART_BEAT_RESP)
    pub fn build_heartbeat_resp(&mut self, src_sn: u16) -> Vec<u8> {
        let mcu_id: u8 = 0;
        let sn = self.sn;
        self.sn = self.sn.wrapping_add(1);

        let mut resp_data = vec![0u8; 40];
        resp_data[0..2].copy_from_slice(&src_sn.to_le_bytes());

        let cmd_type: u16 = MCUCOM_MSG_HEART_BEAT_RESP;
        let cmd_len: u16 = 40;
        let payload_len: u16 = 2 + 2 + 40; // 44

        let mut crc_region: Vec<u8> = Vec::with_capacity(7 + payload_len as usize);
        crc_region.push(mcu_id);
        crc_region.extend_from_slice(&sn.to_le_bytes());
        crc_region.extend_from_slice(&src_sn.to_le_bytes());
        crc_region.extend_from_slice(&MCUCOM_MSG_HEART_BEAT_RESP.to_le_bytes());
        crc_region.extend_from_slice(&cmd_type.to_le_bytes());
        crc_region.extend_from_slice(&cmd_len.to_le_bytes());
        crc_region.extend_from_slice(&resp_data);

        let crc = crc8(&crc_region);

        let mut frame: Vec<u8> = Vec::with_capacity(7 + crc_region.len());
        frame.extend_from_slice(&PACK_HEAD_FLG.swap_bytes().to_le_bytes());
        frame.extend_from_slice(&payload_len.to_le_bytes());
        frame.push(crc);
        frame.extend_from_slice(&crc_region);
        frame
    }
}

/// 流式数据帧解析器，支持断包与粘包处理
#[derive(Debug, Default)]
pub struct PacketParser {
    buffer: Vec<u8>,
}

impl PacketParser {
    pub fn new() -> Self {
        Self {
            buffer: Vec::with_capacity(2048),
        }
    }

    /// 向解析器追加接收到的原始字节
    pub fn push_bytes(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
    }

    /// 清空缓冲区
    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    /// 尝试解析出缓冲区内所有完整合法的帧
    pub fn parse_packets(&mut self) -> Vec<Result<ParsedPacket, String>> {
        let mut packets = Vec::new();

        while self.buffer.len() >= 12 {
            // 查找帧头 0xAA55 (0xAA 0x55 或 0x55 0xAA)
            let is_head = (self.buffer[0] == 0xAA && self.buffer[1] == 0x55)
                || (self.buffer[0] == 0x55 && self.buffer[1] == 0xAA);

            if !is_head {
                self.buffer.remove(0);
                continue;
            }

            let data_len = u16::from_le_bytes([self.buffer[2], self.buffer[3]]) as usize;
            let frame_len = 12 + data_len;

            // 缓冲区数据不足一整包，等待后续数据
            if self.buffer.len() < frame_len {
                break;
            }

            // 先在切片上校验 CRC，避免噪声假帧头误把后续合法报文整段丢弃
            let expected_crc = self.buffer[4];
            let actual_crc = crc8(&self.buffer[5..frame_len]);

            if actual_crc != expected_crc {
                self.buffer.remove(0);
                packets.push(Err(format!(
                    "CRC校验失败: 期望 0x{:02X}, 实际 0x{:02X}",
                    expected_crc, actual_crc
                )));
                continue;
            }

            // 校验通过后再提取完整帧
            let frame: Vec<u8> = self.buffer.drain(..frame_len).collect();

            let msg_type = u16::from_le_bytes([frame[10], frame[11]]);

            // 1. 命令类 (MCUCOM_MSG_CMD / MCUCOM_MSG_CMD_RESP)
            if (msg_type == MCUCOM_MSG_CMD || msg_type == MCUCOM_MSG_CMD_RESP) && data_len >= 4 {
                let cmd_type = u16::from_le_bytes([frame[12], frame[13]]);
                let cmd_data_len =
                    (u16::from_le_bytes([frame[14], frame[15]]) as usize).min(data_len - 4);
                let raw_data = frame[16..16 + cmd_data_len].to_vec();
                let data_str = String::from_utf8_lossy(&raw_data).to_string();

                packets.push(Ok(ParsedPacket {
                    msg_type,
                    cmd_type,
                    data_str,
                    raw_data,
                }));
            }
            // 2. 心跳与心跳应答类 (MCUCOM_MSG_HEART_BEAT / MCUCOM_MSG_HEART_BEAT_RESP)
            else if msg_type == MCUCOM_MSG_HEART_BEAT || msg_type == MCUCOM_MSG_HEART_BEAT_RESP {
                // 判断是否经过 msg_cmd_package_t 封装 (板端 hhd_heart_beat_resp 会封装 cmd_pkt: type(2) + len(2))
                if data_len >= 4 {
                    let sub_type = u16::from_le_bytes([frame[12], frame[13]]);
                    let sub_len = u16::from_le_bytes([frame[14], frame[15]]) as usize;
                    if (sub_type == MCUCOM_MSG_HEART_BEAT || sub_type == MCUCOM_MSG_HEART_BEAT_RESP)
                        && data_len >= 4 + sub_len
                    {
                        let raw_data = frame[16..16 + sub_len].to_vec();
                        packets.push(Ok(ParsedPacket {
                            msg_type,
                            cmd_type: sub_type,
                            data_str: String::new(),
                            raw_data,
                        }));
                        continue;
                    }
                }

                // 裸心跳负载 (例如 36 字节或 40 字节裸结构体)
                let raw_data = frame[12..12 + data_len].to_vec();
                packets.push(Ok(ParsedPacket {
                    msg_type,
                    cmd_type: msg_type,
                    data_str: String::new(),
                    raw_data,
                }));
            }
            // 3. 其他报文
            else {
                let raw_data = if data_len > 0 {
                    frame[12..12 + data_len].to_vec()
                } else {
                    Vec::new()
                };
                packets.push(Ok(ParsedPacket {
                    msg_type,
                    cmd_type: 0,
                    data_str: String::new(),
                    raw_data,
                }));
            }
        }

        packets
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_packet_build_and_parse() {
        let mut builder = PacketBuilder::new();
        let frame = builder.build(MSG_SET_IP, "192.168.30.216,192.168.30.254,ETH,static");

        assert!(frame.len() >= 12);
        assert_eq!(frame[0], 0xAA);
        assert_eq!(frame[1], 0x55);

        let mut parser = PacketParser::new();
        parser.push_bytes(&frame);
        let res = parser.parse_packets();
        assert_eq!(res.len(), 1);
        let pkt = res[0].as_ref().unwrap();
        assert_eq!(pkt.cmd_type, MSG_SET_IP);
        assert_eq!(pkt.data_str, "192.168.30.216,192.168.30.254,ETH,static");
    }

    #[test]
    fn test_heartbeat_build_and_parse() {
        let mut builder = PacketBuilder::new();
        let hb_frame = builder.build_heartbeat();

        assert_eq!(hb_frame[0], 0xAA);
        assert_eq!(hb_frame[1], 0x55);
        let data_len = u16::from_le_bytes([hb_frame[2], hb_frame[3]]);
        assert_eq!(data_len, 36);

        let mut parser = PacketParser::new();
        parser.push_bytes(&hb_frame);
        let res = parser.parse_packets();
        assert_eq!(res.len(), 1);
        let pkt = res[0].as_ref().unwrap();
        assert_eq!(pkt.msg_type, MCUCOM_MSG_HEART_BEAT);
        assert_eq!(pkt.raw_data.len(), 36);
    }

    #[test]
    fn test_heartbeat_resp_build_and_parse() {
        let mut builder = PacketBuilder::new();
        let resp_frame = builder.build_heartbeat_resp(42);

        let mut parser = PacketParser::new();
        parser.push_bytes(&resp_frame);
        let res = parser.parse_packets();
        assert_eq!(res.len(), 1);
        let pkt = res[0].as_ref().unwrap();
        assert_eq!(pkt.msg_type, MCUCOM_MSG_HEART_BEAT_RESP);
        assert_eq!(pkt.cmd_type, MCUCOM_MSG_HEART_BEAT_RESP);
        assert_eq!(pkt.raw_data.len(), 40);
        let src_sn = u16::from_le_bytes([pkt.raw_data[0], pkt.raw_data[1]]);
        assert_eq!(src_sn, 42);
    }

    #[test]
    fn test_stream_fragmentation() {
        let mut builder = PacketBuilder::new();
        let frame = builder.build(MSG_OPEN_RTMP_MODE, "rtmp://test/live");

        let mut parser = PacketParser::new();
        // 分两次投递模拟网络粘包与分片
        parser.push_bytes(&frame[..5]);
        assert_eq!(parser.parse_packets().len(), 0);

        parser.push_bytes(&frame[5..]);
        let res = parser.parse_packets();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].as_ref().unwrap().cmd_type, MSG_OPEN_RTMP_MODE);
    }

    #[test]
    fn test_false_header_crc_fail_preserves_following_packet() {
        let mut builder = PacketBuilder::new();
        let valid_frame = builder.build(MSG_SET_AXIS, "5");

        // 在合法帧前面插入伪造的 0xAA 0x55 帧头（声明长度 0x0A -> 总长 22，足以覆盖合法帧开头）
        let mut stream = vec![0xAA, 0x55, 0x0A, 0x00, 0x00, 0x01, 0x02];
        stream.extend_from_slice(&valid_frame);

        let mut parser = PacketParser::new();
        parser.push_bytes(&stream);
        let res = parser.parse_packets();

        assert!(res.iter().any(|r| r.is_err()));
        let ok_pkt = res
            .iter()
            .find_map(|r| r.as_ref().ok())
            .expect("CRC 失败仅跳过 1 字节重同步后，必须仍能解析出后面的合法报文");
        assert_eq!(ok_pkt.cmd_type, MSG_SET_AXIS);
        assert_eq!(ok_pkt.data_str, "5");
    }
}
