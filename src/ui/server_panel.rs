//! 右侧面板：链路二业务服务端视图 (三通道管理、单播/广播分发、实时画面监控、业务指令)

use std::time::{Duration, Instant};

use super::chibi_assets::{ChibiAssets, ChibiIcon};
use super::monitor_view::{self, DisplayMode, MonitorTextureCache};
use super::theme::{self, ThemePalette};
use crate::server::{OnlineDeviceInfo, SendMode, TcpServerController};

/// 服务参数配置弹窗标签页
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ParamsTab {
    #[default]
    Stream,
    Ftp,
    Http,
    Ota,
}

impl ParamsTab {
    fn all() -> [ParamsTab; 4] {
        [
            ParamsTab::Stream,
            ParamsTab::Ftp,
            ParamsTab::Http,
            ParamsTab::Ota,
        ]
    }

    fn label(self) -> &'static str {
        match self {
            ParamsTab::Stream => "流媒体",
            ParamsTab::Ftp => "FTP 服务",
            ParamsTab::Http => "HTTP 上传",
            ParamsTab::Ota => "OTA 升级",
        }
    }
}

/// 业务面板交互状态（OTA 二次确认 + 服务参数配置弹窗）
#[derive(Debug, Default)]
pub struct ServerPanelState {
    pub confirm_ftp_ota_until: Option<Instant>,
    pub confirm_http_ota_until: Option<Instant>,
    pub params_window_open: bool,
    pub params_tab: ParamsTab,
}

