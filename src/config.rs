//! Файл настроек `config.toml`.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

pub use rfid_common::cards::CardConfig;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_grace")]
    pub grace_seconds: u64,
    #[serde(default = "default_poll")]
    pub poll_interval_ms: u64,
    #[serde(default = "default_data_file")]
    pub data_file: PathBuf,
    /// Журнал событий: строка JSON на запись.
    #[serde(default = "default_journal_file")]
    pub journal_file: PathBuf,
    #[serde(default = "default_web_dir")]
    pub web_dir: PathBuf,
    /// Сервис считывателя (`rfid-service`).
    #[serde(default = "default_service_url")]
    pub service_url: String,
    #[serde(default)]
    pub cards: Vec<CardConfig>,
}

fn default_listen() -> String {
    "127.0.0.1:8080".into()
}
fn default_grace() -> u64 {
    60
}
fn default_poll() -> u64 {
    1000
}
fn default_data_file() -> PathBuf {
    "data/projects.json".into()
}
fn default_journal_file() -> PathBuf {
    "data/journal.jsonl".into()
}
fn default_web_dir() -> PathBuf {
    "web/dist".into()
}
fn default_service_url() -> String {
    "ws://127.0.0.1:8090/ws".into()
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("не удалось прочитать {}", path.display()))?;
        let mut cfg: Config =
            toml::from_str(&text).with_context(|| format!("ошибка в {}", path.display()))?;
        cfg.validate()?;
        // Относительные пути — от папки с config.toml, а не от текущей.
        let base = path.parent().unwrap_or(Path::new(""));
        cfg.data_file = base.join(&cfg.data_file);
        cfg.journal_file = base.join(&cfg.journal_file);
        cfg.web_dir = base.join(&cfg.web_dir);
        Ok(cfg)
    }

    fn validate(&mut self) -> anyhow::Result<()> {
        if self.grace_seconds == 0 {
            bail!("grace_seconds должно быть больше нуля");
        }
        if !(100..=10_000).contains(&self.poll_interval_ms) {
            bail!("poll_interval_ms должно быть от 100 до 10000");
        }
        rfid_common::cards::validate(&mut self.cards)
    }
}
