//! 协议模块封装

pub mod constants;
pub mod crc;
pub mod file_header;
pub mod heartbeat;
pub mod nalu_parser;
pub mod packet;
pub mod plate_decoder;

pub use constants::*;
pub use crc::crc8;
pub use file_header::{calculate_crc32, FileHeader};
pub use heartbeat::HeartbeatInfo;
pub use nalu_parser::{
    detect_codec_from_nalu, parse_h264_sps, parse_h265_sps, NaluInfo, NaluStreamAnalyzer,
    StreamResolution, VideoCodec,
};
pub use packet::{PacketBuilder, PacketParser, ParsedPacket};
pub use plate_decoder::{decode_plate_result, DecodedPlate, CONTAINER_CHARACTERS, LPR_LABELS};
