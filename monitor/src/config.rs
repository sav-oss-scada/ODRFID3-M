//! Файл настроек `monitor.toml`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use rfid_common::access::Level;
use rfid_common::cards::{self, CardConfig};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Сервис считывателя (`rfid-service`).
    #[serde(default = "default_service_url")]
    pub service_url: String,
    #[serde(default = "default_poll")]
    pub poll_interval_ms: u64,
    /// Сколько секунд Monitor остаётся открытым после того, как пропуск убрали.
    #[serde(default = "default_grace")]
    pub grace_seconds: u64,
    /// Журнал пускача: строка JSON на запись.
    #[serde(default = "default_journal_file")]
    pub journal_file: PathBuf,
    pub monitor: MonitorConfig,
    #[serde(default)]
    pub easyserver: EasyServerConfig,
    /// Подтверждение действий в Monitor пропуском (`rfid-confirm`).
    #[serde(default)]
    pub confirm: ConfirmConfig,
    #[serde(default)]
    pub cards: Vec<CardLogin>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmConfig {
    /// Сколько секунд окно ждёт пропуск. Monitor всё это время стоит.
    #[serde(default = "default_confirm_timeout")]
    pub timeout_seconds: u64,
    /// Какой уровень пропуска нужен, если ни одно правило не подошло.
    #[serde(default = "default_confirm_level")]
    pub level: u8,
    /// Журнал подтверждений; пускач переносит из него записи в свой журнал.
    #[serde(default = "default_confirm_journal")]
    pub journal_file: PathBuf,
    /// Свои уровни для отдельных свойств. Первое подошедшее правило решает.
    #[serde(default)]
    pub rules: Vec<ConfirmRule>,
    /// Лежащий на считывателе пропуск не считается: снять и приложить снова.
    /// По умолчанию нет — лежащий пропуск владельца подтверждает сразу.
    #[serde(default)]
    pub retap: bool,
}

impl Default for ConfirmConfig {
    fn default() -> Self {
        Self {
            timeout_seconds: default_confirm_timeout(),
            level: default_confirm_level(),
            journal_file: default_confirm_journal(),
            rules: Vec::new(),
            retap: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmRule {
    /// `ОБЪЕКТ.СВОЙСТВО`, `*` — любые символы: `A5HL*.ST`, `SYSTEM.*`.
    pub prop: String,
    pub level: u8,
}

impl ConfirmConfig {
    /// Уровень, который нужен для записи в свойство `prop` (`A5HL1.ST`).
    pub fn level_for(&self, prop: &str) -> u8 {
        self.rules.iter().find(|r| wildcard_match(&r.prop, prop)).map_or(self.level, |r| r.level)
    }
}

/// Записать, кто работает в Monitor с общим логином. Ошибку записи не считаем
/// бедой: страдает только подпись в журнале.
pub fn write_person(path: &Path, login: Option<&str>) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(path, login.unwrap_or_default()) {
        tracing::warn!("не удалось записать {}: {e}", path.display());
    }
}

/// Сравнение без учёта регистра; `*` — любые символы, в том числе ни одного.
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.trim().to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    // Жадный разбор со звёздочкой: где была последняя `*` и с какого места текста.
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitorConfig {
    /// `Monitor.exe` из папки EasyServer.
    pub exe: PathBuf,
    /// Проект `.mpr`, который открывает Monitor (ключ `-p=`).
    pub project: PathBuf,
    /// Адрес EasyServer (ключ `-s=`).
    #[serde(default = "default_server")]
    pub server: String,
    /// Другие ключи Monitor.
    #[serde(default)]
    pub args: Vec<String>,
    /// Сколько ждать, пока Monitor закроется сам, прежде чем завершить его.
    #[serde(default = "default_close_timeout")]
    pub close_timeout_seconds: u64,
    /// Общий логин EasyServer. Задан — Monitor открывается сразу под ним и
    /// не перезапускается: кто работает, решают пропуск и пароль (окно входа,
    /// окно подтверждения). Пусто — Monitor под логином владельца пропуска.
    #[serde(default)]
    pub login: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EasyServerConfig {
    /// Папка `LOGS` рядом с `EasyServer.exe`. Пусто — журналы EasyServer не читать.
    #[serde(default)]
    pub logs_dir: Option<PathBuf>,
}

/// Человек: пропуск, логин и, если задан, пароль.
///
/// Без общего логина (`[monitor] login`) `login` — пользователь EasyServer,
/// под которым владелец пропуска входит в Monitor. С общим логином — имя для
/// входа по паролю.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardLogin {
    /// Номер пропуска. Пусто — у человека нет пропуска, входит только паролем.
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub level: u8,
    pub login: String,
    /// Пароль для входа без пропуска: строка из `rfid-monitor --password`.
    #[serde(default)]
    pub password: Option<String>,
}

fn default_service_url() -> String {
    "ws://127.0.0.1:8090/ws".into()
}
fn default_poll() -> u64 {
    1000
}
fn default_grace() -> u64 {
    60
}
fn default_journal_file() -> PathBuf {
    "data/monitor-journal.jsonl".into()
}
fn default_server() -> String {
    "127.0.0.1".into()
}
fn default_close_timeout() -> u64 {
    10
}
fn default_confirm_timeout() -> u64 {
    20
}
fn default_confirm_level() -> u8 {
    1
}
fn default_confirm_journal() -> PathBuf {
    "data/confirm-journal.jsonl".into()
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("не удалось прочитать {}", path.display()))?;
        let mut cfg: Config = toml::from_str(&text).with_context(|| format!("ошибка в {}", path.display()))?;
        cfg.validate()?;
        // Относительные пути — от папки с monitor.toml, а не от текущей, и
        // сразу полные: Monitor запускается из своей папки, а путь к нему
        // нужен, чтобы вписать в проект путь к rfid-confirm.
        let full = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let config = full(path);
        let base = config.parent().unwrap_or(Path::new(""));
        let at = |p: &Path| full(&base.join(p));
        cfg.journal_file = at(&cfg.journal_file);
        cfg.confirm.journal_file = at(&cfg.confirm.journal_file);
        cfg.monitor.exe = at(&cfg.monitor.exe);
        cfg.monitor.project = at(&cfg.monitor.project);
        cfg.easyserver.logs_dir = cfg.easyserver.logs_dir.take().filter(|d| !d.as_os_str().is_empty()).map(|d| at(&d));
        Ok(cfg)
    }

