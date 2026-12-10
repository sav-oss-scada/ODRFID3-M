//! Журналы EasyServer: кто вошёл в Monitor и что он записал.
//!
//! EasyServer сам ведёт журналы действий через свои службы (папка
//! `services` рядом с `EasyServer.exe`), они пишут в `LOGS`:
//!
//! ```text
//! LOGS\CONNECTIONLOG\connectionlog.log   проект;ClientID;логин;компьютер;Connect|Disconnect
//! LOGS\CLIENT_T_LOG\client_t_log.log     ClientID;проект;объект;свойство;новое значение
//! ```
//!
//! В журнале записей имени нет, только номер подключения ClientID (у каждого
//! подключения Monitor свой). Кто это был — видно в журнале подключений по
//! тому же номеру. Здесь оба файла читаются по мере дописывания и сводятся.
//! Перед сообщением служба пишет дату и время (`04-12-2026 09:27:19  …`),
//! строки кончаются CRLF, кодировка Windows-1251. Время берём своё — когда
//! пускач прочитал строку (опрос раз в секунду).

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Что произошло на сервере, с логином вместо номера подключения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    Connected {
        login: String,
        project: String,
        machine: String,
    },
    Disconnected {
        login: String,
        project: String,
        machine: String,
    },
    /// Monitor записал значение в тег (команда оператора, уставка).
    TagWrite {
        login: Option<String>,
        client_id: i64,
        project: String,
        unit: String,
        property: String,
        value: String,
    },
}

/// Строка журнала, разобранная, но ещё без логина.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Record {
    Connect { client_id: i64, project: String, login: String, machine: String, connected: bool },
    TagWrite { client_id: i64, project: String, unit: String, property: String, value: String },
}

pub struct EasyLogs {
    connections: Follower,
    tags: Follower,
    /// ClientID → логин; не удаляем после отключения: запись тега может
    /// прийти в файл позже строки об отключении.
    logins: HashMap<i64, String>,
    /// Строки, которые не удалось разобрать: пишем в окно один раз.
    warned_format: bool,
}

impl EasyLogs {
    /// Начать следить за журналами в папке `LOGS`. Прежние подключения
    /// читаются, чтобы знать логины, прежние записи — нет: в журнал попадёт
    /// только то, что сделано после запуска пускача.
    pub fn open(logs_dir: &Path) -> Self {
        let mut logs = Self {
            connections: Follower::new(logs_dir.join("CONNECTIONLOG").join("connectionlog.log"), EASYSERVER),
            tags: Follower::new(logs_dir.join("CLIENT_T_LOG").join("client_t_log.log"), EASYSERVER),
            logins: HashMap::new(),
            warned_format: false,
        };
        for line in logs.connections.read_new() {
            if let Some(Record::Connect { client_id, login, .. }) = parse_connection(&line) {
                logs.logins.insert(client_id, login);
            }
        }
        logs.tags.skip_to_end();
        logs
    }

    pub fn files(&self) -> [&Path; 2] {
        [&self.connections.path, &self.tags.path]
    }

    /// Новые события с прошлого вызова: сначала подключения, потом записи,
    /// чтобы запись сразу после входа уже знала логин.
    pub fn poll(&mut self) -> Vec<ServerEvent> {
        let mut events = Vec::new();
        for line in self.connections.read_new() {
            match parse_connection(&line) {
                Some(Record::Connect { client_id, project, login, machine, connected }) => {
                    self.logins.insert(client_id, login.clone());
                    events.push(if connected {
                        ServerEvent::Connected { login, project, machine }
                    } else {
                        ServerEvent::Disconnected { login, project, machine }
                    });
                }
                _ => self.warn_format(&self.connections.path.clone(), &line),
            }
        }
        for line in self.tags.read_new() {
            match parse_tag_write(&line) {
                Some(Record::TagWrite { client_id, project, unit, property, value }) => {
                    let login = self.logins.get(&client_id).cloned();
                    events.push(ServerEvent::TagWrite { login, client_id, project, unit, property, value });
                }
                _ => self.warn_format(&self.tags.path.clone(), &line),
            }
        }
        events
    }

