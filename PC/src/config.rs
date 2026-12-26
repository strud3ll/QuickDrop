use rand::Rng;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

pub const HTTP_PORT: u16 = 53317;
pub const UDP_DISCOVERY_PORT: u16 = 53318;
pub const IPC_PORT: u16 = 53319;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub device_id: String,
    pub device_name: String,
    pub token: String,
    pub paired_at_ms: u64,
}

fn default_true() -> bool {
    true
}

fn default_hotkey_mods() -> u32 {
    0x0002 | 0x0001 // MOD_CONTROL | MOD_ALT
}

fn default_hotkey_vk() -> u32 {
    0x51 // 'Q'
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub device_id: String,
    pub device_name: String,
    pub local_secret: String,
    pub auto_clipboard: bool,
    #[serde(default = "default_true")]
    pub auto_hotspot: bool,
    #[serde(default = "default_hotkey_mods")]
    pub hotkey_modifiers: u32,
    #[serde(default = "default_hotkey_vk")]
    pub hotkey_vk: u32,
    pub trusted_devices: Vec<TrustedDevice>,
}

impl AppConfig {
    pub fn config_dir() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA")
            .or_else(|_| std::env::var("APPDATA"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));
        base.join("QuickDrop")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    fn legacy_config_path() -> Option<PathBuf> {
        std::env::var("APPDATA")
            .ok()
            .map(|p| PathBuf::from(p).join("QuickDrop").join("config.json"))
    }

    pub fn downloads_dir() -> PathBuf {
        let user_profile = std::env::var("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));
        let dir = user_profile.join("Downloads").join("QuickDrop");
        let _ = fs::create_dir_all(&dir);
        dir
    }

    pub fn load_or_create() -> Self {
        let path = Self::config_path();
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<AppConfig>(&content) {
                return cfg;
            }
        }
        // Seamless migration from legacy %APPDATA%\QuickDrop\config.json
        if let Some(legacy) = Self::legacy_config_path() {
            if legacy != path {
                if let Ok(content) = fs::read_to_string(&legacy) {
                    if let Ok(cfg) = serde_json::from_str::<AppConfig>(&content) {
                        cfg.save();
                        return cfg;
                    }
                }
            }
        }

        let host_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows-PC".to_string());
        let mut rng = rand::thread_rng();
        let secret_bytes: [u8; 16] = rng.gen();

        let cfg = AppConfig {
            device_id: Uuid::new_v4().to_string(),
            device_name: host_name,
            local_secret: hex::encode(secret_bytes),
            auto_clipboard: true,
            auto_hotspot: true,
            hotkey_modifiers: default_hotkey_mods(),
            hotkey_vk: default_hotkey_vk(),
            trusted_devices: Vec::new(),
        };
        cfg.save();
        cfg
    }

    pub fn save(&self) {
        let dir = Self::config_dir();
        let _ = fs::create_dir_all(&dir);
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(Self::config_path(), json);
        }
    }

    pub fn is_valid_token(&self, token: &str) -> Option<&TrustedDevice> {
        self.trusted_devices.iter().find(|d| d.token == token)
    }

    pub fn add_or_update_device(&mut self, device_id: String, device_name: String) -> String {
        let mut rng = rand::thread_rng();
        let token_bytes: [u8; 32] = rng.gen();
        let token = hex::encode(token_bytes);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        if let Some(existing) = self
            .trusted_devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
        {
            existing.device_name = device_name;
            existing.token = token.clone();
            existing.paired_at_ms = now_ms;
        } else {
            self.trusted_devices.push(TrustedDevice {
                device_id,
                device_name,
                token: token.clone(),
                paired_at_ms: now_ms,
            });
        }
        self.save();
        token
    }
}

pub fn generate_pin() -> String {
    let mut rng = rand::thread_rng();
    format!("{:06}", rng.gen_range(0..1_000_000u32))
}
