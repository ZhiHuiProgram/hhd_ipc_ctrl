//! 左侧面板：链路一设备配置客户端视图

use std::net::{IpAddr, UdpSocket};
use std::time::{Duration, Instant};

use super::chibi_assets::{ChibiAssets, ChibiIcon};
use super::theme::{self, ThemePalette};
use crate::client::{ConfigClient, ConnectionStatus};
use crate::server::TcpServerController;

/// 左侧面板交互状态（高危操作二次确认）
#[derive(Debug, Default)]
pub struct ConfigPanelState {
    pub confirm_reboot_until: Option<Instant>,
}

/// 仅接受真实局域网私有 IPv4（自动排除 FlClash TUN 28.0.0.0/8、198.18.0.0/15、回环与链路本地）
fn is_preferred_lan_ipv4(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if o[0] == 28 || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) {
                return false;
            }
            v4.is_private() && !v4.is_loopback() && !v4.is_link_local()
        }
        IpAddr::V6(_) => false,
    }
}

fn probe_local_ip_toward(target: &str) -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect(target).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// 尝试获取本机面向目标设备网段的真实物理网卡局域网 IP（避开 FlClash TUN 28.0.0.1）
fn detect_local_ip(target_ip: &str, online_peer_ip: Option<IpAddr>) -> String {
    let mut candidates: Vec<String> = Vec::new();
    let t = target_ip.trim();
    if !t.is_empty() {
        candidates.push(format!("{}:9999", t));
    }
    if let Some(peer_ip) = online_peer_ip {
        candidates.push(format!("{}:8888", peer_ip));
    }
    candidates.extend([
        "192.168.30.254:80".to_string(),
        "192.168.1.1:80".to_string(),
        "192.168.0.1:80".to_string(),
        "10.0.0.1:80".to_string(),
    ]);

    for probe in &candidates {
        if let Some(ip) = probe_local_ip_toward(probe) {
            if is_preferred_lan_ipv4(ip) {
                return ip.to_string();
            }
        }
    }

    if let Some(ip) = probe_local_ip_toward("8.8.8.8:80") {
        if is_preferred_lan_ipv4(ip) {
            return ip.to_string();
        }
    }
    "192.168.30.1".to_string()
}