    fn validate(&mut self) -> anyhow::Result<()> {
        if self.grace_seconds == 0 {
            bail!("grace_seconds должно быть больше нуля");
        }
        if !(100..=10_000).contains(&self.poll_interval_ms) {
            bail!("poll_interval_ms должно быть от 100 до 10000");
        }
        if self.monitor.close_timeout_seconds == 0 {
            bail!("close_timeout_seconds должно быть больше нуля");
        }
        if self.monitor.server.trim().is_empty() {
            bail!("[monitor] server: не указан адрес EasyServer");
        }
        if !(5..=120).contains(&self.confirm.timeout_seconds) {
            bail!("[confirm] timeout_seconds должно быть от 5 до 120: всё это время Monitor стоит");
        }
        check_level(self.confirm.level, "[confirm] level")?;
        for rule in &self.confirm.rules {
            if rule.prop.trim().is_empty() {
                bail!("[[confirm.rules]]: пустое prop");
            }
            check_level(rule.level, &format!("[[confirm.rules]] {}", rule.prop))?;
        }
        self.monitor.login = self.monitor.login.trim().to_uppercase();
        if self.monitor.login.contains(|c: char| c.is_whitespace() || c == '"') {
            bail!("[monitor] login: в логине «{}» не должно быть пробелов и кавычек", self.monitor.login);
        }
        let mut list = self.card_configs();
        cards::validate(&mut list)?;
        let mut checked = list.into_iter();
        let mut logins = HashSet::new();
        let mut names = HashSet::new();
        for card in self.cards.iter_mut() {
            if card.id.trim().is_empty() {
                // Без пропуска: только пароль.
                card.id = String::new();
                card.name = card.name.trim().to_string();
                if card.name.is_empty() {
                    bail!("у человека без пропуска (id) не указано имя (name)");
                }
                if card.password.is_none() {
                    bail!("«{}»: нет ни пропуска (id), ни пароля (password)", card.name);
                }
                check_level(card.level, &format!("«{}»: level", card.name))?;
            } else {
                let c = checked.next().expect("пропуска с номером — те же, что в card_configs");
                card.id = c.id;
                card.name = c.name;
            }
            if !names.insert(card.name.to_lowercase()) {
                bail!("имя «{}» указано у двух человек: в журнале их не различить", card.name);
            }
            // EasyServer сравнивает логины заглавными буквами.
            card.login = card.login.trim().to_uppercase();
            if card.login.is_empty() {
                bail!("пропуск {}: не указан логин EasyServer (login)", card.id);
            }
            // Monitor разбирает ключи сам: пробел или кавычка в логине сломали бы ключ -l=.
            if card.login.contains(|c: char| c.is_whitespace() || c == '"') {
                bail!("пропуск {}: в логине «{}» не должно быть пробелов и кавычек", card.id, card.login);
            }
            if !logins.insert(card.login.clone()) {
                bail!("логин {} указан у двух пропусков", card.login);
            }
            if !self.monitor.login.is_empty() && card.login == self.monitor.login {
                bail!("пропуск {}: логин {} совпадает с общим логином [monitor] login", card.id, card.login);
            }
            if let Some(p) = &card.password
                && !crate::password::is_valid(p)
            {
                bail!("пропуск {}: password — не строка из password.bat (rfid-monitor --password)", card.id);
            }
        }
        Ok(())
    }

    /// Общий логин Monitor, если задан.
    pub fn shared_login(&self) -> Option<&str> {
        Some(self.monitor.login.as_str()).filter(|l| !l.is_empty())
    }

    /// Задан ли пароль хоть у кого-то: тогда в окнах есть поля логина и пароля.
    pub fn has_passwords(&self) -> bool {
        self.cards.iter().any(|c| c.password.is_some())
    }

