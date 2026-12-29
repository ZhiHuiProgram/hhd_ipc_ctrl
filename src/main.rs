//! IPC 综合控制工作台主程序入口

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod api;
pub mod client;
pub mod config;
pub mod protocol;
pub mod server;
pub mod ui;
pub mod ui_waker;

use ui::App;

/// 配置字体：Windows 下优先加载 Segoe UI + 微软雅黑 与 Cascadia Mono/Consolas，内嵌 simhei.ttf 兜底
pub(crate) fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "simhei".to_owned(),
        egui::FontData::from_static(include_bytes!("../simhei.ttf")),
    );

    let mut prop_order: Vec<String> = Vec::new();
    let mut mono_order: Vec<String> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        let load_sys = |fonts: &mut egui::FontDefinitions, key: &str, path: &str| -> bool {
            if let Ok(bytes) = std::fs::read(path) {
                fonts
                    .font_data
                    .insert(key.to_owned(), egui::FontData::from_owned(bytes));
                true
            } else {
                false
            }
        };

        if load_sys(&mut fonts, "segoeui", r"C:\Windows\Fonts\segoeui.ttf") {
            prop_order.push("segoeui".to_owned());
        }
        let has_msyh = load_sys(&mut fonts, "msyh", r"C:\Windows\Fonts\msyh.ttc")
            || load_sys(&mut fonts, "msyh", r"C:\Windows\Fonts\msyh.ttf");
        if has_msyh {
            prop_order.push("msyh".to_owned());
        }

        let has_mono = load_sys(&mut fonts, "sys_mono", r"C:\Windows\Fonts\CascadiaMono.ttf")
            || load_sys(&mut fonts, "sys_mono", r"C:\Windows\Fonts\consola.ttf");
        if has_mono {
            mono_order.push("sys_mono".to_owned());
        }
        if has_msyh {
            mono_order.push("msyh".to_owned());
        }
    }

    prop_order.push("simhei".to_owned());
    mono_order.push("simhei".to_owned());

    if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        for (i, name) in prop_order.into_iter().enumerate() {
            prop.insert(i, name);
        }
    }
    if let Some(mono) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        for (i, name) in mono_order.into_iter().enumerate() {
            mono.insert(i, name);
        }
    }

    ctx.set_fonts(fonts);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let native_options = eframe::NativeOptions {
        follow_system_theme: false,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1380.0, 920.0])
            .with_min_inner_size([1080.0, 720.0])
            .with_title("IPC 综合控制工作台 (三通道业务中心 + 配置客户端)"),
        ..Default::default()
    };

    eframe::run_native(
        "IPC Control Station",
        native_options,
        Box::new(|cc| {
            configure_fonts(&cc.egui_ctx);
            Box::new(App::new_with_ctx(&cc.egui_ctx))
        }),
    )
    .map_err(|e| format!("{}", e))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_configure_fonts_renders_chinese_and_ascii() {
        let ctx = egui::Context::default();
        configure_fonts(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label("IPC 综合控制工作台 192.168.30.199:8888 粤A12345");
                ui.monospace("12:34:56 128.5 KB/s 1920x1080");
            });
        });
    }
}
