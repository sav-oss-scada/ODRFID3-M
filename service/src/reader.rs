//! Считыватель пропусков.
//!
//! Два варианта:
//! - `odrfid` — ODRFID3-M через виртуальный COM-порт (USB CDC), AT-команды;
//! - `sim` — имитатор: карту «кладёт» клиент командой `sim_card`.
//!
//! Оба пишут результат в общий [`ReaderView`], а его по запросу отдаёт
//! клиенту [`crate::ws`]. О доступе сервис ничего не решает.
//!
//! Работа с ODRFID3-M:
//! 1. `AT+SCAN?`, `AT+H?` — запомнить прежний режим, чтобы вернуть его при выходе.
//! 2. `AT+H0` — не «печатать» номер карты как клавиатура (до перезагрузки
//!    считывателя, в память не сохраняется).
//! 3. `AT+SCAN1` — считыватель сам сообщает `SCAN:+<номер>`, когда карту
//!    положили, и `SCAN:-<номер>`, когда убрали. Номер выдаётся по строке
//!    формата считывателя (`AT+F`) — тот же, что он печатает клавиатурой.
//! 4. Раз в период опроса — `AT+SCAN?`: считыватель на связи и в нужном
//!    режиме. Нет ответа — порт закрывается, карта считается убранной.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};

/// USB VID:PID считывателя ODRFID3-M.
const ODRFID_VID: u16 = 0x0483;
const ODRFID_PID: u16 = 0xa26a;
const REPLY_TIMEOUT: Duration = Duration::from_millis(1000);
const RECONNECT_PAUSE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Default)]
pub struct ReaderView {
    pub kind: &'static str,
    pub connected: bool,
    /// Порт и ответ на `ATI` — для строки состояния.
    pub info: String,
    /// Последняя ошибка связи.
    pub error: Option<String>,
    /// Номер карты на считывателе.
    pub card: Option<String>,
}

/// Состояние считывателя, общее для потока опроса и клиентов.
#[derive(Clone)]
pub struct SharedReader {
    view: Arc<Mutex<ReaderView>>,
}

impl SharedReader {
    pub fn new(kind: &'static str) -> Self {
        let view = ReaderView { kind, ..Default::default() };
        Self { view: Arc::new(Mutex::new(view)) }
    }

    pub fn get(&self) -> ReaderView {
        self.view.lock().unwrap().clone()
    }

    pub fn update(&self, f: impl FnOnce(&mut ReaderView)) {
        f(&mut self.view.lock().unwrap());
    }
}

// ---------------------------------------------------------------- ODRFID ---

pub struct OdrfidHandle {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl OdrfidHandle {
    /// Остановить опрос и вернуть считывателю прежний режим.
    pub fn shutdown(self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.thread.join();
    }
}

/// Какой считыватель нужен: порт (`auto` — найти по USB) и, по желанию,
/// серийный номер — если считывателей несколько.
#[derive(Debug, Clone)]
pub struct ReaderTarget {
    pub port: String,
    pub serial: Option<String>,
}

pub fn spawn_odrfid(
    target: ReaderTarget,
    disable_keyboard: bool,
    poll: Duration,
    shared: SharedReader,
) -> OdrfidHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let thread = std::thread::Builder::new()
        .name("odrfid".into())
        .spawn(move || {
            // Пока считывателя нет, попытка идёт каждые 2 с. В окно событий
            // пишем только новую причину, а не одну и ту же каждые 2 с.
            let mut last_error: Option<String> = None;
            while !stop_flag.load(Ordering::Relaxed) {
                let result = run_link(&target, disable_keyboard, poll, &shared, &stop_flag);
                let error = match result {
                    Ok(()) => None,
                    Err(e) => Some(format!("{e:#}")),
                };
                // Обрыв связи после работы показываем всегда, даже с прежним текстом.
                let was_connected = shared.get().connected;
                if let Some(e) = &error
                    && (was_connected || last_error.as_ref() != Some(e))
                {
                    tracing::warn!("считыватель: {e}");
                }
                last_error = error.clone();
                shared.update(|v| {
                    v.connected = false;
                    v.card = None;
                    v.error = error;
                });
                sleep_unless_stopped(RECONNECT_PAUSE, &stop_flag);
            }
        })
        .expect("поток считывателя");
    OdrfidHandle { stop, thread }
}

fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    let until = Instant::now() + total;
    while Instant::now() < until && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Один сеанс связи: от открытия порта до ошибки или остановки.