pub fn render(
    ui: &mut egui::Ui,
    server: &mut TcpServerController,
    cache: &mut MonitorTextureCache,
    state: &mut ServerPanelState,
    p: &ThemePalette,
    chibi: Option<&ChibiAssets>,
) {
    let icon = |k: ChibiIcon| chibi.and_then(|a| a.icon(k));
    ui.vertical(|ui| {
        ui.label(
            egui::RichText::new("链路二：业务控制中心 (三通道 Server)")
                .size(16.0)
                .strong()
                .color(p.text_primary),
        );
        ui.label(
            egui::RichText::new(
                "协同管理：控制通道 (PORT)、识别图片通道 (PORT+1)、视频裸流通道 (PORT+2)",
            )
            .size(11.5)
            .color(p.text_muted),
        );
        ui.add_space(6.0);

        let online_devices = server.online_devices();
        let clients: Vec<std::net::SocketAddr> = online_devices.iter().map(|d| d.addr).collect();
        let has_clients = !online_devices.is_empty();
        let can_operate = server.is_running() && has_clients;

        // ── 统一 60:40 栅格几何：上下两排共用一条笔直垂直中轴线（监控区更宽敞） ──
        let avail_w = ui.available_width();
        let col_gap = 10.0;
        let left_col_w = ((avail_w - col_gap) * 0.60).max(360.0);
        let right_col_w = (avail_w - col_gap - left_col_w).max(260.0);
        let top_card_min_h = 98.0;

        // ── 顶部两张等高卡片：【监听服务控制】 + 【心跳保活与设备遥测】 ──
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = col_gap;

            // 左卡片：监听服务
            ui.allocate_ui_with_layout(
                egui::vec2(left_col_w, top_card_min_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(left_col_w);
                    theme::card_with_min_height(ui, p, top_card_min_h, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            theme::card_title(ui, p, "服务端三通道监听");
                            if !server.is_running() {
                                if ui
                                    .add(theme::primary_button(
                                        p,
                                        icon(ChibiIcon::Play),
                                        if chibi.is_some() {
                                            "启动全部服务"
                                        } else {
                                            "▶ 启动全部服务"
                                        },
                                    ))
                                    .clicked()
                                {
                                    server.start();
                                }
                            } else if ui
                                .add(theme::danger_button(
                                    p,
                                    icon(ChibiIcon::Stop),
                                    if chibi.is_some() {
                                        "停止全部服务"
                                    } else {
                                        "⏹ 停止全部服务"
                                    },
                                    false,
                                ))
                                .clicked()
                            {
                                server.stop();
                            }
                        });

                        ui.horizontal_wrapped(|ui| {
                            ui.label(egui::RichText::new("基准端口:").color(p.text_muted));
                            ui.add_enabled(
                                !server.is_running(),
                                egui::TextEdit::singleline(&mut server.listen_port)
                                    .desired_width(60.0),
                            );

                            if server.is_running() {
                                let base_port: u16 =
                                    server.listen_port.trim().parse().unwrap_or(9000);
                                ui.label(
                                    egui::RichText::new(format!(
                                        "● {}(控)  {}(图)  {}(视)",
                                        base_port,
                                        base_port + 1,
                                        base_port + 2
                                    ))
                                    .monospace()
                                    .color(p.success)
                                    .size(11.5),
                                );
                                ui.label(
                                    egui::RichText::new(format!("({} 台在线)", clients.len()))
                                        .color(if clients.is_empty() {
                                            p.warning
                                        } else {
                                            p.info
                                        })
                                        .strong()
                                        .size(11.5),
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new("○ 未运行")
                                        .color(p.text_muted)
                                        .size(11.5),
                                );
                            }
                        });

                        if server.is_running() {
                            render_online_device_list(ui, server, &online_devices, p);
                        }
                    });
                },
            );

            // 右卡片：心跳保活与遥测（间隔可调 3..=40s + 胶囊徽标）
            ui.allocate_ui_with_layout(
                egui::vec2(right_col_w, top_card_min_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(right_col_w);
                    theme::card_with_min_height(ui, p, top_card_min_h, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            theme::card_title(ui, p, "链路心跳维持");
                            ui.checkbox(&mut server.auto_heartbeat, "自动");
                            ui.add(
                                egui::DragValue::new(&mut server.heartbeat_interval_secs)
                                    .clamp_range(3..=40)
                                    .suffix("s"),
                            );
                            if ui
                                .add_enabled(can_operate, egui::Button::new("立即广播"))
                                .clicked()
                            {
                                server.send_heartbeat();
                            }
                        });

                        ui.horizontal_wrapped(|ui| {
                            let status_text = if !server.is_running() {
                                egui::RichText::new("○ 未运行").color(p.text_muted).size(11.5)
                            } else if !has_clients {
                                egui::RichText::new("● 等待设备连入")
                                    .color(p.warning)
                                    .size(11.5)
                            } else if server.heartbeat_recv_count > 0 {
                                egui::RichText::new("● 心跳活跃")
                                    .color(p.success)
                                    .size(11.5)
                            } else {
                                egui::RichText::new("● 等待应答")
                                    .color(p.warning)
                                    .size(11.5)
                            };
                            ui.label(status_text);

                            theme::metric_pill(
                                ui,
                                p,
                                "发/收",
                                &format!(
                                    "{}/{}",
                                    server.heartbeat_sent_count, server.heartbeat_recv_count
                                ),
                                p.text_primary,
                            );

                            if let Some(focused) = server.focused_device() {
                                if let Some(rtt) = focused.last_rtt_ms {
                                    theme::metric_pill(
                                        ui,
                                        p,
                                        "RTT",
                                        &format!("{}ms", rtt),
                                        p.info,
                                    );
                                }
                                if online_devices.len() > 1 {
                                    ui.label(
                                        egui::RichText::new(format!("遥测: {}", focused.addr.ip()))
                                            .monospace()
                                            .size(10.5)
                                            .color(p.text_muted),
                                    );
                                }
                            } else if let Some(rtt) = server.last_heartbeat_rtt_ms {
                                theme::metric_pill(
                                    ui,
                                    p,
                                    "RTT",
                                    &format!("{}ms", rtt),
                                    p.info,
                                );
                            }
                        });

                        let focused_hb = server
                            .focused_device()
                            .and_then(|d| d.heartbeat_info);
                        if let Some(ref info) = focused_hb {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(5.0, 4.0);
                                let tf_str = if info.tf_status == 0 {
                                    format!(
                                        "{:.1}/{:.1}G",
                                        info.tf_size_free_kb as f64 / 1024.0 / 1024.0,
                                        info.tf_size_total_kb as f64 / 1024.0 / 1024.0
                                    )
                                } else {
                                    "故障".to_string()
                                };
                                let tf_color = if info.tf_status == 0 {
                                    p.success
                                } else {
                                    p.danger
                                };
                                theme::metric_pill(ui, p, "TF", &tf_str, tf_color);
                                theme::metric_pill(
                                    ui,
                                    p,
                                    "待传",
                                    &info.remain_file.to_string(),
                                    p.text_primary,
                                );
                                theme::metric_pill(
                                    ui,
                                    p,
                                    "ADC",
                                    &format!("{}mV", info.mcu_adc_value),
                                    p.text_primary,
                                );
                                theme::metric_pill(
                                    ui,
                                    p,
                                    "4G",
                                    &info.mcu_gprs_signal.to_string(),
                                    p.info,
                                );
                                let lock_str = if info.mcu_lock_state == 0x31 {
                                    "施封"
                                } else {
                                    "解封"
                                };
                                theme::metric_pill(ui, p, "锁", lock_str, p.accent);
                                let (cam_str, cam_color) = if info.camera_status == 0 {
                                    ("正常", p.success)
                                } else {
                                    ("故障", p.warning)
                                };
                                theme::metric_pill(ui, p, "镜头", cam_str, cam_color);
                            });
                        }
                    });
                },
            );
        });

        ui.add_space(8.0);

        // ── 中部主体：与顶部严格对齐的 55:45 双列 ──
        let avail_h = ui.available_height().max(260.0);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = col_gap;

            // 左列：实时画面监控、车牌识别卡片、NALU 分析面板与录像推流控制
            ui.allocate_ui_with_layout(
                egui::vec2(left_col_w, avail_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(left_col_w);
                    ui.push_id("sub_monitor_col", |ui| {
                        egui::ScrollArea::vertical()
                            .id_source("monitor_col_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                monitor_view::render(ui, server, cache, p, chibi);
                            });
                    });
                },
            );

            // 右列：业务控制指令区（独立滚动，滚动指令不影响左侧视频视窗）
            ui.allocate_ui_with_layout(
                egui::vec2(right_col_w, avail_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(right_col_w);
                    ui.push_id("sub_control_col", |ui| {
                        egui::ScrollArea::vertical()
                            .id_source("server_cmd_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                render_command_controls(
                                    ui,
                                    server,
                                    cache,
                                    &online_devices,
                                    can_operate,
                                    state,
                                    p,
                                    chibi,
                                );
                            });
                    });
                },
            );
        });
    });
}

