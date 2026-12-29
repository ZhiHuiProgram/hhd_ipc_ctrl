//! 本地配置持久化与备份管理模块

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::protocol::constants::{DEFAULT_CLIENT_PORT, DEFAULT_SERVER_PORT};

const CONFIG_FILE_NAME: &str = "ipc_ui_config.json";

fn default_true() -> bool {
    true
}

fn default_heartbeat_interval() -> u64 {
    10
}

fn default_ftp_ota() -> String {
    "show.hhdlink.online:7271,/t32/z,test,hhd@123.com,2,pack_none_uboot_flash_combined.pkg".to_string()
}

fn default_http_ota() -> String {
    "219.134.62.202:5432/hhdwebSitApi/,3,20260222/A-612-V1-20260730_164921.pkg".to_string()
}

fn default_theme() -> String {
    "slate_dark".to_string()
}

fn default_api_port() -> u16 {
    8081
}

/// 应用程序持久化配置结构
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppConfig {
    // ── 链路一：设备配置客户端参数 ──
    pub target_ip: String,
    pub target_port: String,
    pub local_ip_cfg: String,
    pub local_gw_cfg: String,
    pub server_host_cfg: String,
    pub server_port_cfg: String,

    // ── 链路二：业务服务端参数 ──
    pub listen_port: String,
    pub rtmp_url: String,
    pub gb28181_cfg: String,
    pub ftp_pic_cfg: String,
    pub ftp_video_cfg: String,
    pub http_upload_url: String,

    #[serde(default = "default_ftp_ota")]
    pub ftp_ota_cfg: String,
    #[serde(default = "default_http_ota")]
    pub http_ota_cfg: String,

    // ── 心跳保活参数 ──
    #[serde(default = "default_true")]
    pub auto_heartbeat: bool,
    #[serde(default = "default_heartbeat_interval")]
    pub heartbeat_interval_secs: u64,

    // ── 界面主题 ──
    #[serde(default = "default_theme")]
    pub theme: String,

    // ── 本地自动化 HTTP API 端口 ──
    #[serde(default = "default_api_port")]
    pub api_port: u16,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            target_ip: "192.168.30.215".to_string(),
            target_port: DEFAULT_CLIENT_PORT.to_string(),
            local_ip_cfg: "192.168.30.216".to_string(),
            local_gw_cfg: "192.168.30.254".to_string(),
            server_host_cfg: "192.168.30.1".to_string(),
            server_port_cfg: DEFAULT_SERVER_PORT.to_string(),

            listen_port: DEFAULT_SERVER_PORT.to_string(),
            rtmp_url: "2,rtmp://vedio.hhdlink.online:1935/live/000000001332".to_string(),
            gb28181_cfg: "1,0,219.134.62.202:15060,44010200492607240000,4401020049,0,admin123,900,60,44010200492607240000,6000,0,219.134.62.202,15060".to_string(),
            ftp_pic_cfg: "show.hhdlink.online:7271,/248ftp/20260222,test,hhd@123.com,P1_0001_240308131812_0001.jpg".to_string(),
            ftp_video_cfg: "show.hhdlink.online:7271,/248ftp/20260222,test,hhd@123.com,10,V1__0001_240308131812_0001.h264".to_string(),
            http_upload_url: "219.134.62.202:5432/hhdwebSitApi,P1_386074497651_00B0_260222033652_1C00.jpg".to_string(),
            ftp_ota_cfg: default_ftp_ota(),
            http_ota_cfg: default_http_ota(),

            auto_heartbeat: true,
            heartbeat_interval_secs: 10,
            theme: default_theme(),
            api_port: default_api_port(),
        }
    }
}

impl AppConfig {
    /// 统一将配置文件固定在可执行文件同目录，避免不同启动方式读写两份配置互相覆盖
    pub fn config_path() -> PathBuf {
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(parent) = exe_path.parent() {
                return parent.join(CONFIG_FILE_NAME);
            }
        }

        PathBuf::from(CONFIG_FILE_NAME)
    }

    /// 从本地文件加载配置，若 exe 目录尚无配置则尝试迁移读取当前工作目录下的旧配置
    /// 返回：(配置对象, 是否成功从现有文件载入)
    pub fn load_or_default() -> (Self, bool) {
        let primary = Self::config_path();
        if let Ok(content) = fs::read_to_string(&primary) {
            if let Ok(cfg) = serde_json::from_str::<AppConfig>(&content) {
                return (cfg, true);
            }
        }

        let fallback = PathBuf::from(CONFIG_FILE_NAME);
        if fallback != primary {
            if let Ok(content) = fs::read_to_string(&fallback) {
                if let Ok(cfg) = serde_json::from_str::<AppConfig>(&content) {
                    return (cfg, true);
                }
            }
        }

        (Self::default(), false)
    }

    /// 保存配置到磁盘备份文件
    pub fn save(&self) -> Result<PathBuf, String> {
        let path = Self::config_path();
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化配置失败: {}", e))?;

        fs::write(&path, json)
            .map_err(|e| format!("写入配置文件 [{}] 失败: {}", path.display(), e))?;

        Ok(path)
    }

    /// 指定路径保存 (用于测试或备份)
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化配置失败: {}", e))?;
        fs::write(path, json)
            .map_err(|e| format!("写入配置文件 [{}] 失败: {}", path.display(), e))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_default_and_serialization() {
        let default_cfg = AppConfig::default();
        let json = serde_json::to_string(&default_cfg).unwrap();
        let loaded: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(default_cfg, loaded);
        assert!(loaded.auto_heartbeat);
        assert_eq!(loaded.heartbeat_interval_secs, 10);
        assert_eq!(loaded.api_port, 8081);
    }

    #[test]
    fn test_config_save_and_load_file() {
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_ipc_config_backup.json");

        let mut cfg = AppConfig::default();
        cfg.target_ip = "10.0.0.88".to_string();
        cfg.listen_port = "9876".to_string();
        cfg.auto_heartbeat = false;
        cfg.heartbeat_interval_secs = 15;

        cfg.save_to(&test_file).unwrap();

        let content = fs::read_to_string(&test_file).unwrap();
        let loaded: AppConfig = serde_json::from_str(&content).unwrap();
        assert_eq!(loaded.target_ip, "10.0.0.88");
        assert_eq!(loaded.listen_port, "9876");
        assert!(!loaded.auto_heartbeat);
        assert_eq!(loaded.heartbeat_interval_secs, 15);
        assert_eq!(loaded.theme, "slate_dark");

        for theme_key in ["chibi_cute", "mocha", "modern_light", "slate_dark"] {
            cfg.theme = theme_key.to_string();
            cfg.save_to(&test_file).unwrap();
            let content = fs::read_to_string(&test_file).unwrap();
            let reloaded: AppConfig = serde_json::from_str(&content).unwrap();
            assert_eq!(reloaded.theme, theme_key);
        }

        let _ = fs::remove_file(test_file);
    }
}
