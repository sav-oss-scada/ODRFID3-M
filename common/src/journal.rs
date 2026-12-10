//! Журнал событий: кто что делал (на пульте или в Monitor).
//!
//! Каждая запись — строка JSON в файле `data/journal.jsonl`. Файл только
//! дополняется: программа не правит и не удаляет старые записи, поэтому по
//! нему можно разобрать, кто что нажал. Последние записи держим в памяти для
//! экрана, весь журнал при запросе читаем из файла.
//!
//! ```text
//! {"seq":12,"at_ms":…,"time":"2026-12-01 10:15:03","kind":"action","who":"Сидоров","card":"0001234562","level":2,"text":"V101: команда «открыть»"}
//! ```

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::access::Card;

/// Сколько последних записей держать в памяти для экрана.
const RECENT: usize = 200;
/// Сколько записей отдавать за один запрос «показать ещё».
const PAGE_DEFAULT: usize = 100;
const PAGE_MAX: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Вход, уход, смена пропуска, чужая карта.
    Access,
    /// Нажатие, которое сервер выполнил.
    Action,
    /// Нажатие, которое сервер не выполнил: не хватило прав.
    Denied,
    /// Запуск и остановка пульта, связь со считывателем.
    System,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Access => "доступ",
            Self::Action => "действие",
            Self::Denied => "отказ",
            Self::System => "система",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Номер записи по порядку, с 1.
    pub seq: u64,
    pub at_ms: u64,
    /// Местное время — чтобы файл можно было читать глазами.
    pub time: String,
    pub kind: Kind,
    /// Владелец пропуска. Нет — событие системы или действие без пропуска.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who: Option<String>,
    /// Номер пропуска: имя в настройках могут поменять, номер останется.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    pub text: String,
}

pub struct Journal {
    path: PathBuf,
    file: File,
    next_seq: u64,
    /// Новые сначала.
    recent: VecDeque<Entry>,
    /// Последняя ошибка записи в файл — её видно на экране.
    error: Option<String>,
    /// Прошлая запись могла оборваться посреди строки.
    broken_line: bool,
}

impl Journal {
    /// Открыть журнал и дочитать прежние записи. Без файла журнала программа не
    /// запускается: работать, не записывая действий, нельзя.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("не удалось создать папку {}", dir.display()))?;
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                return Err(e).with_context(|| format!("не удалось прочитать {}", path.display()));
            }
        };
        let (entries, bad) = parse(&String::from_utf8_lossy(&bytes));
        if bad > 0 {
            tracing::warn!("журнал {}: пропущено повреждённых строк: {bad}", path.display());
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("не удалось открыть журнал {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            next_seq: entries.iter().map(|e| e.seq).max().unwrap_or(0) + 1,
            recent: entries.into_iter().rev().take(RECENT).collect(),
            error: None,
            // Программа могла упасть посреди строки — новую начнём с новой строки.
            broken_line: bytes.last().is_some_and(|&b| b != b'\n'),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Последние записи, новые сначала.
    pub fn recent(&self) -> impl Iterator<Item = &Entry> {
        self.recent.iter()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn add(&mut self, kind: Kind, who: Option<&Card>, text: impl Into<String>) {
        self.push(
            kind,
            who.map(|c| c.name.clone()),
            // Пустой номер — человек без пропуска (вошёл паролем).
            who.map(|c| c.id.clone()).filter(|id| !id.is_empty()),
            who.map(|c| c.level.as_u8()),
            text.into(),
        );
    }

    /// Запись от имени того, у кого нет пропуска в настройках, — например,
    /// логин EasyServer, который не привязан ни к одному пропуску.
    pub fn add_unregistered(&mut self, kind: Kind, who: &str, text: impl Into<String>) {
        self.push(kind, Some(who.to_string()), None, None, text.into());
    }

    /// Запись из другого журнала (например, подтверждение пропуском от
    /// `rfid-confirm`): кто, пропуск и текст — как там, номер и время — свои.
    pub fn add_from(&mut self, e: &Entry) {
        self.push(e.kind, e.who.clone(), e.card.clone(), e.level, e.text.clone());
    }

    fn push(&mut self, kind: Kind, who: Option<String>, card: Option<String>, level: Option<u8>, text: String) {
        let now = chrono::Local::now();
        let entry = Entry {
            seq: self.next_seq,
            at_ms: now.timestamp_millis().max(0) as u64,
            time: now.format("%Y-%m-%d %H:%M:%S").to_string(),
            kind,
            who,
            card,
            level,
            text,
        };
        self.next_seq += 1;
        tracing::info!(
            "[журнал] {}: {}{}",
            entry.who.as_deref().unwrap_or(if kind == Kind::System { "система" } else { "—" }),
            if kind == Kind::Denied { "отказ, " } else { "" },
            entry.text
        );
        self.write(&entry);
        self.recent.push_front(entry);
        self.recent.truncate(RECENT);
    }

    fn write(&mut self, entry: &Entry) {
        let mut line = String::new();
        if self.broken_line {
            line.push('\n');
        }
        line.push_str(&serde_json::to_string(entry).expect("запись журнала переводится в JSON"));
        line.push('\n');
        match self.file.write_all(line.as_bytes()) {
            Ok(()) => {
                self.broken_line = false;
                if self.error.take().is_some() {
                    tracing::info!("журнал снова записывается в {}", self.path.display());
                }
            }
            Err(e) => {
                self.broken_line = true;
                let msg = format!("не удалось записать в {}: {e}", self.path.display());
                if self.error.as_ref() != Some(&msg) {
                    tracing::error!("журнал: {msg}");
                }
                self.error = Some(msg);
            }
        }
    }
}

/// Записи из текста файла по порядку и число строк, которые не разобрать.
fn parse(text: &str) -> (Vec<Entry>, usize) {
    let mut entries = Vec::new();
    let mut bad = 0;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match serde_json::from_str(line) {
            Ok(entry) => entries.push(entry),
            Err(_) => bad += 1,
        }
    }
    (entries, bad)
}

/// Весь журнал из файла, старые сначала.
/// Одна строка журнала; `None` — строка повреждена.
pub fn parse_line(line: &str) -> Option<Entry> {
    serde_json::from_str(line.trim()).ok()
}

pub fn read_all(path: &Path) -> anyhow::Result<Vec<Entry>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(parse(&String::from_utf8_lossy(&bytes)).0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("не удалось прочитать {}", path.display())),
    }
}