    fn warn_format(&mut self, path: &Path, line: &str) {
        if !self.warned_format {
            self.warned_format = true;
            tracing::warn!(
                "журнал EasyServer {}: непонятная строка «{line}» (дальше такие не показываю)",
                path.display()
            );
        }
    }
}

const EASYSERVER: (&str, &str) = ("журнал EasyServer", "журнала EasyServer");

/// Читает файл по мере дописывания. Неполную последнюю строку держит,
/// пока её не допишут. Файл стал короче — значит, его сменили (журнал
/// EasyServer раз в сутки уходит в архив и начинается заново): читаем сначала.
pub(crate) struct Follower {
    pub(crate) path: PathBuf,
    /// Как назвать файл в окне событий: «журнал …» и «журнала …».
    label: (&'static str, &'static str),
    offset: u64,
    partial: Vec<u8>,
    /// Последняя ошибка чтения, чтобы не повторять её каждую секунду.
    error: Option<String>,
}

impl Follower {
    pub(crate) fn new(path: PathBuf, label: (&'static str, &'static str)) -> Self {
        Self { path, label, offset: 0, partial: Vec::new(), error: None }
    }

    pub(crate) fn skip_to_end(&mut self) {
        self.offset = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        self.partial.clear();
    }

    pub(crate) fn read_new(&mut self) -> Vec<String> {
        match self.try_read() {
            Ok(lines) => {
                if self.error.take().is_some() {
                    tracing::info!("{} снова читается: {}", self.label.0, self.path.display());
                }
                lines
            }
            Err(e) => {
                let msg = e.to_string();
                if self.error.as_ref() != Some(&msg) {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        tracing::info!("{} пока нет: {}", self.label.1, self.path.display());
                    } else {
                        tracing::warn!("не удалось прочитать {} {}: {e}", self.label.0, self.path.display());
                    }
                }
                self.error = Some(msg);
                Vec::new()
            }
        }
    }

    fn try_read(&mut self) -> std::io::Result<Vec<String>> {
        let mut file = File::open(&self.path)?;
        let len = file.metadata()?.len();
        if len < self.offset {
            self.offset = 0;
            self.partial.clear();
        }
        if len == self.offset {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut buf = Vec::new();
        file.take(len - self.offset).read_to_end(&mut buf)?;
        self.offset += buf.len() as u64;
        self.partial.extend_from_slice(&buf);

        let Some(last_newline) = self.partial.iter().rposition(|&b| b == b'\n') else {
            return Ok(Vec::new());
        };
        let rest = self.partial.split_off(last_newline + 1);
        let complete = std::mem::replace(&mut self.partial, rest);
        Ok(complete
            .split(|&b| b == b'\n')
            .map(decode)
            .map(|l| l.trim().trim_start_matches('\u{feff}').to_string())
            .filter(|l| !l.is_empty())
            .collect())
    }
}

/// Строка журнала: UTF-8, а если не похоже — однобайтовая Windows-1251
/// (старые службы Delphi пишут в кодировке системы).
fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| cp1251(b)).collect(),
    }
}

fn cp1251(b: u8) -> char {
    const HIGH: [char; 64] = [
        'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ', //
        'ђ', '‘', '’', '“', '”', '•', '–', '—', '\u{98}', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ', //
        '\u{a0}', 'Ў', 'ў', 'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬', '\u{ad}', '®', 'Ї', //
        '°', '±', 'І', 'і', 'ґ', 'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
    ];
    match b {
        0..=0x7f => b as char,
        0x80..=0xbf => HIGH[(b - 0x80) as usize],
        // А..я идут подряд.
        _ => char::from_u32(0x410 + (b - 0xc0) as u32).unwrap_or('?'),
    }
}

