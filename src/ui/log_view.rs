//! 统一日志展示组件（支持过滤、搜索、复制、自动滚底与虚拟滚动）

use std::collections::VecDeque;
use std::time::SystemTime;

use super::theme::ThemePalette;

/// 单条日志记录
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub timestamp: String,
    pub source: LogSource,
    pub message: String,
    pub is_heartbeat: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSource {
    Client,
    Server,
    Success,
    Error,
}

impl LogSource {
    fn label_and_color(self, p: &ThemePalette) -> (&'static str, egui::Color32) {
        match self {
            LogSource::Client => ("[Client]", p.info),
            LogSource::Server => ("[Server]", p.accent),
            LogSource::Success => ("[OK]", p.success),
            LogSource::Error => ("[Error]", p.danger),
        }
    }
}

impl LogEntry {
    pub fn new(source: LogSource, message: impl Into<String>) -> Self {
        Self::with_heartbeat(source, message, false)
    }

    pub fn new_heartbeat(source: LogSource, message: impl Into<String>) -> Self {
        Self::with_heartbeat(source, message, true)
    }

    fn with_heartbeat(source: LogSource, message: impl Into<String>, is_heartbeat: bool) -> Self {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let secs = now.as_secs() % 86400;
        let hours = (secs / 3600 + 8) % 24; // UTC+8 简易时间
        let minutes = (secs % 3600) / 60;
        let seconds = secs % 60;
        let time_str = format!("{:02}:{:02}:{:02}", hours, minutes, seconds);

        Self {
            timestamp: time_str,
            source,
            message: message.into(),
            is_heartbeat,
        }
    }
}

/// 日志面板交互状态
#[derive(Debug, Clone)]
pub struct LogViewState {
    pub show_logs: bool,
    pub hide_heartbeat: bool,
    pub errors_only: bool,
    pub focused_only: bool,
    pub auto_scroll: bool,
    pub search: String,
}

impl Default for LogViewState {
    fn default() -> Self {
        Self {
            show_logs: true,
            hide_heartbeat: false,
            errors_only: false,
            focused_only: false,
            auto_scroll: true,
            search: String::new(),
        }
    }
}

pub fn render(
    ui: &mut egui::Ui,
    logs: &mut VecDeque<LogEntry>,
    state: &mut LogViewState,
    focused_ip: Option<&str>,
    p: &ThemePalette,
) {
    let query = state.search.trim().to_lowercase();
    let filtered: Vec<&LogEntry> = logs
        .iter()
        .filter(|entry| {
            if state.hide_heartbeat && entry.is_heartbeat {
                return false;
            }
            if state.errors_only && entry.source != LogSource::Error {
                return false;
            }
            if state.focused_only {
                if let Some(ip) = focused_ip {
                    if !entry.message.contains(ip) {
                        return false;
                    }
                }
            }
            if !query.is_empty() && !entry.message.to_lowercase().contains(&query) {
                return false;
            }
            true
        })
        .collect();

    let mut clear_clicked = false;
    let mut copy_clicked = false;

    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new("统一运行日志")
                .strong()
                .color(p.text_primary),
        );
        ui.label(
            egui::RichText::new(format!("({}/{} 条)", filtered.len(), logs.len()))
                .monospace()
                .color(p.text_muted)
                .size(11.5),
        );

        let toggle_txt = if state.show_logs { "收起" } else { "展开" };
        if ui.button(toggle_txt).clicked() {
            state.show_logs = !state.show_logs;
        }

        if ui.button("清空").clicked() {
            clear_clicked = true;
        }

        if ui.button("复制").on_hover_text("复制当前筛选后的日志").clicked() {
            copy_clicked = true;
        }

        ui.separator();

        ui.checkbox(&mut state.hide_heartbeat, "隐藏心跳");
        ui.checkbox(&mut state.errors_only, "仅看错误");
        ui.checkbox(&mut state.focused_only, "仅看焦点设备")
            .on_hover_text(match focused_ip {
                Some(ip) => format!("当前仅筛选包含 {} 的日志", ip),
                None => "当前无焦点设备，暂不筛选".to_string(),
            });
        ui.checkbox(&mut state.auto_scroll, "自动滚底");

        ui.add(
            egui::TextEdit::singleline(&mut state.search)
                .hint_text("搜索关键字...")
                .desired_width(140.0),
        );
        if !state.search.is_empty()
            && ui.small_button("×").on_hover_text("清除搜索").clicked()
        {
            state.search.clear();
        }
    });

    if copy_clicked {
        let text = filtered
            .iter()
            .map(|e| {
                let (tag, _) = e.source.label_and_color(p);
                format!("{} {} {}", e.timestamp, tag, e.message)
            })
            .collect::<Vec<_>>()
            .join("\n");
        ui.output_mut(|o| o.copied_text = text);
    }

    if clear_clicked {
        drop(filtered);
        logs.clear();
        return;
    }

    if state.show_logs {
        ui.separator();

        let row_height = 18.0;
        let total_rows = filtered.len();

        // 虚拟滚动：仅绘制可视区域内的日志行
        egui::ScrollArea::vertical()
            .id_source("unified_log_scroll")
            .auto_shrink([false, false])
            .stick_to_bottom(state.auto_scroll)
            .show_rows(ui, row_height, total_rows, |ui, row_range| {
                for idx in row_range {
                    let entry = filtered[idx];
                    let (tag_text, tag_color) = entry.source.label_and_color(p);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(&entry.timestamp)
                                .monospace()
                                .size(11.5)
                                .color(p.text_muted),
                        );
                        ui.label(
                            egui::RichText::new(tag_text)
                                .monospace()
                                .size(11.5)
                                .color(tag_color)
                                .strong(),
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&entry.message)
                                    .size(12.0)
                                    .color(p.text_secondary),
                            )
                            .truncate(true),
                        )
                        .on_hover_text(&entry.message);
                    });
                }
            });
    }
}