    /// Кто сейчас работает в Monitor с общим логином: пишет пускач, читает
    /// `rfid-confirm`, чтобы подставить логин.
    pub fn person_file(&self) -> PathBuf {
        self.journal_file.with_file_name("monitor-person.txt")
    }

    /// Пропуск, под логином которого открыт Monitor.
    pub fn card_by_login(&self, login: &str) -> Option<&CardLogin> {
        self.cards.iter().find(|c| c.login.eq_ignore_ascii_case(login.trim()))
    }

    /// Пропуска без логинов — для автомата доступа. Люди без пропуска сюда
    /// не попадают.
    pub fn card_configs(&self) -> Vec<CardConfig> {
        self.cards
            .iter()
            .filter(|c| !c.id.trim().is_empty())
            .map(|c| CardConfig { id: c.id.clone(), name: c.name.clone(), level: c.level })
            .collect()
    }

    /// Кто сейчас работает в Monitor с общим логином (файл [`Self::person_file`]).
    pub fn current_person(&self) -> Option<&CardLogin> {
        let login = std::fs::read_to_string(self.person_file()).ok()?;
        self.card_by_login(login.trim()).filter(|_| !login.trim().is_empty())
    }

    /// Запомнить, кто работает.
    pub fn set_current_person(&self, login: Option<&str>) {
        write_person(&self.person_file(), login);
    }
}

fn check_level(level: u8, place: &str) -> anyhow::Result<()> {
    if Level::from_u8(level).is_none() {
        bail!("{place}: уровень {level}, а бывает 0, 1 или 2");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(wildcard_match("A5HL*.ST", "A5HL1.ST"));
        assert!(wildcard_match("a5hl*.st", "A5HL12.ST"));
        assert!(!wildcard_match("A5HL*.ST", "A5HL1.M"));
        assert!(wildcard_match("SYSTEM.*", "SYSTEM.CMD"));
        assert!(wildcard_match("*", "X.Y"));
        assert!(wildcard_match("*.P_*", "QT1.P_ERR"));
        assert!(!wildcard_match("*.P_*", "QT1.ST"));
        assert!(wildcard_match("A2DI1.M", "A2DI1.M"));
        assert!(!wildcard_match("A2DI1.M", "A2DI1.MM"));
    }

    #[test]
    fn confirm_levels() {
        let cfg = parse(
            r#"
            [confirm]
            level = 1
            [[confirm.rules]]
            prop = "SYSTEM.*"
            level = 2
            [[confirm.rules]]
            prop = "*.V"
            level = 0
            "#,
        )
        .unwrap();
        assert_eq!(cfg.confirm.level_for("SYSTEM.CMD"), 2);
        assert_eq!(cfg.confirm.level_for("A3AI1.V"), 0);
        assert_eq!(cfg.confirm.level_for("A5HL1.ST"), 1);
        assert!(parse("[confirm]\nlevel = 3").is_err());
        assert!(parse("[confirm]\ntimeout_seconds = 600").is_err());
    }

    const BASE: &str = r#"
        [monitor]
        exe = "Monitor.exe"
        project = "projects/T1.mpr"
    "#;

    fn parse(extra: &str) -> anyhow::Result<Config> {
        let mut cfg: Config = toml::from_str(&format!("{BASE}\n{extra}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    #[test]
    fn shared_login_and_passwords() {
        let hash = crate::password::hash("1").unwrap();
        let text = format!(
            r#"
            [monitor]
            exe = "Monitor.exe"
            project = "projects/T1.mpr"
            login = " user "
            [[cards]]
            id = "1"
            name = "А"
            level = 1
            login = "a"
            password = "{hash}"
            "#
        );
        let mut cfg: Config = toml::from_str(&text).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.shared_login(), Some("USER"));
        assert!(cfg.has_passwords());

        let bad = text.replace(&hash, "1234");
        let mut cfg: Config = toml::from_str(&bad).unwrap();
        assert!(cfg.validate().unwrap_err().to_string().contains("password"));
        let same = text.replace(r#"login = "a""#, r#"login = "user""#);
        let mut cfg: Config = toml::from_str(&same).unwrap();
        assert!(cfg.validate().is_err());
        assert_eq!(parse("").unwrap().shared_login(), None);
    }

    #[test]
    fn logins_are_uppercased_and_unique() {
        let cfg = parse(
            r#"
            [[cards]]
            id = " 0001234562 "
            name = "Инженер"
            level = 2
            login = "engineer"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.cards[0].login, "ENGINEER");
        assert_eq!(cfg.cards[0].id, "0001234562");

        let err = parse(
            r#"
            [[cards]]
            id = "1"
            name = "А"
            level = 0
            login = "same"
            [[cards]]
            id = "2"
            name = "Б"
            level = 1
            login = "SAME"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("SAME"), "{err}");
    }

    #[test]
    fn login_without_spaces() {
        let err = parse(
            r#"
            [[cards]]
            id = "1"
            name = "А"
            level = 0
            login = "two words"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("пробелов"), "{err}");
    }
}