/// Убрать дату и время перед сообщением: «04.12.2026 12:00:01 T1.mpr» → «T1.mpr».
/// Время из файла не берём: запись получает время, когда пускач её прочитал.
fn strip_timestamp(s: &str) -> &str {
    let mut rest = s.trim_start();
    loop {
        let (token, after) = rest.split_once(' ').unwrap_or((rest, ""));
        let is_time = !token.is_empty()
            && token.chars().any(|c| c.is_ascii_digit())
            && token.chars().all(|c| c.is_ascii_digit() || ".:/-,".contains(c));
        let is_marker = ["AM", "PM", "[INFO]"].contains(&token);
        if (is_time || is_marker) && !after.is_empty() {
            rest = after.trim_start();
        } else {
            return rest;
        }
    }
}

/// `проект;ClientID;логин;компьютер;Connect|Disconnect`
fn parse_connection(line: &str) -> Option<Record> {
    let fields: Vec<&str> = line.split(';').map(str::trim).collect();
    let [project, client_id, login, machine, action] = fields[..] else {
        return None;
    };
    let connected = match action {
        "Connect" => true,
        "Disconnect" => false,
        _ => return None,
    };
    Some(Record::Connect {
        client_id: client_id.parse().ok()?,
        project: strip_timestamp(project).to_string(),
        login: login.to_uppercase(),
        machine: machine.to_string(),
        connected,
    })
}

