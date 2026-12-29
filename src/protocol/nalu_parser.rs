//! H.264 (AVC) 与 H.265 (HEVC) 裸码流分析与 NALU 协议解析器
//!
//! 支持功能：
//! 1. 自动检测裸码流编码格式（H.264 还是 H.265）
//! 2. 基于 Annex-B 起始码 (0x000001 / 0x00000001) 提取完整 NAL 单元
//! 3. 解析 H.264 / H.265 SPS (Sequence Parameter Set) 获取图像宽、高与 Profile/Level
//! 4. 统计关键帧（I 帧/IDR）、P 帧、NALU 分类分布与实时帧率 (FPS)

use std::collections::BTreeMap;
use std::time::Instant;

/// 检测到的视频编码格式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoCodec {
    #[default]
    Unknown,
    H264,
    H265,
}

impl VideoCodec {
    pub fn display_name(&self) -> &'static str {
        match self {
            VideoCodec::Unknown => "未识别 (等待码流)",
            VideoCodec::H264 => "H.264 (AVC)",
            VideoCodec::H265 => "H.265 (HEVC)",
        }
    }

    pub fn file_extension(&self) -> &'static str {
        match self {
            VideoCodec::H265 => "h265",
            _ => "h264",
        }
    }
}

/// 解析提取的视频流参数
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamResolution {
    pub width: u32,
    pub height: u32,
    pub profile: String,
    pub level: String,
}

/// NALU 单元基础信息
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NaluInfo {
    pub codec: VideoCodec,
    pub nalu_type: u8,
    pub type_name: String,
    pub is_keyframe: bool,
    pub is_slice: bool,
    pub length: usize,
}

/// GOP 秒切缓存上限 (2 MB，仅保存原始压缩包，不解码、0 CPU)
const MAX_GOP_CACHE_BYTES: usize = 2 * 1024 * 1024;

/// 连续码流分析器
pub struct NaluStreamAnalyzer {
    /// 暂存未成帧的流字节缓冲
    buffer: Vec<u8>,
    /// 若 buffer 头部已确认是一个起始码，记录其长度 (3 或 4)，避免每次全量重扫
    pending_nalu_hlen: Option<usize>,
    /// 检测到的编码格式
    pub codec: VideoCodec,
    /// 用户强制指定的编码格式（若有）
    pub forced_codec: Option<VideoCodec>,
    /// 解析到的分辨率
    pub resolution: Option<StreamResolution>,
    /// 总接收到的 NALU 数
    pub total_nalus: u64,
    /// 关键帧（I 帧/IDR）计数
    pub keyframe_count: u64,
    /// 普通预测帧计数
    pub slice_count: u64,
    /// 当前 GOP（关键帧间隔）计数
    pub current_gop: u32,
    /// 测得的上一次 GOP 长度
    pub last_gop_size: u32,
    /// 最近一次识别的 NALU 描述
    pub last_nalu_desc: String,
    /// 各 NALU 类型出现频次统计
    pub nalu_type_counts: BTreeMap<String, u64>,
    /// GOP 秒切原始参数集与关键帧缓存
    cached_vps: Option<Vec<u8>>,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
    gop_cache: Vec<u8>,
    /// 帧率计算相关
    frame_counter: u32,
    last_fps_calc_time: Instant,
    pub current_fps: f64,
}

impl Default for NaluStreamAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl NaluStreamAnalyzer {
    pub fn new() -> Self {
        Self {
            buffer: Vec::with_capacity(65536),
            pending_nalu_hlen: None,
            codec: VideoCodec::Unknown,
            forced_codec: None,
            resolution: None,
            total_nalus: 0,
            keyframe_count: 0,
            slice_count: 0,
            current_gop: 0,
            last_gop_size: 0,
            last_nalu_desc: "等待首个 NALU".to_string(),
            nalu_type_counts: BTreeMap::new(),
            cached_vps: None,
            cached_sps: None,
            cached_pps: None,
            gop_cache: Vec::new(),
            frame_counter: 0,
            last_fps_calc_time: Instant::now(),
            current_fps: 0.0,
        }
    }

