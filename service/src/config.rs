//! Файл настроек сервиса `service.toml`.

use std::path::Path;

use anyhow::{Context, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_poll")]
    pub poll_interval_ms: u64,
    /// Страницы, которым можно подключаться из браузера. По умолчанию никаким:
    /// клиент — программа, а не страница.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    pub reader: ReaderConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum ReaderConfig {
    Odrfid {
        #[serde(default = "default_port")]
        port: String,
        /// Серийный номер считывателя (из `ATI`), если их несколько.
        #[serde(default)]
        serial: Option<String>,
        #[serde(default = "default_true")]
        disable_keyboard: bool,
    },
    Sim,
}

fn default_listen() -> String {
    "127.0.0.1:8090".into()
}
fn default_poll() -> u64 {
    1000
}
fn default_port() -> String {
    "auto".into()
}
fn default_true() -> bool {
    true
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("не удалось прочитать {}", path.display()))?;
        let cfg: Config =
            toml::from_str(&text).with_context(|| format!("ошибка в {}", path.display()))?;
        if !(100..=10_000).contains(&cfg.poll_interval_ms) {
            bail!("poll_interval_ms должно быть от 100 до 10000");
        }
        Ok(cfg)
    }
}