fn render_command_controls(
    ui: &mut egui::Ui,
    server: &mut TcpServerController,
    cache: &mut MonitorTextureCache,
    online_devices: &[OnlineDeviceInfo],
    can_operate: bool,
    state: &mut ServerPanelState,
    p: &ThemePalette,
    chibi: Option<&ChibiAssets>,
) {
    let icon = |k: ChibiIcon| chibi.and_then(|a| a.icon(k));
    // 1. 控制指令分发目标
    theme::card(ui, p, |ui| {
        ui.horizontal(|ui| {
            theme::card_title(ui, p, "控制指令分发目标");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if state.params_window_open {
                    "关闭参数"
                } else {
                    "服务参数"
                };
                if ui
                    .add(egui::Button::new(label).small())
                    .on_hover_text("打开独立窗口配置 RTMP / GB28181 / FTP / HTTP / OTA 地址与账密")
                    .clicked()
                {
                    state.params_window_open = !state.params_window_open;
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut server.send_mode, SendMode::Broadcast, "广播模式 (全发)");
            ui.radio_value(&mut server.send_mode, SendMode::Unicast, "单播模式 (指定IP)");
        });
        if server.send_mode == SendMode::Unicast {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("目标客户端:").color(p.text_muted));
                let current_text = match server.selected_client {
                    Some(addr) => addr.to_string(),
                    None => {
                        if online_devices.is_empty() {
                            "(当前无设备接入)".to_string()
                        } else {
                            "(请选择目标设备)".to_string()
                        }
                    }
                };
                egui::ComboBox::from_id_source("unicast_target_combo")
                    .selected_text(current_text)
                    .show_ui(ui, |ui| {
                        for dev in online_devices {
                            ui.selectable_value(
                                &mut server.selected_client,
                                Some(dev.addr),
                                dev.addr.to_string(),
                            );
                        }
                    });
            });
        } else if !online_devices.is_empty() {
            let ips = online_devices
                .iter()
                .map(|d| d.addr.ip().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let target_lbl = if online_devices.len() > 3 {
                format!("当前目标: 全部 {} 台在线设备", online_devices.len())
            } else {
                format!("当前目标: {}", ips)
            };
            ui.label(
                egui::RichText::new(target_lbl)
                    .monospace()
                    .size(11.0)
                    .color(p.text_muted),
            )
            .on_hover_text(&ips);
            if online_devices.len() > 1 {
                if let Some(focused) = server.focused_device() {
                    ui.label(
                        egui::RichText::new(format!(
                            "焦点设备: {}（遥测 / RTMP / 单播均作用于此）",
                            focused.addr.ip()
                        ))
                        .size(10.5)
                        .color(p.info),
                    );
                }
            }
        }
    });

    ui.add_space(6.0);

    // 2. 视频与流媒体（长参数已收纳至「服务参数」弹窗，悬停可预览）
    theme::card(ui, p, |ui| {
        theme::card_title(ui, p, "视频与流媒体");
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(
                        p,
                        icon(ChibiIcon::Play),
                        if chibi.is_some() { "开启 RTMP" } else { "▶ 开启 RTMP" },
                    ),
                )
                .on_hover_text(format!("RTMP: {}", server.rtmp_url))
                .clicked()
            {
                server.cmd_start_rtmp();
                if server.rtmp_auto_pull {
                    cache.display_mode = DisplayMode::Rtmp;
                }
            }
            if ui
                .add_enabled(
                    can_operate || server.rtmp_pulling,
                    theme::icon_button(
                        p,
                        icon(ChibiIcon::Stop),
                        if chibi.is_some() { "停止 RTMP" } else { "⏹ 停止 RTMP" },
                    ),
                )
                .clicked()
            {
                server.cmd_stop_rtmp();
                if cache.display_mode == DisplayMode::Rtmp {
                    cache.display_mode = DisplayMode::LiveVideo;
                }
            }
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(
                        p,
                        icon(ChibiIcon::Play),
                        if chibi.is_some() {
                            "开启 GB28181"
                        } else {
                            "▶ 开启 GB28181"
                        },
                    ),
                )
                .on_hover_text(format!("GB28181: {}", server.gb28181_cfg))
                .clicked()
            {
                server.cmd_start_gb();
            }
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(
                        p,
                        icon(ChibiIcon::Stop),
                        if chibi.is_some() {
                            "关闭 GB28181"
                        } else {
                            "⏹ 关闭 GB28181"
                        },
                    ),
                )
                .clicked()
            {
                server.cmd_stop_gb();
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut server.rtmp_auto_pull, "本机拉流预览")
                .on_hover_text("开启 RTMP 时同时用本机 ffmpeg 拉流预览（多设备广播自动区分流名）");
            let rtmp_cnt = server.active_rtmp_count();
            if rtmp_cnt > 1 {
                ui.label(
                    egui::RichText::new(format!("● 本机拉流中 ({} 路)", rtmp_cnt))
                        .size(11.0)
                        .color(p.success),
                );
            } else if server.rtmp_pulling {
                let (txt, clr) = if server.rtmp_connected {
                    ("● 本机拉流中", p.success)
                } else {
                    ("● 拉流连接中...", p.warning)
                };
                let resp = ui.label(egui::RichText::new(txt).size(11.0).color(clr));
                if let Some(ref err) = server.rtmp_last_error {
                    resp.on_hover_text(format!("最近状态: {}", err));
                }
            }
        });
    });

    ui.add_space(6.0);

    // 3. 远程抓拍、录像与 AI 检测
    theme::card(ui, p, |ui| {
        theme::card_title(ui, p, "远程抓拍、录像与 AI");
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(p, icon(ChibiIcon::Camera), "远程抓图 (FTP)"),
                )
                .on_hover_text(format!("FTP抓图: {}", server.ftp_pic_cfg))
                .clicked()
            {
                server.cmd_capture_picture();
            }
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(p, icon(ChibiIcon::Video), "远程录像 (FTP)"),
                )
                .on_hover_text(format!("FTP录像: {}", server.ftp_video_cfg))
                .clicked()
            {
                server.cmd_capture_video();
            }
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(
                        p,
                        icon(ChibiIcon::Play),
                        if chibi.is_some() { "开启TF录像" } else { "▶ 开启TF录像" },
                    ),
                )
                .clicked()
            {
                server.cmd_start_record();
            }
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(
                        p,
                        icon(ChibiIcon::Stop),
                        if chibi.is_some() { "停止TF录像" } else { "⏹ 停止TF录像" },
                    ),
                )
                .clicked()
            {
                server.cmd_stop_record();
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(p, icon(ChibiIcon::Camera), "HTTP 抓图"),
                )
                .on_hover_text(format!("HTTP: {}", server.http_upload_url))
                .clicked()
            {
                server.cmd_http_capture_jpg();
            }
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(p, icon(ChibiIcon::Video), "HTTP 拍视频"),
                )
                .on_hover_text(format!("HTTP: {}", server.http_upload_url))
                .clicked()
            {
                server.cmd_http_capture_video();
            }
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(
                        p,
                        icon(ChibiIcon::Ai),
                        if chibi.is_some() { "开启 AI" } else { "▶ 开启 AI" },
                    ),
                )
                .clicked()
            {
                server.cmd_start_ai();
            }
            if ui
                .add_enabled(
                    can_operate,
                    theme::icon_button(
                        p,
                        icon(ChibiIcon::Stop),
                        if chibi.is_some() { "关闭 AI" } else { "⏹ 关闭 AI" },
                    ),
                )
                .clicked()
            {
                server.cmd_stop_ai();
            }
        });
    });

    ui.add_space(6.0);

    // 4. OTA 固件升级与系统维护（含 5 秒二次确认）
    theme::card(ui, p, |ui| {
        theme::card_title(ui, p, "OTA 升级与维护");

        let ftp_armed = is_confirm_active(&mut state.confirm_ftp_ota_until, can_operate);
        let http_armed = is_confirm_active(&mut state.confirm_http_ota_until, can_operate);

        ui.horizontal_wrapped(|ui| {
            if ftp_armed {
                if ui
                    .add(theme::danger_button(
                        p,
                        icon(ChibiIcon::Reboot),
                        "确认 FTP OTA",
                        true,
                    ))
                    .clicked()
                {
                    server.cmd_ftp_ota();
                    state.confirm_ftp_ota_until = None;
                }
                if ui.button("取消").clicked() {
                    state.confirm_ftp_ota_until = None;
                }
            } else if ui
                .add_enabled(
                    can_operate,
                    theme::danger_button(p, icon(ChibiIcon::Reboot), "FTP OTA (Cmd 6)", false),
                )
                .on_hover_text(format!("FTP OTA: {}", server.ftp_ota_cfg))
                .clicked()
            {
                state.confirm_ftp_ota_until = Some(Instant::now() + Duration::from_secs(5));
                state.confirm_http_ota_until = None;
            }

            if http_armed {
                if ui
                    .add(theme::danger_button(
                        p,
                        icon(ChibiIcon::Reboot),
                        "确认 HTTP OTA",
                        true,
                    ))
                    .clicked()
                {
                    server.cmd_http_ota();
                    state.confirm_http_ota_until = None;
                }
                if ui.button("取消").clicked() {
                    state.confirm_http_ota_until = None;
                }
            } else if ui
                .add_enabled(
                    can_operate,
                    theme::danger_button(p, icon(ChibiIcon::Reboot), "HTTP OTA (Cmd 14)", false),
                )
                .on_hover_text(format!("HTTP OTA: {}", server.http_ota_cfg))
                .clicked()
            {
                state.confirm_http_ota_until = Some(Instant::now() + Duration::from_secs(5));
                state.confirm_ftp_ota_until = None;
            }

            if ui
                .add_enabled(can_operate, egui::Button::new("查询固件版本"))
                .clicked()
            {
                server.cmd_query_version();
            }
        });

        let focused_dev = server.focused_device();
        let display_ver = focused_dev
            .as_ref()
            .and_then(|d| d.firmware_version.as_ref().map(|v| (Some(d.addr.ip()), v)))
            .or_else(|| server.last_reported_version.as_ref().map(|v| (None, v)));
        if let Some((ip_opt, ver)) = display_ver {
            ui.horizontal_wrapped(|ui| {
                let lbl = match ip_opt {
                    Some(ip) if online_devices.len() > 1 => format!("固件版本({}):", ip),
                    _ => "固件版本:".to_string(),
                };
                ui.label(egui::RichText::new(lbl).color(p.info).size(11.5));
                ui.label(
                    egui::RichText::new(ver)
                        .monospace()
                        .color(p.text_primary)
                        .size(11.5)
                        .strong(),
                );
            });
        }

        let display_ota = focused_dev
            .as_ref()
            .and_then(|d| d.last_ota_status.as_ref().map(|s| (Some(d.addr.ip()), s)))
            .or_else(|| server.last_ota_status.as_ref().map(|s| (None, s)));
        if let Some((ip_opt, status)) = display_ota {
            ui.horizontal_wrapped(|ui| {
                let lbl = match ip_opt {
                    Some(ip) if online_devices.len() > 1 => format!("OTA状态({}):", ip),
                    _ => "OTA状态:".to_string(),
                };
                ui.label(egui::RichText::new(lbl).color(p.warning).size(11.5));
                ui.label(
                    egui::RichText::new(status)
                        .color(p.text_secondary)
                        .size(11.5),
                );
            });
        }
    });
}

