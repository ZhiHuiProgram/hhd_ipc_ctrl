//! 右上角「API 手册」独立弹窗（分类标签页、受限高度滚轮滚动、一键复制 curl 与 AI Agent 接入提示词）

use std::time::{Duration, Instant};

use egui::{Color32, Margin, Rounding, Stroke};

use super::theme::{self, ThemePalette};
use crate::api::{api_endpoint_docs, ApiDocCategory, LocalApiServer};

/// API 手册弹窗交互状态
pub struct ApiDocsState {
    pub open: bool,
    pub active_category: ApiDocCategory,
    pub copied_hint: Option<(String, Instant)>,
}

impl Default for ApiDocsState {
    fn default() -> Self {
        Self {
            open: false,
            active_category: ApiDocCategory::All,
            copied_hint: None,
        }
    }
}

impl ApiDocsState {
    fn set_copied(&mut self, ctx: &egui::Context, label: impl Into<String>, text: String) {
        ctx.output_mut(|o| o.copied_text = text);
        self.copied_hint = Some((label.into(), Instant::now() + Duration::from_secs(2)));
    }
}

/// 渲染「API 手册 (AI Agent 自动化接口)」独立窗口
pub fn render_api_docs_window(
    ctx: &egui::Context,
    api_server: &LocalApiServer,
    state: &mut ApiDocsState,
    p: &ThemePalette,
) {
    if !state.open {
        return;
    }

    // 清理过期的复制提示
    if let Some((_, deadline)) = state.copied_hint.as_ref() {
        if Instant::now() >= *deadline {
            state.copied_hint = None;
        }
    }

    let mut open = state.open;
    let screen_h = ctx.screen_rect().height();
    let max_win_h = (screen_h - 72.0).max(380.0);
    // 必须基于 screen_rect 计算有限滚动高度，避免 egui 0.24 弹窗内 ScrollArea 撑破屏幕无法滚轮
    let scroll_max_h = (screen_h - 275.0).clamp(220.0, 480.0);
    let base_url = api_server.base_url().to_string();
    let help_cmd = format!("curl -X GET \"{}/api/help\"", base_url);

    egui::Window::new("API 手册 (AI Agent 自动化接口)")
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .constrain(true)
        .default_width(720.0)
        .min_width(540.0)
        .max_height(max_win_h)
        .show(ctx, |ui| {
            // 1. 顶部服务概览卡片
            theme::card(ui, p, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let (status_color, status_text) = if api_server.is_running() {
                        (p.success, "API 运行中")
                    } else {
                        (p.danger, "API 启动失败")
                    };
                    theme::status_pill(ui, p, status_color, status_text);

                    ui.label(
                        egui::RichText::new("Base URL:")
                            .size(11.5)
                            .color(p.text_muted),
                    );
                    ui.label(
                        egui::RichText::new(&base_url)
                            .monospace()
                            .strong()
                            .color(p.text_primary),
                    );

                    if let Some((ref label, _)) = state.copied_hint {
                        ui.label(
                            egui::RichText::new(format!("✓ 已复制: {}", label))
                                .size(11.5)
                                .color(p.success),
                        );
                    }
                });

                if let Some(err) = api_server.last_error() {
                    ui.add_space(3.0);
                    ui.label(
                        egui::RichText::new(format!("绑定异常: {}", err))
                            .size(11.5)
                            .color(p.danger),
                    );
                }

                ui.add_space(5.0);

                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add(theme::primary_button(p, None, "复制 /api/help 命令"))
                        .on_hover_text(&help_cmd)
                        .clicked()
                    {
                        state.set_copied(ctx, "/api/help 命令", help_cmd.clone());
                    }

                    if ui.button("复制 Base URL").clicked() {
                        state.set_copied(ctx, "Base URL", base_url.clone());
                    }

                    if ui
                        .button("复制 AI Agent 接入提示词")
                        .on_hover_text("复制一段可直接发给外部 AI Agent 的接口接入说明")
                        .clicked()
                    {
                        let prompt = format!(
                            "本机已运行 IPC 综合控制工作台（HTTP API 地址：{base}）。请先请求 GET {base}/api/help 获取全部工具字典与参数说明，再按需调用 /api/status、/api/devices、/api/server/focus、/api/server/command、/api/logs、/api/captures/image 与 /api/video/snapshot（PNG 画面验收）协助完成设备联调与自动化测试。",
                            base = base_url
                        );
                        state.set_copied(ctx, "AI Agent 提示词", prompt);
                    }
                });

                ui.add_space(4.0);
                egui::Frame::none()
                    .fill(p.bg_input)
                    .stroke(Stroke::new(1.0, p.border))
                    .rounding(Rounding::same(5.0))
                    .inner_margin(Margin::symmetric(8.0, 5.0))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(&help_cmd)
                                .monospace()
                                .size(11.5)
                                .color(p.accent),
                        );
                    });
            });

            ui.add_space(6.0);

            // 2. 分类标签栏
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for cat in ApiDocCategory::all() {
                    if ui
                        .selectable_label(state.active_category == cat, cat.label())
                        .clicked()
                    {
                        state.active_category = cat;
                    }
                }
            });
            ui.separator();

            // 3. 滚动端点卡片列表
            let docs = api_endpoint_docs();
            egui::ScrollArea::vertical()
                .id_source(("api_docs_modal_scroll", state.active_category))
                .max_height(scroll_max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for doc in docs {
                        if state.active_category != ApiDocCategory::All
                            && doc.category != state.active_category
                        {
                            continue;
                        }

                        let curl = doc.curl_example(&base_url);
                        egui::Frame::none()
                            .fill(p.bg_card_subtle)
                            .stroke(Stroke::new(1.0, p.border))
                            .rounding(Rounding::same(6.0))
                            .inner_margin(Margin::symmetric(10.0, 8.0))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());

                                // 标题行：METHOD + path + 复制 curl
                                ui.horizontal(|ui| {
                                    let badge_bg = if doc.method == "POST" {
                                        p.success_bg
                                    } else {
                                        p.badge_res
                                    };
                                    egui::Frame::none()
                                        .fill(badge_bg)
                                        .rounding(Rounding::same(4.0))
                                        .inner_margin(Margin::symmetric(6.0, 2.0))
                                        .show(ui, |ui| {
                                            ui.label(
                                                egui::RichText::new(doc.method)
                                                    .monospace()
                                                    .strong()
                                                    .size(11.0)
                                                    .color(Color32::WHITE),
                                            );
                                        });

                                    ui.label(
                                        egui::RichText::new(doc.endpoint)
                                            .monospace()
                                            .strong()
                                            .size(12.5)
                                            .color(p.text_primary),
                                    );

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("复制 curl").clicked() {
                                                state.set_copied(ctx, doc.endpoint, curl.clone());
                                            }
                                        },
                                    );
                                });

                                ui.add_space(3.0);
                                ui.label(
                                    egui::RichText::new(doc.description)
                                        .size(11.5)
                                        .color(p.text_secondary),
                                );

                                if !doc.params.is_empty() {
                                    ui.add_space(4.0);
                                    for param in &doc.params {
                                        ui.horizontal_wrapped(|ui| {
                                            let req_txt = if param.required { "必填" } else { "可选" };
                                            let req_color = if param.required {
                                                p.warning
                                            } else {
                                                p.text_muted
                                            };
                                            ui.label(
                                                egui::RichText::new(format!("• {}", param.name))
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(p.accent),
                                            );
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "[{} / {} / {}]",
                                                    param.location, param.param_type, req_txt
                                                ))
                                                .size(10.5)
                                                .color(req_color),
                                            );
                                            ui.label(
                                                egui::RichText::new(param.description)
                                                    .size(11.0)
                                                    .color(p.text_muted),
                                            );
                                        });
                                    }
                                }

                                ui.add_space(4.0);
                                egui::Frame::none()
                                    .fill(p.bg_input)
                                    .stroke(Stroke::new(1.0, p.border))
                                    .rounding(Rounding::same(4.0))
                                    .inner_margin(Margin::symmetric(6.0, 4.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            egui::RichText::new(&curl)
                                                .monospace()
                                                .size(10.5)
                                                .color(p.text_secondary),
                                        );
                                    });
                            });

                        ui.add_space(6.0);
                    }
                });

            ui.separator();

            // 4. 底部说明栏
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(
                        "仅监听本机 127.0.0.1（局域网不可访问）；默认端口 8081 与 serialAI (8080) 互不冲突；可在 ipc_ui_config.json 修改 api_port 后重启生效。",
                    )
                    .size(11.0)
                    .color(p.text_muted),
                );
            });
        });

    state.open = open;
    if let Some((_, deadline)) = state.copied_hint.as_ref() {
        let remain = deadline.saturating_duration_since(Instant::now());
        ctx.request_repaint_after(remain.saturating_add(Duration::from_millis(30)));
    }
}