/// Отбор записей для экрана журнала.
#[derive(Debug, Default, Deserialize)]
pub struct Filter {
    /// Владелец пропуска; `-` — записи без владельца (система, чужая карта).
    #[serde(default)]
    pub who: Option<String>,
    #[serde(default)]
    pub kind: Option<Kind>,
    /// Только записи старше этой — для «показать ещё».
    #[serde(default)]
    pub before: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

impl Filter {
    pub fn matches(&self, e: &Entry) -> bool {
        let who = match self.who.as_deref() {
            None | Some("") => true,
            Some("-") => e.who.is_none(),
            Some(name) => e.who.as_deref() == Some(name),
        };
        who && self.kind.is_none_or(|k| e.kind == k) && self.before.is_none_or(|b| e.seq < b)
    }
}

#[derive(Debug, Serialize)]
pub struct Page {
    /// Новые сначала.
    pub entries: Vec<Entry>,
    /// Есть записи старше.
    pub more: bool,
}

pub fn page(all: Vec<Entry>, filter: &Filter) -> Page {
    let limit = filter.limit.unwrap_or(PAGE_DEFAULT).clamp(1, PAGE_MAX);
    let mut matching = all.into_iter().rev().filter(|e| filter.matches(e));
    let entries: Vec<Entry> = matching.by_ref().take(limit).collect();
    let more = matching.next().is_some();
    Page { entries, more }
}

/// Таблица для Excel: UTF-8 с BOM, разделитель «;» — так её без вопросов
/// открывает русский Excel. Старые записи сначала.
pub fn to_csv<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> String {
    let mut out = String::from("\u{feff}№;Дата и время;Кто;Уровень;Пропуск;Тип;Событие\r\n");
    for e in entries {
        let who = e.who.as_deref().unwrap_or(if e.kind == Kind::System { "система" } else { "" });
        let level = e.level.map(|l| l.to_string()).unwrap_or_default();
        let fields = [
            Cow::Owned(e.seq.to_string()),
            Cow::Borrowed(e.time.as_str()),
            csv_field(who),
            Cow::Owned(level),
            csv_field(e.card.as_deref().unwrap_or("")),
            Cow::Borrowed(e.kind.title()),
            csv_field(&e.text),
        ];
        out.push_str(&fields.join(";"));
        out.push_str("\r\n");
    }
    out
}

fn csv_field(s: &str) -> Cow<'_, str> {
    // Название проекта вводит человек: «=…» Excel принял бы за формулу.
    let s: Cow<str> = if s.starts_with(['=', '+', '-', '@']) { Cow::Owned(format!("'{s}")) } else { Cow::Borrowed(s) };
    if s.contains([';', '"', '\n', '\r']) { Cow::Owned(format!("\"{}\"", s.replace('"', "\"\""))) } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::Level;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rfid-journal-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("journal.jsonl")
    }

    fn card(name: &str, level: Level) -> Card {
        Card { id: format!("ID-{name}"), name: name.into(), level }
    }

    #[test]
    fn entries_survive_restart() {
        let path = temp_path("restart");
        let ya = card("Сидоров", Level::Engineer);
        {
            let mut j = Journal::open(&path).unwrap();
            j.add(Kind::System, None, "Пульт запущен");
            j.add(Kind::Action, Some(&ya), "V101: команда «открыть»");
        }
        let mut j = Journal::open(&path).unwrap();
        let recent: Vec<_> = j.recent().map(|e| e.seq).collect();
        assert_eq!(recent, vec![2, 1]);
        j.add(Kind::System, None, "Пульт запущен");

        let all = read_all(&path).unwrap();
        assert_eq!(all.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(all[1].who.as_deref(), Some("Сидоров"));
        assert_eq!(all[1].card.as_deref(), Some("ID-Сидоров"));
        assert_eq!(all[1].level, Some(2));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn torn_last_line_is_skipped_and_not_glued() {
        let path = temp_path("torn");
        {
            let mut j = Journal::open(&path).unwrap();
            j.add(Kind::System, None, "Пульт запущен");
        }
        // Обрыв питания посреди записи.
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(br#"{"seq":2,"at_ms":1,"ti"#).unwrap();
        drop(f);

        let mut j = Journal::open(&path).unwrap();
        j.add(Kind::System, None, "Пульт запущен");
        let all = read_all(&path).unwrap();
        assert_eq!(all.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    fn entry(seq: u64, kind: Kind, who: Option<&str>) -> Entry {
        Entry {
            seq,
            at_ms: seq,
            time: String::new(),
            kind,
            who: who.map(Into::into),
            card: None,
            level: None,
            text: String::new(),
        }
    }

    #[test]
    fn filter_and_paging() {
        let all = vec![
            entry(1, Kind::System, None),
            entry(2, Kind::Access, Some("Петров")),
            entry(3, Kind::Action, Some("Петров")),
            entry(4, Kind::Denied, Some("Иванов")),
            entry(5, Kind::Action, Some("Петров")),
        ];
        let seqs = |p: Page| p.entries.iter().map(|e| e.seq).collect::<Vec<_>>();

        let f = Filter { who: Some("Петров".into()), limit: Some(2), ..Default::default() };
        let p = page(all.clone(), &f);
        assert!(p.more);
        assert_eq!(seqs(p), vec![5, 3]);

        let f = Filter { who: Some("Петров".into()), before: Some(3), ..Default::default() };
        let p = page(all.clone(), &f);
        assert!(!p.more);
        assert_eq!(seqs(p), vec![2]);

        let f = Filter { who: Some("-".into()), ..Default::default() };
        assert_eq!(seqs(page(all.clone(), &f)), vec![1]);

        let f = Filter { kind: Some(Kind::Denied), ..Default::default() };
        assert_eq!(seqs(page(all, &f)), vec![4]);
    }

    #[test]
    fn csv_quotes_and_defuses_formulas() {
        let mut e = entry(7, Kind::Action, Some("Сидоров"));
        e.time = "2026-12-01 10:15:03".into();
        e.level = Some(2);
        e.text = "Создан проект «=1+1; \"x\"»".into();
        let csv = to_csv([&e]);
        let row = csv.lines().nth(1).unwrap();
        assert_eq!(row, "7;2026-12-01 10:15:03;Сидоров;2;;действие;\"Создан проект «=1+1; \"\"x\"\"»\"");

        e.text = "=HYPERLINK(\"http://x\")".into();
        let csv = to_csv([&e]);
        assert!(csv.lines().nth(1).unwrap().ends_with(";\"'=HYPERLINK(\"\"http://x\"\")\""));
    }
}