/// `ClientID;проект;объект;свойство;значение` (в значении может быть «;»).
fn parse_tag_write(line: &str) -> Option<Record> {
    let mut fields = line.splitn(5, ';').map(str::trim);
    let client_id = strip_timestamp(fields.next()?).parse().ok()?;
    Some(Record::TagWrite {
        client_id,
        project: fields.next()?.to_string(),
        unit: fields.next()?.to_string(),
        property: fields.next()?.to_string(),
        value: fields.next()?.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn connection_line_with_and_without_time() {
        let expect = Record::Connect {
            client_id: 31337,
            project: "T1_PLCNext_Demo.mpr".into(),
            login: "ENGINEER".into(),
            machine: "PC-1".into(),
            connected: true,
        };
        assert_eq!(parse_connection("T1_PLCNext_Demo.mpr;31337;engineer;PC-1;Connect"), Some(expect.clone()));
        assert_eq!(
            parse_connection("04.12.2026 12:00:01 T1_PLCNext_Demo.mpr;31337;engineer;PC-1;Connect"),
            Some(expect.clone())
        );
        assert_eq!(
            parse_connection("12/4/2026 12:00:01 PM T1_PLCNext_Demo.mpr;31337;ENGINEER;PC-1;Connect"),
            Some(expect)
        );
        assert!(matches!(
            parse_connection("SrvApp;5;-;PC-1;Disconnect"),
            Some(Record::Connect { connected: false, .. })
        ));
        assert_eq!(parse_connection("мусор"), None);
        assert_eq!(parse_connection("P;not-a-number;L;M;Connect"), None);
    }

    /// Строки как их пишет EasyServer 2025.05.26 (проверено под Wine):
    /// дата через дефис, два пробела, конец строки CRLF, кодировка Windows-1251.
    #[test]
    fn real_easyserver_lines() {
        let dir = temp_dir("real");
        let conn = dir.join("CONNECTIONLOG/connectionlog.log");
        let tags = dir.join("CLIENT_T_LOG/client_t_log.log");
        let mut logs = EasyLogs::open(&dir);
        append(&conn, "04-12-2026 09:27:19  T1_PLCNext_Demo.mpr;206033535;SIDOROV;PANEL-PC;Connect\r\n");
        let mut line = b"04-12-2026 09:27:25  206033535;T1_PLCNext_Demo;V1;".to_vec();
        line.extend_from_slice(&[0xcd, 0xc0, 0xc7, 0xc2]); // «НАЗВ» в Windows-1251
        line.extend_from_slice(b";1\r\n");
        std::fs::OpenOptions::new().create(true).append(true).open(&tags).unwrap().write_all(&line).unwrap();
        let ev = logs.poll();
        assert_eq!(
            ev[0],
            ServerEvent::Connected {
                login: "SIDOROV".into(),
                project: "T1_PLCNext_Demo.mpr".into(),
                machine: "PANEL-PC".into()
            }
        );
        assert!(matches!(&ev[1], ServerEvent::TagWrite { login: Some(l), client_id: 206033535, property, value, .. }
            if l == "SIDOROV" && property == "НАЗВ" && value == "1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_name_with_spaces_and_digits_survives() {
        let rec = parse_connection("04.12.2026 12:00:01 O1 Танки 2;7;U;M;Connect").unwrap();
        assert!(matches!(rec, Record::Connect { project, .. } if project == "O1 Танки 2"));
    }

    #[test]
    fn tag_write_line() {
        let rec = parse_tag_write("04.12.2026 12:00:02 31337;T1_PLCNext_Demo;V1;CMD;1").unwrap();
        assert_eq!(
            rec,
            Record::TagWrite {
                client_id: 31337,
                project: "T1_PLCNext_Demo".into(),
                unit: "V1".into(),
                property: "CMD".into(),
                value: "1".into(),
            }
        );
        let rec = parse_tag_write("7;P;U;TEXT;a;b").unwrap();
        assert!(matches!(rec, Record::TagWrite { value, .. } if value == "a;b"));
    }

    #[test]
    fn cp1251_is_decoded() {
        assert_eq!(decode(&[0xcf, 0xf3, 0xeb, 0xfc, 0xf2, b' ', 0xa8, 0xb8]), "Пульт Ёё");
        assert_eq!(decode("Пульт".as_bytes()), "Пульт");
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rfid-monitor-easylog-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("CONNECTIONLOG")).unwrap();
        std::fs::create_dir_all(dir.join("CLIENT_T_LOG")).unwrap();
        dir
    }

    fn append(path: &Path, text: &str) {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn follows_files_and_joins_login() {
        let dir = temp_dir("follow");
        let conn = dir.join("CONNECTIONLOG/connectionlog.log");
        let tags = dir.join("CLIENT_T_LOG/client_t_log.log");
        // До запуска пускача: подключение известно, старая запись в журнал не идёт.
        append(&conn, "T1.mpr;1;OPERATOR;PC;Connect\n");
        append(&tags, "1;T1;V1;CMD;0\n");

        let mut logs = EasyLogs::open(&dir);
        assert_eq!(logs.poll(), vec![]);

        // Запись от уже подключённого — с логином; неполная строка ждёт конца.
        append(&tags, "1;T1;V1;CMD;1\n2;T1;V2;CM");
        let ev = logs.poll();
        assert!(matches!(&ev[..], [ServerEvent::TagWrite { login: Some(l), value, .. }]
            if l == "OPERATOR" && value == "1"));

        // Новое подключение и дописанная строка в одном опросе.
        append(&conn, "T1.mpr;2;engineer;PC;Connect\n");
        append(&tags, "D;5\n");
        let ev = logs.poll();
        assert!(matches!(&ev[0], ServerEvent::Connected { login, .. } if login == "ENGINEER"));
        assert!(matches!(&ev[1], ServerEvent::TagWrite { login: Some(l), unit, property, value, .. }
            if l == "ENGINEER" && unit == "V2" && property == "CMD" && value == "5"));

        // Неизвестное подключение — без логина.
        append(&tags, "99;T1;V3;CMD;1\n");
        assert!(matches!(&logs.poll()[..], [ServerEvent::TagWrite { login: None, client_id: 99, .. }]));

        // Сутки прошли: файл ушёл в архив и начался заново.
        std::fs::write(&tags, "2;T1;V4;CMD;0\n").unwrap();
        assert!(matches!(&logs.poll()[..], [ServerEvent::TagWrite { unit, .. }] if unit == "V4"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_files_appear_later() {
        let dir = std::env::temp_dir().join(format!("rfid-monitor-easylog-{}-missing", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut logs = EasyLogs::open(&dir);
        assert_eq!(logs.poll(), vec![]);
        std::fs::create_dir_all(dir.join("CONNECTIONLOG")).unwrap();
        append(&dir.join("CONNECTIONLOG/connectionlog.log"), "T1.mpr;3;U;PC;Connect\n");
        assert!(matches!(&logs.poll()[..], [ServerEvent::Connected { .. }]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