/// 独立「服务参数配置」弹窗（分类标签页 + 受限高度滚轮滚动 + 固定底部保存栏）
/// 返回 `true` 表示用户点击了「保存并关闭」，由调用方持久化到 `ipc_ui_config.json`。
pub fn render_params_window(
    ctx: &egui::Context,
    server: &mut TcpServerController,
    state: &mut ServerPanelState,
    p: &ThemePalette,
) -> bool {
    if !state.params_window_open {
        return false;
    }

    let mut open = state.params_window_open;
    let mut saved = false;
    let mut close_clicked = false;
    let screen_h = ctx.screen_rect().height();
    let max_win_h = (screen_h - 80.0).max(340.0);
    // 必须基于 screen_rect 给定有限最大高度，避免 Window 内 ScrollArea 撑破屏幕导致无法滚轮
    let scroll_max_h = (screen_h - 220.0).clamp(220.0, 420.0);

    egui::Window::new("服务参数配置")
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .constrain(true)
        .default_width(620.0)
        .min_width(480.0)
        .max_height(max_win_h)
        .show(ctx, |ui| {
            // 顶部标签栏
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for tab in ParamsTab::all() {
                    if ui
                        .selectable_label(state.params_tab == tab, tab.label())
                        .clicked()
                    {
                        state.params_tab = tab;
                    }
                }
            });
            ui.separator();

            egui::ScrollArea::vertical()
                .id_source(("service_params_modal_scroll", state.params_tab))
                .max_height(scroll_max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    match state.params_tab {
                        ParamsTab::Stream => {
                            theme::card(ui, p, |ui| {
                                theme::card_title(ui, p, "流媒体服务 (RTMP & GB28181)");
                                let field_w = (ui.available_width() - 96.0).max(200.0);
                                egui::Grid::new("params_grid_stream")
                                    .num_columns(2)
                                    .spacing([10.0, 6.0])
                                    .show(ui, |ui| {
                                        ui.label(
                                            egui::RichText::new("RTMP 参数").color(p.text_muted),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(&mut server.rtmp_url)
                                                .desired_width(field_w),
                                        );
                                        ui.end_row();

                                        ui.label(
                                            egui::RichText::new("GB28181 参数").color(p.text_muted),
                                        );
                                        ui.add(
                                            egui::TextEdit::multiline(&mut server.gb28181_cfg)
                                                .desired_rows(3)
                                                .desired_width(field_w),
                                        );
                                        ui.end_row();
                                    });
                                let pull_url = server.rtmp_pull_url();
                                if !pull_url.is_empty() {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "自动解析拉流地址: {}",
                                            pull_url
                                        ))
                                        .monospace()
                                        .size(10.5)
                                        .color(p.text_muted),
                                    );
                                }
                            });
                        }
                        ParamsTab::Ftp => {
                            theme::card(ui, p, |ui| {
                                theme::card_title(ui, p, "FTP 远程抓图服务");
                                edit_csv_fields(
                                    ui,
                                    "params_ftp_pic",
                                    p,
                                    &mut server.ftp_pic_cfg,
                                    &["服务器地址", "目录路径", "账号", "密码", "文件模板"],
                                );
                            });

                            ui.add_space(6.0);

                            theme::card(ui, p, |ui| {
                                theme::card_title(ui, p, "FTP 远程录像服务");
                                edit_csv_fields(
                                    ui,
                                    "params_ftp_video",
                                    p,
                                    &mut server.ftp_video_cfg,
                                    &[
                                        "服务器地址",
                                        "目录路径",
                                        "账号",
                                        "密码",
                                        "时长(秒)",
                                        "文件模板",
                                    ],
                                );
                            });
                        }
                        ParamsTab::Http => {
                            theme::card(ui, p, |ui| {
                                theme::card_title(ui, p, "HTTP 上传服务");
                                edit_csv_fields(
                                    ui,
                                    "params_http_upload",
                                    p,
                                    &mut server.http_upload_url,
                                    &["接口地址", "文件模板"],
                                );
                            });
                        }
                        ParamsTab::Ota => {
                            theme::card(ui, p, |ui| {
                                theme::card_title(ui, p, "FTP OTA 固件升级 (Cmd 6)");
                                edit_csv_fields(
                                    ui,
                                    "params_ftp_ota",
                                    p,
                                    &mut server.ftp_ota_cfg,
                                    &[
                                        "服务器地址",
                                        "目录路径",
                                        "账号",
                                        "密码",
                                        "模式",
                                        "固件包名",
                                    ],
                                );
                            });

                            ui.add_space(6.0);

                            theme::card(ui, p, |ui| {
                                theme::card_title(ui, p, "HTTP OTA 固件升级 (Cmd 14)");
                                edit_csv_fields(
                                    ui,
                                    "params_http_ota",
                                    p,
                                    &mut server.http_ota_cfg,
                                    &["接口地址", "模式", "固件路径"],
                                );
                            });
                        }
                    }
                });

            ui.separator();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("修改即时生效，点击「保存并关闭」写入配置文件")
                        .size(11.0)
                        .color(p.text_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        close_clicked = true;
                    }
                    if ui
                        .add(theme::primary_button(p, None, "保存并关闭"))
                        .clicked()
                    {
                        saved = true;
                        close_clicked = true;
                    }
                });
            });
        });

    state.params_window_open = open && !close_clicked;
    saved
}