fn run_link(
    target: &ReaderTarget,
    disable_keyboard: bool,
    poll: Duration,
    shared: &SharedReader,
    stop: &AtomicBool,
) -> anyhow::Result<()> {
    let (mut link, path, info) = connect(target)?;
    let prev_scan = link.query_value("AT+SCAN?", "+SCAN=")?;
    let prev_keyboard = link.query_value("AT+H?", "+H")?;
    tracing::info!("считыватель {path}: {info}; был SCAN{prev_scan}, H{prev_keyboard}");

    let restore = |link: &mut AtLink| {
        // Вернуть, как было: и клавиатуру, и режим сканирования.
        for cmd in [format!("AT+SCAN{prev_scan}"), format!("AT+H{prev_keyboard}")] {
            if let Err(e) = link.command(&cmd) {
                tracing::warn!("не удалось вернуть режим ({cmd}): {e:#}");
            }
        }
    };

    let result = (|| -> anyhow::Result<()> {
        if disable_keyboard {
            link.command("AT+H0")?;
        }
        link.command("AT+SCAN1")?;
        shared.update(|v| {
            v.connected = true;
            v.info = format!("{path} · {info}");
            v.error = None;
            v.card = None;
        });

        let mut next_poll = Instant::now() + poll;
        while !stop.load(Ordering::Relaxed) {
            // События приходят сами; ждём их до следующего опроса.
            if let Some(line) = link.next_event(next_poll)? {
                apply_event(&line, shared);
            }
            if Instant::now() >= next_poll {
                next_poll = Instant::now() + poll;
                let mode = link.query_value("AT+SCAN?", "+SCAN=")?;
                if mode != "1" {
                    // Кто-то (например, программа настройки) сменил режим.
                    tracing::warn!("считыватель в режиме SCAN{mode}, включаю SCAN1");
                    link.command("AT+SCAN1")?;
                    shared.update(|v| v.card = None);
                }
                while let Some(line) = link.events.pop_front() {
                    apply_event(&line, shared);
                }
            }
        }
        Ok(())
    })();

    restore(&mut link);
    result
}

fn apply_event(line: &str, shared: &SharedReader) {
    if let Some(id) = line.strip_prefix("SCAN:+") {
        let id = id.trim().to_string();
        tracing::info!("считыватель: карта положена {id}");
        shared.update(|v| v.card = Some(id));
    } else if let Some(id) = line.strip_prefix("SCAN:-") {
        let id = id.trim();
        tracing::info!("считыватель: карта убрана {id}");
        shared.update(|v| {
            if v.card.as_deref() == Some(id) {
                v.card = None;
            }
        });
    }
}

/// Открыть порт нужного считывателя и убедиться по `ATI`, что это он.
/// Возвращает связь, путь к порту и ответ на `ATI`.
fn connect(target: &ReaderTarget) -> anyhow::Result<(AtLink, String, String)> {
    let wanted = target.serial.as_deref().map(|s| s.trim().to_uppercase());
    let mut skipped = Vec::new();
    for candidate in candidate_ports(&target.port)? {
        // Серийный номер известен от ОС — чужой считыватель даже не открываем.
        if let (Some(w), Some(s)) = (&wanted, &candidate.serial)
            && !s.eq_ignore_ascii_case(w)
        {
            skipped.push(format!("{} (S/N {s})", candidate.path));
            continue;
        }
        let (link, ati) = match open_reader(&candidate.path) {
            Ok(ok) => ok,
            Err(e) => {
                skipped.push(format!("{e:#}"));
                continue;
            }
        };
        let sn = serial_from_ati(&ati);
        if let Some(w) = &wanted
            && !sn.as_deref().is_some_and(|sn| sn.eq_ignore_ascii_case(w))
        {
            skipped.push(format!("{} (S/N {})", candidate.path, sn.as_deref().unwrap_or("?")));
            continue;
        }
        tracing::info!("считыватель {}: S/N {}", candidate.path, sn.as_deref().unwrap_or("?"));
        return Ok((link, candidate.path, ati.join(" ")));
    }
    let found = if skipped.is_empty() { String::new() } else { format!("; есть: {}", skipped.join(", ")) };
    match wanted {
        Some(w) => bail!("считыватель S/N {w} не найден{found}"),
        None if skipped.is_empty() => bail!("считыватель ODRFID3-M (USB 0483:a26a) не подключён"),
        None => bail!("не удалось подключиться{found}"),
    }
}

fn open_reader(path: &str) -> anyhow::Result<(AtLink, Vec<String>)> {
    let port = serialport::new(path, 115_200)
        .timeout(Duration::from_millis(100))
        .open()
        .with_context(|| format!("не удалось открыть {path}"))?;
    let mut link = AtLink::new(port);
    link.drain_input();
    // Голое `AT` прошивка 3.14m оставляет без ответа, поэтому связь
    // проверяем командой `ATI`.
    let ati = link.command("ATI").with_context(|| path.to_string())?;
    Ok((link, ati))
}

/// `S/N 1A2B3C4D5E6F` из ответа на `ATI`.
fn serial_from_ati(lines: &[String]) -> Option<String> {
    lines.iter().find_map(|l| l.strip_prefix("S/N")).map(|s| s.trim().to_string())
}

struct Candidate {
    path: String,
    /// Серийный номер, если его сообщила ОС.
    serial: Option<String>,
}