    /// 拼装可直接喂给新启动 ffmpeg 的 Annex-B 引导流：`[VPS?][SPS?][PPS?][最新 GOP]`
    pub fn build_bootstrap_annexb(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            self.cached_vps.as_ref().map_or(0, |v| 4 + v.len())
                + self.cached_sps.as_ref().map_or(0, |v| 4 + v.len())
                + self.cached_pps.as_ref().map_or(0, |v| 4 + v.len())
                + self.gop_cache.len(),
        );
        if self.codec == VideoCodec::H265 {
            if let Some(ref vps) = self.cached_vps {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(vps);
            }
        }
        if let Some(ref sps) = self.cached_sps {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(sps);
        }
        if let Some(ref pps) = self.cached_pps {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(pps);
        }
        out.extend_from_slice(&self.gop_cache);
        out
    }

    /// 传入接收到的 TCP 码流数据片段，返回切分出的所有完整 NALU 单元
    pub fn feed_data(&mut self, chunk: &[u8]) -> Vec<NaluInfo> {
        let old_len = self.buffer.len();
        self.buffer.extend_from_slice(chunk);
        let mut nalus = Vec::new();

        // 增量扫描 Annex-B 起始码 (0x00 0x00 0x01 或 0x00 0x00 0x00 0x01)，避免大缓冲反复全扫
        let (mut search_pos, mut last_nalu_start): (usize, Option<(usize, usize)>) =
            match self.pending_nalu_hlen {
                Some(hlen) => (old_len.saturating_sub(3).max(hlen), Some((0, hlen))),
                None => (old_len.saturating_sub(3), None),
            };

        while search_pos + 3 <= self.buffer.len() {
            let (is_start, header_len) = if self.buffer[search_pos] == 0
                && self.buffer[search_pos + 1] == 0
                && self.buffer[search_pos + 2] == 1
            {
                (true, 3)
            } else if search_pos + 4 <= self.buffer.len()
                && self.buffer[search_pos] == 0
                && self.buffer[search_pos + 1] == 0
                && self.buffer[search_pos + 2] == 0
                && self.buffer[search_pos + 3] == 1
            {
                (true, 4)
            } else {
                (false, 0)
            };

            if is_start {
                if let Some((prev_start, prev_hlen)) = last_nalu_start {
                    let nalu_data = self.buffer[prev_start + prev_hlen..search_pos].to_vec();
                    if !nalu_data.is_empty() {
                        let info = self.process_nalu(&nalu_data);
                        nalus.push(info);
                    }
                }
                last_nalu_start = Some((search_pos, header_len));
                search_pos += header_len;
            } else {
                search_pos += 1;
            }
        }

        // 丢弃已经处理完毕的字节，保留最后一个未完成的 NALU
        if let Some((last_start, last_hlen)) = last_nalu_start {
            self.buffer.drain(0..last_start);
            self.pending_nalu_hlen = Some(last_hlen);
        } else {
            self.pending_nalu_hlen = None;
            if self.buffer.len() > 1024 * 1024 {
                // 防御性清除异常垃圾数据并收缩容量
                self.buffer.clear();
                self.buffer.shrink_to(65536);
            }
        }
        // 防御：单个 NALU 长期收不到下一个起始码时限制缓冲上限，防止内存无限增长
        if self.buffer.len() > 8 * 1024 * 1024 {
            self.buffer.clear();
            self.buffer.shrink_to(65536);
            self.pending_nalu_hlen = None;
        }

        // 更新帧率
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_fps_calc_time).as_secs_f64();
        if elapsed >= 1.0 {
            self.current_fps = self.frame_counter as f64 / elapsed;
            self.frame_counter = 0;
            self.last_fps_calc_time = now;
        }

        nalus
    }

    /// 分析单个 NALU 并更新内部状态
    fn process_nalu(&mut self, nalu: &[u8]) -> NaluInfo {
        self.total_nalus += 1;
        if nalu.is_empty() {
            return NaluInfo {
                codec: self.codec,
                nalu_type: 0,
                type_name: "EMPTY".to_string(),
                is_keyframe: false,
                is_slice: false,
                length: 0,
            };
        }
        let b0 = nalu[0];

        // 1. 编码格式决策：强制指定优先；否则依据当前 NALU 特征动态更新
        let prev_codec = self.codec;
        if let Some(forced) = self.forced_codec {
            self.codec = forced;
        } else {
            let detected = detect_codec_from_nalu(nalu);
            if detected != VideoCodec::Unknown {
                self.codec = detected;
            }
        }
        if prev_codec != VideoCodec::Unknown && self.codec != prev_codec {
            self.cached_vps = None;
            self.cached_sps = None;
            self.cached_pps = None;
            self.gop_cache.clear();
        }

        // 2. 根据推测或已知的编码类型解析具体 NALU
        let (info, is_frame) = match self.codec {
            VideoCodec::H265 => {
                let h265_type = (b0 >> 1) & 0x3F;
                let name = match h265_type {
                    0 | 1 => "H265_TRAIL (P/B帧)",
                    2 | 3 => "H265_TSA",
                    19 | 20 => "H265_IDR (关键帧)",
                    21 => "H265_CRA",
                    32 => "H265_VPS (视频参数集)",
                    33 => "H265_SPS (序列参数集)",
                    34 => "H265_PPS (图像参数集)",
                    39 | 40 => "H265_SEI (增强信息)",
                    _ => "H265_OTHER",
                };

                let is_key = h265_type == 19 || h265_type == 20 || h265_type == 21;
                let is_slice = h265_type <= 9 || is_key;

                // 缓存 H.265 VPS / SPS / PPS 供切画面秒启动解码器
                match h265_type {
                    32 => self.cached_vps = Some(nalu.to_vec()),
                    33 => {
                        self.cached_sps = Some(nalu.to_vec());
                        if let Some(res) = parse_h265_sps(nalu) {
                            self.resolution = Some(res);
                        }
                    }
                    34 => self.cached_pps = Some(nalu.to_vec()),
                    _ => {}
                }

                (
                    NaluInfo {
                        codec: VideoCodec::H265,
                        nalu_type: h265_type,
                        type_name: name.to_string(),
                        is_keyframe: is_key,
                        is_slice,
                        length: nalu.len(),
                    },
                    is_slice,
                )
            }
            VideoCodec::H264 | VideoCodec::Unknown => {
                let h264_type = b0 & 0x1F;
                let name = match h264_type {
                    1 => "H264_SLICE (P/B帧)",
                    5 => "H264_IDR (关键帧)",
                    6 => "H264_SEI (增强信息)",
                    7 => "H264_SPS (序列参数集)",
                    8 => "H264_PPS (图像参数集)",
                    9 => "H264_AUD",
                    _ => "H264_OTHER",
                };

                let is_key = h264_type == 5;
                let is_slice = h264_type == 1 || is_key;

                // 缓存 H.264 SPS / PPS 供切画面秒启动解码器
                match h264_type {
                    7 => {
                        self.cached_sps = Some(nalu.to_vec());
                        if let Some(res) = parse_h264_sps(nalu) {
                            self.resolution = Some(res);
                            if self.forced_codec.is_none() {
                                self.codec = VideoCodec::H264;
                            }
                        }
                    }
                    8 => self.cached_pps = Some(nalu.to_vec()),
                    _ => {}
                }

                (
                    NaluInfo {
                        codec: VideoCodec::H264,
                        nalu_type: h264_type,
                        type_name: name.to_string(),
                        is_keyframe: is_key,
                        is_slice,
                        length: nalu.len(),
                    },
                    is_slice,
                )
            }
        };

        if is_frame {
            self.frame_counter += 1;
            if info.is_keyframe {
                self.keyframe_count += 1;
                if self.current_gop > 0 {
                    self.last_gop_size = self.current_gop;
                }
                self.current_gop = 1;
                self.gop_cache.clear();
                if 4 + nalu.len() <= MAX_GOP_CACHE_BYTES {
                    self.gop_cache.extend_from_slice(&[0, 0, 0, 1]);
                    self.gop_cache.extend_from_slice(nalu);
                }
            } else {
                self.slice_count += 1;
                self.current_gop += 1;
                if !self.gop_cache.is_empty()
                    && self.gop_cache.len() + 4 + nalu.len() <= MAX_GOP_CACHE_BYTES
                {
                    self.gop_cache.extend_from_slice(&[0, 0, 0, 1]);
                    self.gop_cache.extend_from_slice(nalu);
                }
            }
        }

        self.last_nalu_desc = format!("{} ({} 字节)", info.type_name, info.length);
        *self.nalu_type_counts.entry(info.type_name.clone()).or_insert(0) += 1;

        info
    }
}