fn split_csv_exact(raw: &str, expected: usize) -> Option<Vec<String>> {
    let parts: Vec<String> = raw.split(',').map(|s| s.to_string()).collect();
    if parts.len() == expected {
        Some(parts)
    } else {
        None
    }
}

fn join_csv_sanitized(parts: &[String]) -> String {
    parts
        .iter()
        .map(|s| s.replace(',', ""))
        .collect::<Vec<_>>()
        .join(",")
}

fn edit_csv_fields(
    ui: &mut egui::Ui,
    id_salt: &str,
    p: &ThemePalette,
    raw: &mut String,
    labels: &[&str],
) {
    let field_w = (ui.available_width() - 96.0).max(200.0);
    if let Some(mut parts) = split_csv_exact(raw, labels.len()) {
        let mut changed = false;
        egui::Grid::new(id_salt)
            .num_columns(2)
            .spacing([10.0, 5.0])
            .show(ui, |ui| {
                for (i, label) in labels.iter().enumerate() {
                    ui.label(egui::RichText::new(*label).color(p.text_muted));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut parts[i]).desired_width(field_w),
                    );
                    if resp.changed() {
                        changed = true;
                    }
                    ui.end_row();
                }
            });
        if changed {
            *raw = join_csv_sanitized(&parts);
        }
    } else {
        ui.add(
            egui::TextEdit::singleline(raw)
                .desired_width((ui.available_width() - 6.0).max(120.0)),
        );
    }

    ui.push_id(format!("{}_raw_hdr", id_salt), |ui| {
        egui::CollapsingHeader::new(
            egui::RichText::new("原始参数串")
                .size(11.0)
                .color(p.text_muted),
        )
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(raw)
                    .desired_width((ui.available_width() - 6.0).max(120.0)),
            );
        });
    });
}

