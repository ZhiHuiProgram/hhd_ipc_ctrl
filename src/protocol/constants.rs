//! 协议常量定义与命令字 (严格对齐 common/inc/serial/protocol.h)

/// 帧头魔数 (AA55)
pub const PACK_HEAD_FLG: u16 = 0xAA55;

/// 默认配置服务端口 (set_ip 监听端口)
pub const DEFAULT_CLIENT_PORT: u16 = 9999;

/// 默认业务服务端监听端口 (PC server 监听端口)
pub const DEFAULT_SERVER_PORT: u16 = 9000;

// ─── MCUCOM 消息大类 ──────────────────────────────────────────
pub const MCUCOM_MSG_HEART_BEAT: u16 = 1;      // 0x01: 主动心跳报文 (维持连接/防止板端45s超时)
pub const MCUCOM_MSG_HEART_BEAT_RESP: u16 = 2; // 0x02: 心跳应答报文
pub const MCUCOM_MSG_CMD: u16 = 13;            // 0x0D: 控制指令发送
pub const MCUCOM_MSG_CMD_RESP: u16 = 14;       // 0x0E: 控制指令应答

// ─── 全量业务命令字枚举 (严格对齐 C 端 msg_cmd_type) ────────────
pub const MSG_UNKNOWN: u16 = 0;                     // 0x00
pub const MSG_REMOTE_CAPTRUE: u16 = 1;              // 0x01: 拍照指令
pub const MSG_REMOTE_CAPTRUE_RESP: u16 = 2;         // 0x02: 拍照指令应答
pub const MSG_VIDEOTAPE: u16 = 3;                   // 0x03: 拍视频指令
pub const MSG_VIDEOTAPE_RESP: u16 = 4;              // 0x04: 拍视频指令应答
pub const MSG_RETRANSMISSION_DOCUMENT: u16 = 5;     // 0x05: 照片/视频文件补传指令
pub const MSG_RETRANSMISSION_DOCUMENT_RESP: u16 = 6;// 0x06: 照片/视频文件补传应答
pub const MSG_OPEN_RTMP_MODE: u16 = 7;              // 0x07: 开启RTMP推流指令
pub const MSG_OPEN_RTMP_MODE_RESP: u16 = 8;         // 0x08: 开启RTMP推流指令应答
pub const MSG_CLOSE_RTMP_MODE: u16 = 9;             // 0x09: 关闭RTMP推流指令
pub const MSG_CLOSE_RTMP_MODE_RESP: u16 = 10;       // 0x0A: 关闭RTMP推流指令应答
pub const MSG_CONFIG_28181: u16 = 11;               // 0x0B: 配置28181参数 (开启GB28181)
pub const MSG_CONFIG_28181_RESP: u16 = 12;          // 0x0C: 配置28181参数应答 (关闭GB28181)
pub const MSG_DEEP_SLEEP: u16 = 13;                 // 0x0D: 深度休眠指令
pub const MSG_DEEP_SLEEP_RESP: u16 = 14;            // 0x0E: 深度休眠应答
pub const MSG_RECORD_ON: u16 = 15;                  // 0x0F: 开启视频流上报 (set_gb_push_upper(1))
pub const MSG_RECORD_ON_RESP: u16 = 16;             // 0x10: 开启视频流上报应答
pub const MSG_RECORD_OFF: u16 = 17;                 // 0x11: 关闭视频流上报 (set_gb_push_upper(0))
pub const MSG_RECORD_OFF_RESP: u16 = 18;            // 0x12: 关闭视频流上报应答
pub const MSG_CLEAR_TFCARD_FILES: u16 = 19;         // 0x13: 清除TF卡文件
pub const MSG_CLEAR_TFCARD_FILES_RESP: u16 = 20;    // 0x14: 清除TF卡文件应答
pub const MSG_HEART_BEAT: u16 = 21;                 // 0x15: 心跳指令
pub const MSG_HEART_BEAT_RESP: u16 = 22;            // 0x16: 心跳指令应答
pub const MSG_OTA: u16 = 23;                        // 0x17: OTA固件升级指令
pub const MSG_OTA_RESP: u16 = 24;                   // 0x18: OTA固件升级应答
pub const MSG_VERSION: u16 = 25;                    // 0x19: 版本号查询指令
pub const MSG_VERSION_RESP: u16 = 26;               // 0x1A: 版本号查询应答
pub const MSG_SET_TIME: u16 = 27;                   // 0x1B: 校时指令
pub const MSG_SET_TIME_RESP: u16 = 28;              // 0x1C: 校时指令应答
pub const MSG_VIDEO_ON: u16 = 29;                   // 0x1D: 本地TF录像开启
pub const MSG_VIDEO_ON_RESP: u16 = 30;              // 0x1E: 本地TF录像开启应答
pub const MSG_VIDEO_OFF: u16 = 31;                  // 0x1F: 本地TF录像关闭
pub const MSG_VIDEO_OFF_RESP: u16 = 32;             // 0x20: 本地TF录像关闭应答
pub const MSG_SET_FLIP: u16 = 33;                   // 0x21: 设置图像翻转
pub const MSG_SET_FLIP_RESP: u16 = 34;              // 0x22: 设置图像翻转应答
pub const MSG_SET_CAR_CODE: u16 = 35;               // 0x23: 设置OSD车牌号
pub const MSG_SET_CAR_CODE_RESP: u16 = 36;          // 0x24: 设置OSD车牌号应答
pub const MSG_SET_SYNC_PARAM: u16 = 37;             // 0x25: 同步参数
pub const MSG_SET_SYNC_PARAM_RESP: u16 = 38;        // 0x26: 同步参数应答
pub const MSG_HTTP_REMOTE_CAPTRUE: u16 = 39;        // 0x27: HTTP拍照指令
pub const MSG_HTTP_REMOTE_CAPTRUE_RESP: u16 = 40;   // 0x28: HTTP拍照应答
pub const MSG_HTTP_VIDEOTAPE: u16 = 41;             // 0x29: HTTP拍视频指令
pub const MSG_HTTP_VIDEOTAPE_RESP: u16 = 42;        // 0x2A: HTTP拍视频应答
pub const MSG_HTTP_OTA: u16 = 43;                   // 0x2B: HTTP OTA指令
pub const MSG_HTTP_OTA_RESP: u16 = 44;              // 0x2C: HTTP OTA应答
pub const MSG_SET_IP: u16 = 45;                     // 0x2D: 设置IP与网关
pub const MSG_SET_IP_RESP: u16 = 46;                // 0x2E: 设置IP与网关应答
pub const MSG_SET_SOCK: u16 = 47;                   // 0x2F: 设置Socket端口 (SET_SOCK)
pub const MSG_SET_SOCK_RESP: u16 = 48;              // 0x30: 设置Socket端口应答
pub const MSG_SET_AXIS: u16 = 49;                   // 0x31: 设置坐标 (SET_AXIS)
pub const MSG_SET_AXIS_RESP: u16 = 50;              // 0x32: 设置坐标应答
pub const MSG_SET_AI_DETECT: u16 = 51;              // 0x33: 开启/关闭AI检测
pub const MSG_SET_AI_DETECT_RESP: u16 = 52;         // 0x34: AI检测应答
pub const MSG_AUDIO_PLAY: u16 = 53;                 // 0x35: 音频播放
pub const MSG_AUDIO_PLAY_RESP: u16 = 54;            // 0x36: 音频播放应答
pub const MSG_REBOOT: u16 = 153;                    // 0x99: 重启指令
pub const MSG_REBOOT_RESP: u16 = 154;               // 0x9A: 重启应答

// ─── 文件传输通道协议常量 (Channel 1: PORT + 1) ────────────────
pub const FILE_TRANSFER_MAGIC: u32 = 0x55AA55AA;
pub const FILE_HEADER_SIZE: usize = 232;