/// 探测 NALU 是 H.264 还是 H.265
pub fn detect_codec_from_nalu(nalu: &[u8]) -> VideoCodec {
    if nalu.len() < 2 {
        return VideoCodec::Unknown;
    }
    let b0 = nalu[0];
    let b1 = nalu[1];

    // forbidden_zero_bit 必须为 0
    if (b0 & 0x80) != 0 {
        return VideoCodec::Unknown;
    }

    // ── H.264 判定规则 ──
    let h264_type = b0 & 0x1F;
    let h264_ref = b0 & 0x60;

    // 1. H.264 SPS (type 7): ref_idc 必须非 0 (典型 0x67 或 0x27)
    if h264_type == 7 && h264_ref != 0 {
        return VideoCodec::H264;
    }

    // 2. H.264 IDR 关键帧 (type 5) 或 PPS (type 8): ref_idc 必须非 0
    if (h264_type == 5 || h264_type == 8) && h264_ref != 0 {
        return VideoCodec::H264;
    }

    // 3. H.264 参考帧切片 Slice (type 1): 典型 0x41 或 0x61
    if h264_type == 1 && h264_ref != 0 {
        return VideoCodec::H264;
    }

    // ── H.265 (HEVC) 判定规则 ──
    // HEVC NAL Header 为 2 字节：
    // b0 的 bit 1..6 为 nal_unit_type，bit 0 为 nuh_layer_id (基核通常为 0)
    // b1 的 bit 3..7 为 nuh_layer_id (基核为 0)，bit 0..2 为 nuh_temporal_id_plus1 (>= 1)
    let is_hevc_header_valid = (b0 & 0x01) == 0 && (b1 & 0xF8) == 0 && (b1 & 0x07) != 0;

    if is_hevc_header_valid {
        let h265_type = (b0 >> 1) & 0x3F;
        // 4. H.265 VPS (32 = 0x40)、SPS (33 = 0x42)、PPS (34 = 0x44)
        if h265_type == 32 || h265_type == 33 || h265_type == 34 {
            return VideoCodec::H265;
        }
        // 5. H.265 IDR 关键帧 (19 = 0x26, 20 = 0x28)
        if h265_type == 19 || h265_type == 20 || h265_type == 21 {
            return VideoCodec::H265;
        }
        // 6. H.265 常见预测切片 TRAIL_N (0 = 0x00) 或 TRAIL_R (1 = 0x02)
        if h265_type == 0 || h265_type == 1 {
            return VideoCodec::H265;
        }
    }

    VideoCodec::Unknown
}