fn is_confirm_active(slot: &mut Option<Instant>, can_operate: bool) -> bool {
    if !can_operate {
        *slot = None;
        return false;
    }
    match *slot {
        Some(t) if t > Instant::now() => true,
        _ => {
            *slot = None;
            false
        }
    }
}

fn format_duration_compact(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}", h, m, s)
    } else {
        format!("{:02}:{:02}", m, s)
    }
}

fn channel_chip(ui: &mut egui::Ui, p: &ThemePalette, label: &str, active: bool, active_color: egui::Color32) {
    let (bg, fg, border) = if active {
        (
            egui::Color32::from_rgba_unmultiplied(
                active_color.r(),
                active_color.g(),
                active_color.b(),
                34,
            ),
            active_color,
            active_color,
        )
    } else {
        (p.bg_card, p.text_muted, p.border)
    };
    egui::Frame::none()
        .fill(bg)
        .stroke(egui::Stroke::new(1.0, border))
        .rounding(egui::Rounding::same(4.0))
        .inner_margin(egui::Margin::symmetric(4.0, 1.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(label).size(10.0).strong().color(fg));
        });
}

fn render_online_device_list(
    ui: &mut egui::Ui,
    server: &mut TcpServerController,
    online_devices: &[OnlineDeviceInfo],
    p: &ThemePalette,
) {
    let file_peers = server.file_channel_clients();
    let video_peers = server.video_channel_clients();
    let mut copied_ip: Option<String> = None;
    let mut focus_ip: Option<std::net::IpAddr> = None;

    ui.add_space(2.0);
    if online_devices.is_empty() {
        ui.label(
            egui::RichText::new("等待设备接入控制通道...")
                .size(11.0)
                .color(p.text_muted),
        );
    } else {
        let cur_idx = server
            .selected_client
            .and_then(|sel| online_devices.iter().position(|d| d.addr == sel))
            .unwrap_or(0);
        let cur_dev = &online_devices[cur_idx];

        let mut tip_lines = vec![
            format!("地址: {}", cur_dev.addr),
            format!("在线时长: {}", format_duration_compact(cur_dev.connected_secs)),
            format!(
                "通道: 控制=在线 | 图片={} | 视频={}",
                if cur_dev.file_channel_online { "在线" } else { "离线" },
                if cur_dev.video_channel_online { "在线" } else { "离线" }
            ),
        ];
        if let Some(rtt) = cur_dev.last_rtt_ms {
            let ago = cur_dev
                .last_heartbeat_ago_secs
                .map(|s| format!("（{}s 前）", s))
                .unwrap_or_default();
            tip_lines.push(format!("最近心跳 RTT: {} ms{}", rtt, ago));
        }
        if let Some(ref ver) = cur_dev.firmware_version {
            tip_lines.push(format!("固件版本: {}", ver));
        }
        if let Some(ref hb) = cur_dev.heartbeat_info {
            tip_lines.push(hb.format_summary());
        }
        let hover_text = tip_lines.join("\n");

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(5.0, 2.0);
            ui.label(egui::RichText::new("在线设备:").size(11.0).color(p.text_muted));

            if online_devices.len() > 1 {
                let prev_idx = if cur_idx == 0 {
                    online_devices.len() - 1
                } else {
                    cur_idx - 1
                };
                if ui.small_button("◀").on_hover_text("上一台设备").clicked() {
                    focus_ip = Some(online_devices[prev_idx].addr.ip());
                }
            }

            let selected_text = egui::RichText::new(cur_dev.addr.to_string())
                .monospace()
                .size(11.5)
                .strong();
            egui::ComboBox::from_id_source("online_devices_combo")
                .width(196.0)
                .selected_text(selected_text)
                .show_ui(ui, |ui| {
                    for dev in online_devices {
                        let is_focused = server.selected_client == Some(dev.addr);
                        let ch_str = format!(
                            "[{}|{}|{}]",
                            "控",
                            if dev.file_channel_online { "图" } else { "-" },
                            if dev.video_channel_online { "视" } else { "-" }
                        );
                        let rtt_str = dev
                            .last_rtt_ms
                            .map(|r| format!("  {}ms", r))
                            .unwrap_or_default();
                        let ver_str = dev
                            .firmware_version
                            .as_ref()
                            .map(|v| format!("  {}", v))
                            .unwrap_or_default();
                        let row_label = format!(
                            "● {}  {}  {}{}{}",
                            dev.addr,
                            ch_str,
                            format_duration_compact(dev.connected_secs),
                            rtt_str,
                            ver_str
                        );
                        if ui
                            .selectable_label(
                                is_focused,
                                egui::RichText::new(row_label).monospace().size(11.0),
                            )
                            .clicked()
                        {
                            server.selected_client = Some(dev.addr);
                            focus_ip = Some(dev.addr.ip());
                        }
                    }
                })
                .response
                .on_hover_text(&hover_text);

            if online_devices.len() > 1 {
                let next_idx = (cur_idx + 1) % online_devices.len();
                if ui.small_button("▶").on_hover_text("下一台设备").clicked() {
                    focus_ip = Some(online_devices[next_idx].addr.ip());
                }
            }

            channel_chip(ui, p, "控", true, p.success);
            channel_chip(ui, p, "图", cur_dev.file_channel_online, p.success);
            channel_chip(ui, p, "视", cur_dev.video_channel_online, p.info);

            ui.label(
                egui::RichText::new(format_duration_compact(cur_dev.connected_secs))
                    .monospace()
                    .size(10.5)
                    .color(p.text_muted),
            )
            .on_hover_text(&hover_text);

            if let Some(rtt) = cur_dev.last_rtt_ms {
                ui.label(
                    egui::RichText::new(format!("{}ms", rtt))
                        .monospace()
                        .size(10.5)
                        .color(p.info),
                )
                .on_hover_text(&hover_text);
            }

            if let Some(ref ver) = cur_dev.firmware_version {
                ui.label(
                    egui::RichText::new(ver)
                        .monospace()
                        .size(10.5)
                        .color(p.accent),
                )
                .on_hover_text(&hover_text);
            }

            if ui
                .small_button("复制")
                .on_hover_text("复制当前焦点设备 IP")
                .clicked()
            {
                copied_ip = Some(cur_dev.addr.ip().to_string());
            }
        });
    }

    // 展示仅连入图片/视频通道但未连入控制通道的孤立连接
    let mut orphan_peers: Vec<String> = Vec::new();
    for fp in file_peers {
        if !online_devices.iter().any(|d| d.addr.ip() == fp.ip()) {
            orphan_peers.push(format!("图:{}", fp));
        }
    }
    for vp in video_peers {
        if !online_devices.iter().any(|d| d.addr.ip() == vp.ip()) {
            orphan_peers.push(format!("视:{}", vp));
        }
    }
    if !orphan_peers.is_empty() {
        let full_text = orphan_peers.join("  ");
        let display_text = if orphan_peers.len() > 2 {
            format!("其他通道连接: {} 条（悬停查看）", orphan_peers.len())
        } else {
            format!("其他通道连接: {}", full_text)
        };
        ui.label(
            egui::RichText::new(display_text)
                .monospace()
                .size(10.5)
                .color(p.text_muted),
        )
        .on_hover_text(full_text);
    }

    if let Some(ip) = focus_ip {
        server.focus_device_by_ip(ip);
    }
    if let Some(ip) = copied_ip {
        ui.output_mut(|o| o.copied_text = ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_csv_split_and_join_roundtrip() {
        let raw = "show.hhdlink.online:7271,/248ftp/20260222,test,hhd@123.com,P1_0001.jpg";
        let mut parts = split_csv_exact(raw, 5).expect("应按 5 字段精确切分");
        assert_eq!(parts[0], "show.hhdlink.online:7271");
        assert_eq!(parts[2], "test");
        assert_eq!(join_csv_sanitized(&parts), raw);

        // 字段内意外输入的逗号会被清除，避免破坏 CSV 位置
        parts[2] = "te,st".to_string();
        assert_eq!(
            join_csv_sanitized(&parts),
            "show.hhdlink.online:7271,/248ftp/20260222,test,hhd@123.com,P1_0001.jpg"
        );

        // 字段数不匹配时返回 None 以回退为原始输入框
        assert!(split_csv_exact("custom_single_value", 5).is_none());
    }
}