fn candidate_ports(setting: &str) -> anyhow::Result<Vec<Candidate>> {
    if setting != "auto" {
        return Ok(vec![Candidate { path: setting.to_string(), serial: None }]);
    }
    let mut found = find_readers()?;
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// Linux: считыватели по USB VID:PID среди /dev/ttyACM* (через /sys —
/// без libudev).
#[cfg(target_os = "linux")]
fn find_readers() -> anyhow::Result<Vec<Candidate>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/sys/class/tty").context("нет /sys/class/tty")? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if !name.starts_with("ttyACM") {
            continue;
        }
        // device → интерфейс USB (1-2:1.0), его родитель — само устройство.
        let usb_dev = std::path::Path::new("/sys/class/tty").join(&name).join("device/..");
        let read = |f: &str| std::fs::read_to_string(usb_dev.join(f)).unwrap_or_default();
        let vid = u16::from_str_radix(read("idVendor").trim(), 16).ok();
        let pid = u16::from_str_radix(read("idProduct").trim(), 16).ok();
        if (vid, pid) == (Some(ODRFID_VID), Some(ODRFID_PID)) {
            let serial = Some(read("serial").trim().to_string()).filter(|s| !s.is_empty());
            found.push(Candidate { path: format!("/dev/{name}"), serial });
        }
    }
    Ok(found)
}

/// Windows (и прочие): список COM-портов от ОС с USB VID:PID и серийным
/// номером. У составного устройства номер берётся у родителя.
#[cfg(not(target_os = "linux"))]
fn find_readers() -> anyhow::Result<Vec<Candidate>> {
    let ports = serialport::available_ports().context("не удалось получить список COM-портов")?;
    Ok(ports
        .into_iter()
        .filter_map(|p| match p.port_type {
            serialport::SerialPortType::UsbPort(usb)
                if usb.vid == ODRFID_VID && usb.pid == ODRFID_PID =>
            {
                Some(Candidate { path: p.port_name, serial: usb.serial_number })
            }
            _ => None,
        })
        .collect())
}

/// Строки протокола: команда → строки ответа → `OK`/`ERROR`.
/// Строки `SCAN:…` могут прийти в любой момент, их откладываем в очередь.
struct AtLink {
    port: Box<dyn serialport::SerialPort>,
    buf: Vec<u8>,
    events: VecDeque<String>,
}

impl AtLink {
    fn new(port: Box<dyn serialport::SerialPort>) -> Self {
        Self { port, buf: Vec::new(), events: VecDeque::new() }
    }

    /// Выбросить то, что считыватель успел прислать до нас.
    fn drain_input(&mut self) {
        let _ = self.port.clear(serialport::ClearBuffer::Input);
        let deadline = Instant::now() + Duration::from_millis(200);
        while let Ok(Some(_)) = self.read_line(deadline) {}
        self.buf.clear();
    }

    fn read_line(&mut self, deadline: Instant) -> anyhow::Result<Option<String>> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\r' || b == b'\n') {
                let raw: Vec<u8> = self.buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&raw).trim().to_string();
                if line.is_empty() {
                    continue;
                }
                tracing::trace!("<< {line}");
                return Ok(Some(line));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let mut chunk = [0u8; 256];
            match self.port.read(&mut chunk) {
                Ok(0) => {}
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => return Err(e).context("чтение порта"),
            }
        }
    }

    /// Отправить команду и вернуть строки ответа без `OK`.
    fn command(&mut self, cmd: &str) -> anyhow::Result<Vec<String>> {
        tracing::trace!(">> {cmd}");
        self.port.write_all(format!("{cmd}\r").as_bytes()).context("запись в порт")?;
        self.port.flush().context("запись в порт")?;
        let deadline = Instant::now() + REPLY_TIMEOUT;
        let mut lines = Vec::new();
        loop {
            let Some(line) = self.read_line(deadline)? else {
                bail!("считыватель не ответил на {cmd}");
            };
            match line.as_str() {
                "OK" => return Ok(lines),
                "ERROR" => bail!("{cmd}: ERROR {}", lines.join(" ")),
                l if l.starts_with("SCAN:") => self.events.push_back(line),
                l if l == cmd => {} // эхо
                _ => lines.push(line),
            }
        }
    }

    /// `AT+SCAN?` → `+SCAN=1` → "1".
    fn query_value(&mut self, cmd: &str, prefix: &str) -> anyhow::Result<String> {
        let lines = self.command(cmd)?;
        lines
            .iter()
            .find_map(|l| l.strip_prefix(prefix))
            .map(|v| v.trim().to_string())
            .ok_or_else(|| anyhow!("{cmd}: непонятный ответ {lines:?}"))
    }

    /// Следующее событие `SCAN:…` до `deadline` (сначала из очереди).
    fn next_event(&mut self, deadline: Instant) -> anyhow::Result<Option<String>> {
        if let Some(line) = self.events.pop_front() {
            return Ok(Some(line));
        }
        while let Some(line) = self.read_line(deadline)? {
            if line.starts_with("SCAN:") {
                return Ok(Some(line));
            }
            tracing::info!("считыватель: лишняя строка {line:?}");
        }
        Ok(None)
    }
}