pub fn render(
    ui: &mut egui::Ui,
    client: &mut ConfigClient,
    server: &TcpServerController,
    state: &mut ConfigPanelState,
    p: &ThemePalette,
    chibi: Option<&ChibiAssets>,
) {
    let icon = |k: ChibiIcon| chibi.and_then(|a| a.icon(k));
    ui.vertical(|ui| {
        ui.label(
            egui::RichText::new("链路一：设备配置 (Client)")
                .size(16.0)
                .strong()
                .color(p.text_primary),
        );
        ui.label(
            egui::RichText::new("连接 IPC 端的 set_ip 配置守护进程")
                .size(11.5)
                .color(p.text_muted),
        );
        ui.add_space(6.0);

        // ── 目标连接配置 ──
        theme::card(ui, p, |ui| {
            theme::card_title(ui, p, "目标设备连接");
            let disconnected = client.status() == ConnectionStatus::Disconnected;
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("IP:").color(p.text_muted));
                let ip_w = (ui.available_width() - 102.0).max(100.0);
                ui.add_enabled(
                    disconnected,
                    egui::TextEdit::singleline(&mut client.target_ip).desired_width(ip_w),
                );
                ui.label(egui::RichText::new("端口:").color(p.text_muted));
                ui.add_enabled(
                    disconnected,
                    egui::TextEdit::singleline(&mut client.target_port).desired_width(54.0),
                );
            });

            ui.horizontal_wrapped(|ui| {
                match client.status() {
                    ConnectionStatus::Disconnected => {
                        if ui
                            .add(theme::primary_button(
                                p,
                                icon(ChibiIcon::Connect),
                                if chibi.is_some() { "连接设备" } else { "▶ 连接设备" },
                            ))
                            .clicked()
                        {
                            client.connect();
                        }
                    }
                    ConnectionStatus::Connecting => {
                        ui.add_enabled(false, egui::Button::new("● 连接中..."));
                    }
                    ConnectionStatus::Connected => {
                        if ui
                            .add(theme::danger_button(
                                p,
                                icon(ChibiIcon::Stop),
                                if chibi.is_some() { "断开连接" } else { "× 断开连接" },
                                false,
                            ))
                            .clicked()
                        {
                            client.disconnect();
                        }
                    }
                }

                let (color, txt) = match client.status() {
                    ConnectionStatus::Connected => (p.success, "● 已连接至 set_ip"),
                    ConnectionStatus::Connecting => (p.warning, "● 正在尝试连接..."),
                    ConnectionStatus::Disconnected => (p.danger, "○ 未连接"),
                };
                ui.label(egui::RichText::new(txt).color(color).size(12.0));
            });
        });

        ui.add_space(8.0);

        // ── 网络参数配置 (SET_IP) ──
        let is_connected = client.status() == ConnectionStatus::Connected;
        theme::card(ui, p, |ui| {
            theme::card_title(ui, p, "设备 IP 与网关配置");
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("本机 IP:").color(p.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut client.local_ip_cfg)
                        .desired_width((ui.available_width() - 4.0).max(80.0)),
                );
            });
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("网   关:").color(p.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut client.local_gw_cfg)
                        .desired_width((ui.available_width() - 78.0).max(80.0)),
                );
                if ui
                    .add_enabled(is_connected, egui::Button::new("下发配置"))
                    .clicked()
                {
                    client.cmd_set_ip();
                }
            });
        });

        ui.add_space(8.0);

        // ── 九宫格坐标配置 (SET_AXIS，三等分撑满卡片) ──
        theme::card(ui, p, |ui| {
            theme::card_title(ui, p, "设置设备九宫格坐标");
            let spacing = 6.0;
            let cell_w = ((ui.available_width() - spacing * 2.0) / 3.0).max(56.0);
            let grid: [[(&str, u8); 3]; 3] = [
                [("左上", 1), ("中上", 2), ("右上", 3)],
                [("左中", 4), ("中心", 5), ("右中", 6)],
                [("左下", 7), ("中下", 8), ("右下", 9)],
            ];
            for row in &grid {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = spacing;
                    for &(label, coord) in row {
                        let btn = egui::Button::new(label).min_size(egui::vec2(cell_w, 30.0));
                        if ui.add_enabled(is_connected, btn).clicked() {
                            client.cmd_set_axis(coord);
                        }
                    }
                });
            }
        });

        ui.add_space(8.0);

        // ── 上级服务器地址配置 (SET_SOCK) ──
        theme::card(ui, p, |ui| {
            theme::card_title(ui, p, "设置业务服务端地址 (通知设备连接)");
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Host:").color(p.text_muted));
                let host_w = (ui.available_width() - 98.0).max(100.0);
                ui.add(
                    egui::TextEdit::singleline(&mut client.server_host_cfg).desired_width(host_w),
                );
                ui.label(egui::RichText::new("Port:").color(p.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut client.server_port_cfg).desired_width(54.0),
                );
            });

            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(is_connected, egui::Button::new("下发服务端地址"))
                    .clicked()
                {
                    client.cmd_set_sock();
                }
                if ui.button("填入本机地址").clicked() {
                    let peer_ip = server.focused_device().map(|d| d.addr.ip());
                    client.server_host_cfg = detect_local_ip(&client.target_ip, peer_ip);
                    client.server_port_cfg = server.listen_port.trim().to_string();
                }
            });
        });

        ui.add_space(8.0);

        // ── 设备控制 / 重启（5 秒两步防误触确认） ──
        theme::card(ui, p, |ui| {
            theme::card_title(ui, p, "系统级设备操作");
            let armed = state
                .confirm_reboot_until
                .map(|t| t > Instant::now())
                .unwrap_or(false);
            if !armed || !is_connected {
                state.confirm_reboot_until = None;
            }

            if armed && is_connected {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add(theme::danger_button(
                            p,
                            icon(ChibiIcon::Reboot),
                            "确认重启",
                            true,
                        ))
                        .clicked()
                    {
                        client.cmd_reboot();
                        state.confirm_reboot_until = None;
                    }
                    if ui.button("取消").clicked() {
                        state.confirm_reboot_until = None;
                    }
                    ui.label(
                        egui::RichText::new("5 秒内再次点击确认")
                            .size(11.0)
                            .color(p.warning),
                    );
                });
            } else {
                let btn = theme::danger_button(
                    p,
                    icon(ChibiIcon::Reboot),
                    if chibi.is_some() {
                        "重启目标设备 (0x99)"
                    } else {
                        "⚠ 重启目标设备 (0x99)"
                    },
                    false,
                )
                .min_size(egui::vec2(ui.available_width(), 30.0));
                if ui.add_enabled(is_connected, btn).clicked() {
                    state.confirm_reboot_until = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_preferred_lan_ipv4() {
        assert!(is_preferred_lan_ipv4("192.168.30.171".parse().unwrap()));
        assert!(is_preferred_lan_ipv4("10.0.0.5".parse().unwrap()));
        assert!(is_preferred_lan_ipv4("172.16.1.2".parse().unwrap()));
        assert!(!is_preferred_lan_ipv4("28.0.0.1".parse().unwrap()));
        assert!(!is_preferred_lan_ipv4("198.18.0.1".parse().unwrap()));
        assert!(!is_preferred_lan_ipv4("127.0.0.1".parse().unwrap()));
        assert!(!is_preferred_lan_ipv4("169.254.1.1".parse().unwrap()));
    }
}
