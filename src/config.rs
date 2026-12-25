use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

use crate::types::{ProfileSwitchMode, Rotation};

pub const DEFAULT_USAGE_PAGE: u16 = 65440;
pub const DEFAULT_USAGE_ID: u16 = 1;
pub const DEFAULT_BRIGHTNESS: u8 = 80;
pub const DEFAULT_DEVICE_KEEP_ALIVE_SECS: u64 = 2;
pub const DEFAULT_DISPLAY_SIZE: u32 = 64;
pub const DEFAULT_JPEG_QUALITY: u8 = 90;
pub const DEFAULT_MQTT_PORT: u16 = 1883;
pub const DEFAULT_KEEP_ALIVE_SECS: u64 = 30;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse TOML config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid config: {0}")]
    Validation(String),
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub device: DeviceConfig,
    #[serde(default)]
    pub display: DisplayConfig,
    #[serde(default)]
    pub profiles: ProfilesConfig,
    #[serde(default)]
    pub mqtt: MqttConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceConfig {
    #[serde(default = "default_device_id")]
    pub id: String,
    #[serde(default)]
    pub vid: Option<u16>,
    #[serde(default)]
    pub pid: Option<u16>,
    #[serde(default = "default_usage_page")]
    pub usage_page: u16,
    #[serde(default = "default_usage_id")]
    pub usage_id: u16,
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default)]
    pub protocol_version: Option<usize>,
    #[serde(default = "default_brightness")]
    pub brightness: u8,
    #[serde(default = "default_device_keep_alive_secs")]
    pub keep_alive_secs: u64,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            id: default_device_id(),
            vid: None,
            pid: None,
            usage_page: default_usage_page(),
            usage_id: default_usage_id(),
            serial: None,
            protocol_version: None,
            brightness: default_brightness(),
            keep_alive_secs: default_device_keep_alive_secs(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DisplayConfig {
    #[serde(default = "default_display_dim")]
    pub width: u32,
    #[serde(default = "default_display_dim")]
    pub height: u32,
    #[serde(default)]
    pub rotation: Rotation,
    #[serde(default = "default_jpeg_quality")]
    pub jpeg_quality: u8,
    #[serde(default)]
    pub font_path: Option<PathBuf>,
    #[serde(default)]
    pub icons_dir: Option<PathBuf>,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            width: default_display_dim(),
            height: default_display_dim(),
            rotation: Rotation::default(),
            jpeg_quality: default_jpeg_quality(),
            font_path: None,
            icons_dir: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProfilesConfig {
    #[serde(default = "default_profile_names")]
    pub names: Vec<String>,
    #[serde(default)]
    pub initial: Option<String>,
    #[serde(default)]
    pub switch_mode: ProfileSwitchMode,
}

impl Default for ProfilesConfig {
    fn default() -> Self {
        Self {
            names: default_profile_names(),
            initial: None,
            switch_mode: ProfileSwitchMode::default(),
        }
    }
}

impl ProfilesConfig {
    pub fn initial_profile(&self) -> &str {
        self.initial
            .as_deref()
            .unwrap_or_else(|| self.names[0].as_str())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MqttConfig {
    #[serde(default = "default_mqtt_host")]
    pub host: String,
    #[serde(default = "default_mqtt_port")]
    pub port: u16,
    #[serde(default = "default_client_id")]
    pub client_id: String,
    #[serde(default = "default_keep_alive_secs")]
    pub keep_alive_secs: u64,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

impl Default for MqttConfig {
    fn default() -> Self {
        Self {
            host: default_mqtt_host(),
            port: default_mqtt_port(),
            client_id: default_client_id(),
            keep_alive_secs: default_keep_alive_secs(),
            username: None,
            password: None,
        }
    }
}

fn default_device_id() -> String {
    "s6".to_string()
}

fn default_usage_page() -> u16 {
    DEFAULT_USAGE_PAGE
}

fn default_usage_id() -> u16 {
    DEFAULT_USAGE_ID
}

fn default_brightness() -> u8 {
    DEFAULT_BRIGHTNESS
}

fn default_device_keep_alive_secs() -> u64 {
    DEFAULT_DEVICE_KEEP_ALIVE_SECS
}

fn default_display_dim() -> u32 {
    DEFAULT_DISPLAY_SIZE
}

fn default_jpeg_quality() -> u8 {
    DEFAULT_JPEG_QUALITY
}

fn default_profile_names() -> Vec<String> {
    vec!["default".to_string()]
}

fn default_mqtt_host() -> String {
    "127.0.0.1".to_string()
}

fn default_mqtt_port() -> u16 {
    DEFAULT_MQTT_PORT
}

fn default_client_id() -> String {
    "ssc-mqtt-bridge".to_string()
}

fn default_keep_alive_secs() -> u64 {
    DEFAULT_KEEP_ALIVE_SECS
}

fn is_invalid_topic_segment(s: &str) -> bool {
    s.is_empty() || s.contains('/') || s.contains('+') || s.contains('#')
}

impl Config {
    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let contents = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&contents)
    }

    pub fn from_toml_str(s: &str) -> Result<Self, ConfigError> {
        let cfg: Config = toml::from_str(s)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if is_invalid_topic_segment(&self.device.id) {
            return Err(ConfigError::Validation(format!(
                "device.id '{}' must be non-empty and must not contain '/', '+', or '#'",
                self.device.id
            )));
        }

        if self.device.brightness > 100 {
            return Err(ConfigError::Validation(format!(
                "device.brightness ({}) must be in 0..=100",
                self.device.brightness
            )));
        }

        if let Some(pv) = self.device.protocol_version
            && !(1..=3).contains(&pv)
        {
            return Err(ConfigError::Validation(format!(
                "device.protocol_version ({pv}) must be 1, 2, or 3"
            )));
        }

        if self.display.width == 0 || self.display.height == 0 {
            return Err(ConfigError::Validation(
                "display.width and display.height must be greater than 0".to_string(),
            ));
        }

        if self.display.jpeg_quality == 0 || self.display.jpeg_quality > 100 {
            return Err(ConfigError::Validation(format!(
                "display.jpeg_quality ({}) must be in 1..=100",
                self.display.jpeg_quality
            )));
        }

        if self.profiles.names.is_empty() {
            return Err(ConfigError::Validation(
                "profiles.names must contain at least one profile".to_string(),
            ));
        }

        let mut seen = HashSet::new();
        for name in &self.profiles.names {
            if is_invalid_topic_segment(name) {
                return Err(ConfigError::Validation(format!(
                    "profile name '{name}' must be non-empty and must not contain '/', '+', or '#'"
                )));
            }
            if name == "_system" {
                return Err(ConfigError::Validation(
                    "profile name '_system' is reserved".to_string(),
                ));
            }
            if !seen.insert(name.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "duplicate profile name '{name}'"
                )));
            }
        }

        if let Some(initial) = &self.profiles.initial
            && !seen.contains(initial.as_str())
        {
            return Err(ConfigError::Validation(format!(
                "profiles.initial '{initial}' is not listed in profiles.names"
            )));
        }

        if self.mqtt.host.trim().is_empty() {
            return Err(ConfigError::Validation(
                "mqtt.host must be non-empty".to_string(),
            ));
        }

        if self.mqtt.client_id.trim().is_empty() {
            return Err(ConfigError::Validation(
                "mqtt.client_id must be non-empty".to_string(),
            ));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_defaults() {
        let cfg = Config::from_toml_str("").unwrap();
        assert_eq!(cfg.device.id, "s6");
        assert_eq!(cfg.device.usage_page, 65440);
        assert_eq!(cfg.device.usage_id, 1);
        assert_eq!(cfg.device.brightness, 80);
        assert_eq!(cfg.device.keep_alive_secs, 2);
        assert_eq!(cfg.display.width, 64);
        assert_eq!(cfg.display.height, 64);
        assert_eq!(cfg.display.rotation, Rotation::Rot90);
        assert_eq!(cfg.display.jpeg_quality, 90);
        assert_eq!(cfg.profiles.names, vec!["default"]);
        assert_eq!(cfg.profiles.initial_profile(), "default");
        assert_eq!(cfg.profiles.switch_mode, ProfileSwitchMode::Cycle);
        assert_eq!(cfg.mqtt.host, "127.0.0.1");
        assert_eq!(cfg.mqtt.port, 1883);
    }

    #[test]
    fn parses_full_config() {
        let raw = r#"
[device]
id = "studio-s6"
vid = 0x1500
pid = 0x3006
usage_page = 65440
usage_id = 1
serial = "ABC123"
protocol_version = 3
brightness = 65
keep_alive_secs = 5

[display]
width = 60
height = 60
rotation = 180
jpeg_quality = 85
font_path = "/tmp/font.ttf"
icons_dir = "/tmp/icons"

[profiles]
names = ["work", "obs", "media"]
initial = "obs"
switch_mode = "direct"

[mqtt]
host = "broker.local"
port = 1884
client_id = "bridge-1"
keep_alive_secs = 15
username = "u"
password = "p"
"#;
        let cfg = Config::from_toml_str(raw).unwrap();
        assert_eq!(cfg.device.id, "studio-s6");
        assert_eq!(cfg.device.vid, Some(0x1500));
        assert_eq!(cfg.device.pid, Some(0x3006));
        assert_eq!(cfg.device.serial.as_deref(), Some("ABC123"));
        assert_eq!(cfg.device.protocol_version, Some(3));
        assert_eq!(cfg.device.brightness, 65);
        assert_eq!(cfg.device.keep_alive_secs, 5);
        assert_eq!(cfg.display.width, 60);
        assert_eq!(cfg.display.height, 60);
        assert_eq!(cfg.display.rotation, Rotation::Rot180);
        assert_eq!(cfg.display.jpeg_quality, 85);
        assert_eq!(cfg.profiles.initial_profile(), "obs");
        assert_eq!(cfg.profiles.switch_mode, ProfileSwitchMode::Direct);
        assert_eq!(cfg.mqtt.host, "broker.local");
        assert_eq!(cfg.mqtt.port, 1884);
        assert_eq!(cfg.mqtt.keep_alive_secs, 15);
        assert_eq!(cfg.mqtt.username.as_deref(), Some("u"));
        assert_eq!(cfg.mqtt.password.as_deref(), Some("p"));
    }

    #[test]
    fn rejects_invalid_configs() {
        let cases = [
            "[device]\nid = \"\"",
            "[device]\nid = \"a/b\"",
            "[device]\nid = \"a+b\"",
            "[device]\nid = \"a#b\"",
            "[device]\nbrightness = 101",
            "[device]\nprotocol_version = 0",
            "[device]\nprotocol_version = 4",
            "[display]\nwidth = 0",
            "[display]\nheight = 0",
            "[display]\nrotation = 45",
            "[display]\njpeg_quality = 0",
            "[display]\njpeg_quality = 101",
            "[profiles]\nnames = []",
            "[profiles]\nnames = [\"work\", \"work\"]",
            "[profiles]\nnames = [\"_system\"]",
            "[profiles]\nnames = [\"bad/name\"]",
            "[profiles]\nnames = [\"bad+name\"]",
            "[profiles]\nnames = [\"bad#name\"]",
            "[profiles]\nnames = [\"work\"]\ninitial = \"missing\"",
            "[mqtt]\nhost = \"\"",
            "[mqtt]\nclient_id = \"  \"",
        ];

        for case in cases {
            assert!(
                Config::from_toml_str(case).is_err(),
                "expected config to be rejected: {case}"
            );
        }
    }
}