// ─────────────────────────────────────────────────────────────────────────────
// 基础 Exp-Golomb 位读取器与防伪码消除
// ─────────────────────────────────────────────────────────────────────────────

/// 去除 Annex-B 0x000003 防竞争/防伪字节
fn remove_emulation_prevention_bytes(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if i + 2 < data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 3 {
            out.push(data[i]);
            out.push(data[i + 1]);
            i += 3; // 跳过 0x03
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u8> {
        let byte_idx = self.bit_pos / 8;
        let bit_idx = 7 - (self.bit_pos % 8);
        if byte_idx >= self.data.len() {
            return None;
        }
        self.bit_pos += 1;
        Some((self.data[byte_idx] >> bit_idx) & 1)
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | (self.read_bit()? as u32);
        }
        Some(val)
    }

    /// 无符号指数哥伦布编码 (ue)
    fn read_ue(&mut self) -> Option<u32> {
        let mut leading_zeros = 0;
        while self.read_bit()? == 0 {
            leading_zeros += 1;
            if leading_zeros > 31 {
                return None;
            }
        }
        if leading_zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(leading_zeros)?;
        let val = ((1u64 << leading_zeros) - 1) + (suffix as u64);
        u32::try_from(val).ok()
    }

    /// 有符号指数哥伦布编码 (se)
    fn read_se(&mut self) -> Option<i32> {
        let ue = self.read_ue()?;
        if ue % 2 == 1 {
            Some(((ue + 1) / 2) as i32)
        } else {
            Some(-((ue / 2) as i32))
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// H.264 SPS 解析器
// ─────────────────────────────────────────────────────────────────────────────

pub fn parse_h264_sps(nalu: &[u8]) -> Option<StreamResolution> {
    if nalu.len() < 4 {
        return None;
    }
    // 去除 1 字节 NAL Header 并移除防伪码
    let unescaped = remove_emulation_prevention_bytes(&nalu[1..]);
    let mut reader = BitReader::new(&unescaped);

    let profile_idc = reader.read_bits(8)?;
    let _constraint_flags = reader.read_bits(8)?;
    let level_idc = reader.read_bits(8)?;
    let _sps_id = reader.read_ue()?;

    let high_profiles = [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134];
    if high_profiles.contains(&profile_idc) {
        let chroma_format_idc = reader.read_ue()?;
        if chroma_format_idc == 3 {
            let _separate_colour_plane = reader.read_bit()?;
        }
        let _bit_depth_luma_minus8 = reader.read_ue()?;
        let _bit_depth_chroma_minus8 = reader.read_ue()?;
        let _qpprime_y_zero_transform = reader.read_bit()?;
        let seq_scaling_matrix_present = reader.read_bit()?;
        if seq_scaling_matrix_present == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for _ in 0..count {
                let seq_scaling_list_present = reader.read_bit()?;
                if seq_scaling_list_present == 1 {
                    // skip scaling list
                    let mut last_scale = 8i32;
                    let mut next_scale = 8i32;
                    for _ in 0..16 {
                        if next_scale != 0 {
                            let delta = reader.read_se()?;
                            next_scale = (last_scale + delta + 256) % 256;
                        }
                        last_scale = if next_scale == 0 { last_scale } else { next_scale };
                    }
                }
            }
        }
    }

    let _log2_max_frame_num_minus4 = reader.read_ue()?;
    let pic_order_cnt_type = reader.read_ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_pic_order_cnt_lsb_minus4 = reader.read_ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero = reader.read_bit()?;
        let _offset_for_non_ref = reader.read_se()?;
        let _offset_for_top_to_bottom = reader.read_se()?;
        let num_ref_frames_in_cycle = reader.read_ue()?;
        for _ in 0..num_ref_frames_in_cycle {
            let _ = reader.read_se()?;
        }
    }

    let _max_num_ref_frames = reader.read_ue()?;
    let _gaps_in_frame_num_allowed = reader.read_bit()?;
    let pic_width_in_mbs_minus1 = reader.read_ue()?;
    let pic_height_in_map_units_minus1 = reader.read_ue()?;
    let frame_mbs_only_flag = reader.read_bit()?;
    if frame_mbs_only_flag == 0 {
        let _mb_adaptive_frame_field = reader.read_bit()?;
    }
    let _direct_8x8_inference = reader.read_bit()?;
    let frame_cropping_flag = reader.read_bit()?;

    let mut crop_left = 0;
    let mut crop_right = 0;
    let mut crop_top = 0;
    let mut crop_bottom = 0;
    if frame_cropping_flag == 1 {
        crop_left = reader.read_ue()?;
        crop_right = reader.read_ue()?;
        crop_top = reader.read_ue()?;
        crop_bottom = reader.read_ue()?;
    }

    let crop_x = crop_left.checked_add(crop_right)?.checked_mul(2)?;
    let crop_y = crop_top.checked_add(crop_bottom)?.checked_mul(2)?;
    let width = pic_width_in_mbs_minus1
        .checked_add(1)?
        .checked_mul(16)?
        .checked_sub(crop_x)?;
    let height = (2u32)
        .checked_sub(frame_mbs_only_flag as u32)?
        .checked_mul(pic_height_in_map_units_minus1.checked_add(1)?)?
        .checked_mul(16)?
        .checked_sub(crop_y)?;
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }

    let profile_name = match profile_idc {
        66 => "Baseline",
        77 => "Main",
        100 => "High",
        110 => "High 10",
        _ => "Unknown",
    };

    Some(StreamResolution {
        width,
        height,
        profile: format!("{} ({})", profile_name, profile_idc),
        level: format!("{:.1}", level_idc as f64 / 10.0),
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// H.265 SPS 解析器
// ─────────────────────────────────────────────────────────────────────────────

pub fn parse_h265_sps(nalu: &[u8]) -> Option<StreamResolution> {
    if nalu.len() < 5 {
        return None;
    }
    // H.265 NAL Header 为 2 字节
    let unescaped = remove_emulation_prevention_bytes(&nalu[2..]);
    let mut reader = BitReader::new(&unescaped);

    let _sps_video_param_set_id = reader.read_bits(4)?;
    let sps_max_sub_layers_minus1 = reader.read_bits(3)?;
    let _sps_temporal_id_nesting_flag = reader.read_bit()?;

    // profile_tier_level
    let _general_profile_space = reader.read_bits(2)?;
    let _general_tier_flag = reader.read_bit()?;
    let general_profile_idc = reader.read_bits(5)?;
    let _profile_flags = reader.read_bits(32)?;
    let _reserved_flags = reader.read_bits(16)?;
    let general_level_idc = reader.read_bits(8)?;

    let mut sub_layer_profile_present = Vec::new();
    let mut sub_layer_level_present = Vec::new();
    for _ in 0..sps_max_sub_layers_minus1 {
        sub_layer_profile_present.push(reader.read_bit()?);
        sub_layer_level_present.push(reader.read_bit()?);
    }
    if sps_max_sub_layers_minus1 > 0 {
        for _ in sps_max_sub_layers_minus1..8 {
            let _ = reader.read_bits(2)?;
        }
    }
    for i in 0..sps_max_sub_layers_minus1 as usize {
        if sub_layer_profile_present[i] == 1 {
            let _ = reader.read_bits(32)?;
            let _ = reader.read_bits(32)?;
            let _ = reader.read_bits(24)?;
        }
        if sub_layer_level_present[i] == 1 {
            let _ = reader.read_bits(8)?;
        }
    }

    let _sps_seq_parameter_set_id = reader.read_ue()?;
    let chroma_format_idc = reader.read_ue()?;
    if chroma_format_idc == 3 {
        let _separate_colour_plane = reader.read_bit()?;
    }

    let pic_width_in_luma_samples = reader.read_ue()?;
    let pic_height_in_luma_samples = reader.read_ue()?;
    let conformance_window_flag = reader.read_bit()?;

    let mut conf_win_left = 0;
    let mut conf_win_right = 0;
    let mut conf_win_top = 0;
    let mut conf_win_bottom = 0;
    if conformance_window_flag == 1 {
        conf_win_left = reader.read_ue()?;
        conf_win_right = reader.read_ue()?;
        conf_win_top = reader.read_ue()?;
        conf_win_bottom = reader.read_ue()?;
    }

    let crop_x = conf_win_left.checked_add(conf_win_right)?.checked_mul(2)?;
    let crop_y = conf_win_top.checked_add(conf_win_bottom)?.checked_mul(2)?;
    let width = pic_width_in_luma_samples.checked_sub(crop_x)?;
    let height = pic_height_in_luma_samples.checked_sub(crop_y)?;
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }

    let profile_name = match general_profile_idc {
        1 => "Main",
        2 => "Main 10",
        3 => "Main Still Picture",
        _ => "HEVC Profile",
    };

    Some(StreamResolution {
        width,
        height,
        profile: format!("{} ({})", profile_name, general_profile_idc),
        level: format!("{:.1}", general_level_idc as f64 / 30.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_h264_sps() {
        // H.264 SPS NALU starting with 0x67 (nal_unit_type = 7)
        let nalu = [0x67, 0x42, 0x00, 0x1e, 0x96, 0x54, 0x05, 0x01, 0xe9, 0x7b, 0xdf];
        let codec = detect_codec_from_nalu(&nalu);
        assert_eq!(codec, VideoCodec::H264);
    }

    #[test]
    fn test_detect_h264_p_frame_not_hevc() {
        // 关键防回归测试：0x41 是典型的 H.264 P 帧 (ref_idc=2, type=1)
        // 绝对不能误判为 H.265 VPS (因为 0x41 >> 1 == 32)
        let nalu = [0x41, 0x9a, 0x22, 0x33, 0x44];
        let codec = detect_codec_from_nalu(&nalu);
        assert_eq!(codec, VideoCodec::H264);
    }

    #[test]
    fn test_detect_h264_idr() {
        let nalu = [0x65, 0x88, 0x80, 0x40, 0x00];
        let codec = detect_codec_from_nalu(&nalu);
        assert_eq!(codec, VideoCodec::H264);
    }

    #[test]
    fn test_detect_h265_vps() {
        // H.265 VPS NALU starting with 0x40 (nal_unit_type = 32)
        let nalu = [0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60];
        let codec = detect_codec_from_nalu(&nalu);
        assert_eq!(codec, VideoCodec::H265);
    }

    #[test]
    fn test_detect_h265_trail_slice() {
        // H.265 TRAIL_R P帧: 0x02, 0x01
        let nalu = [0x02, 0x01, 0xd0, 0x11, 0x22];
        let codec = detect_codec_from_nalu(&nalu);
        assert_eq!(codec, VideoCodec::H265);
    }

    #[test]
    fn test_parse_h264_sps_1080p() {
        // 标准 1080p H.264 SPS (High profile, Level 4.0, 1920x1080)
        let sps_nalu = [
            0x67, 0x64, 0x00, 0x28, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0x84,
        ];
        let res = parse_h264_sps(&sps_nalu);
        assert!(res.is_some());
        let r = res.unwrap();
        assert_eq!(r.width, 1920);
        assert_eq!(r.height, 1080);
    }

    #[test]
    fn test_stream_analyzer_feed() {
        let mut analyzer = NaluStreamAnalyzer::new();
        // 包含起始码的 H.264 SPS 和 PPS
        let mut stream = vec![0x00, 0x00, 0x00, 0x01];
        stream.extend_from_slice(&[0x67, 0x64, 0x00, 0x28, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0x84]);
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0]);
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]); // 结尾起始码

        let nalus = analyzer.feed_data(&stream);
        assert!(!nalus.is_empty());
        assert_eq!(analyzer.codec, VideoCodec::H264);
        assert!(analyzer.resolution.is_some());
    }

    #[test]
    fn test_stream_analyzer_fragmented_start_codes() {
        let mut analyzer = NaluStreamAnalyzer::new();
        let mut stream = vec![0x00, 0x00, 0x00, 0x01];
        stream.extend_from_slice(&[0x67, 0x64, 0x00, 0x28, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0x84]);
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0]);
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0x65, 0x88, 0x80]);
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);

        let mut all_nalus = Vec::new();
        // 按 1 字节逐个投递，覆盖所有跨分片起始码边界
        for b in &stream {
            all_nalus.extend(analyzer.feed_data(&[*b]));
        }
        assert_eq!(all_nalus.len(), 3);
        assert_eq!(all_nalus[0].nalu_type, 7);
        assert_eq!(all_nalus[1].nalu_type, 8);
        assert_eq!(all_nalus[2].nalu_type, 5);
        assert_eq!(analyzer.codec, VideoCodec::H264);
    }

    #[test]
    fn test_bit_reader_ue_overflow_guard() {
        // 32 个前导 0 后接 1，必须返回 None 而不是位移溢出 panic
        let data = [0u8, 0u8, 0u8, 0u8, 0x80, 0x00, 0x00, 0x00, 0x00];
        let mut reader = BitReader::new(&data);
        assert_eq!(reader.read_ue(), None);
    }

    #[test]
    fn test_parse_sps_malformed_cropping_no_panic() {
        // 构造畸形 H.264 SPS（极小宽高 + 异常大裁剪参数）不应 panic
        let bad_h264_sps = [
            0x67, 0x42, 0x00, 0x1e, // profile/flags/level
            0x80, // sps_id=0, log2_max_frame_num=0, ...
            0x01, 0x01, 0x01, 0x01, 0x01,
        ];
        assert!(parse_h264_sps(&bad_h264_sps).is_none());

        // 构造畸形 H.265 SPS 不应 panic
        let bad_h265_sps = [0x42, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert!(parse_h265_sps(&bad_h265_sps).is_none());
    }

    #[test]
    fn test_gop_cache_builds_bootstrap_from_latest_idr() {
        let mut analyzer = NaluStreamAnalyzer::new();
        let mut stream = Vec::new();
        // SPS -> PPS -> IDR1 -> P1 -> IDR2 -> P2 -> trailing start code
        let sps = [0x67, 0x64, 0x00, 0x28];
        let pps = [0x68, 0xEB, 0xE3, 0xCB];
        let idr1 = [0x65, 0x11, 0x11];
        let p1 = [0x41, 0x22, 0x22];
        let idr2 = [0x65, 0x33, 0x33];
        let p2 = [0x41, 0x44, 0x44];
        for n in [
            &sps[..],
            &pps[..],
            &idr1[..],
            &p1[..],
            &idr2[..],
            &p2[..],
        ] {
            stream.extend_from_slice(&[0, 0, 0, 1]);
            stream.extend_from_slice(n);
        }
        stream.extend_from_slice(&[0, 0, 0, 1]);

        let _ = analyzer.feed_data(&stream);
        let bootstrap = analyzer.build_bootstrap_annexb();

        // 应包含 SPS + PPS + 最新 IDR2 + P2，且丢弃过期旧 IDR1 / P1
        let mut expected = Vec::new();
        for n in [&sps[..], &pps[..], &idr2[..], &p2[..]] {
            expected.extend_from_slice(&[0, 0, 0, 1]);
            expected.extend_from_slice(n);
        }
        assert_eq!(bootstrap, expected);
    }
}
