//! Окно «Приложите пропуск»: подтверждение действия в Monitor и вход.
//!
//! Подтверждение. Его вызывает событие OnCanChange свойства в проекте Monitor
//! (вписывает `rfid-monitor --confirm-install`) и ждёт код выхода: 100 —
//! подтверждено, всё остальное — отказ. Подробно — в `rfid_monitor::confirm`.
//!
//! Вход (`--sign-in`). Его открывает пускач, когда Monitor открыт под общим
//! логином (`[monitor] login`): кто сейчас работает. Пропуск или логин с
//! паролем. Кто вошёл, программа записывает в файл рядом с журналом
//! (`monitor-person.txt`): по нему пускач подписывает действия из журналов
//! EasyServer, а окно подтверждения подставляет логин.
//!
//! ```text
//! rfid-confirm --prop A5HL1.ST [--caption Состояние] --login SIDOROV [--config monitor.toml] [--console]
//! rfid-confirm --sign-in [--config monitor.toml] [--console]
//! ```
//!
//! Настройки — `monitor.toml` рядом с программой (люди, пропуска, пароли,
//! раздел `[confirm]`). Подтверждения, отказы и вход паролем пишутся в журнал
//! `[confirm] journal_file`, пускач переносит их в свой журнал.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod win;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use rfid_common::access::{Card, Level};
use rfid_common::journal::{Journal, Kind};
use rfid_common::service::{self, SharedReader};
use rfid_monitor::config::{CardLogin, Config};
use rfid_monitor::confirm::{self, Confirm, Done, Method, Rejected, Request, Status, Tick, Tone};

/// Сервис спрашиваем чаще, чем пускач: прикладывание длится доли секунды.
const POLL: Duration = Duration::from_millis(150);
/// Окно входа ждёт, пока его не закроют: срок только чтобы не висеть вечно.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(12 * 3600);

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(e) => {
            show_error(&format!("{e:#}"));
            confirm::FAILED
        }
    };
    std::process::exit(code);
}

struct Args {
    prop: String,
    caption: String,
    login: String,
    sign_in: bool,
    config: Option<PathBuf>,
    console: bool,
}

fn parse_args(args: &[String]) -> anyhow::Result<Args> {
    let mut a = Args {
        prop: String::new(),
        caption: String::new(),
        login: String::new(),
        sign_in: false,
        config: None,
        console: false,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().with_context(|| format!("после {arg} нужно значение"));
        match arg.as_str() {
            "--prop" => a.prop = value()?,
            "--caption" => a.caption = value()?,
            "--login" => a.login = value()?,
            "--sign-in" => a.sign_in = true,
            "--config" => a.config = Some(PathBuf::from(value()?)),
            "--console" => a.console = true,
            other => bail!("неизвестный ключ {other}; есть --prop, --caption, --login, --sign-in, --config, --console"),
        }
    }
    if !a.sign_in && a.prop.trim().is_empty() {
        bail!("не указано свойство (--prop ОБЪЕКТ.СВОЙСТВО)");
    }
    Ok(a)
}

fn run() -> anyhow::Result<i32> {
    let args = parse_args(&std::env::args().skip(1).collect::<Vec<_>>())?;
    let config = match args.config.clone() {
        Some(path) => path,
        None => {
            std::env::current_exe().context("не удалось узнать, где лежит программа")?.with_file_name("monitor.toml")
        }
    };
    let cfg = Config::load(&config)?;
    let journal = Journal::open(&cfg.confirm.journal_file)?;

    let (mode, confirm, timeout) = if args.sign_in {
        let Some(shared) = cfg.shared_login() else {
            bail!("окно входа нужно, только когда задан общий логин ([monitor] login в {})", config.display());
        };
        let request =
            Request { prop: String::new(), caption: String::new(), login: shared.to_string(), level: Level::View };
        let confirm =
            Confirm::new(request, cfg.cards.clone(), SIGN_IN_TIMEOUT, Instant::now()).shared(true).retap(false);
        (Mode::SignIn, confirm, SIGN_IN_TIMEOUT)
    } else {
        let level = Level::from_u8(cfg.confirm.level_for(&args.prop)).unwrap_or(Level::Engineer);
        let shared = cfg.shared_login().is_some_and(|s| s.eq_ignore_ascii_case(args.login.trim()));
        let request = Request { prop: args.prop.trim().to_string(), caption: args.caption, login: args.login, level };
        let timeout = Duration::from_secs(cfg.confirm.timeout_seconds);
        let confirm =
            Confirm::new(request, cfg.cards.clone(), timeout, Instant::now()).shared(shared).retap(cfg.confirm.retap);
        (Mode::Confirm, confirm, timeout)
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .context("не удалось запустить связь с сервисом")?;
    let _enter = runtime.enter();
    let reader = service::spawn(cfg.service_url.clone(), POLL);

    let current = if confirm.is_shared() { cfg.current_person().cloned() } else { None };
    let session = Session { mode, confirm, reader, journal, timeout, outcome: None, current, cfg };

    #[cfg(windows)]
    if !args.console {
        return Ok(win::run(session).code());
    }
    let _ = args.console;
    Ok(console_run(session).code())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Подтвердить действие в Monitor.
    Confirm,
    /// Войти: кто работает в Monitor с общим логином.
    SignIn,
}

/// Чем кончилось окно.
pub enum Outcome {
    Confirmed(CardLogin),
    Cancelled,
    TimedOut,
}

impl Outcome {
    pub fn code(&self) -> i32 {
        match self {
            Self::Confirmed(_) => confirm::CONFIRMED,
            Self::Cancelled => confirm::CANCELLED,
            Self::TimedOut => confirm::TIMED_OUT,
        }
    }
}

/// Что показать в окне.
pub struct View {
    pub title: String,
    pub subtitle: String,
    pub status: Status,
    pub footer: String,
}

/// Окно без рисования: автомат подтверждения, связь с сервисом и журнал.
pub struct Session {
    mode: Mode,
    confirm: Confirm,
    reader: SharedReader,
    journal: Journal,
    timeout: Duration,
    outcome: Option<Status>,
    /// Кто сейчас работает в Monitor с общим логином.
    current: Option<CardLogin>,
    cfg: Config,
}

impl Session {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Показывать ли поля логина и пароля: пароль задан хоть у кого-то.
    pub fn passwords(&self) -> bool {
        self.cfg.has_passwords()
    }

    /// Логин для поля: того, кто сейчас работает, если у него есть пароль.
    pub fn prefill(&self) -> String {
        let person = match self.confirm.owner() {
            Some(owner) => Some(owner),
            None => self.current.as_ref(),
        };
        person.filter(|p| p.password.is_some()).map(|p| p.login.clone()).unwrap_or_default()
    }

    fn what(&self) -> String {
        let r = self.confirm.request();
        if r.caption.trim().is_empty() { r.prop.clone() } else { format!("{} «{}»", r.prop, r.caption.trim()) }
    }

    /// Очередной такт: спросить, что на считывателе. `Some` — окно пора закрывать.
    pub fn tick(&mut self) -> Option<Outcome> {
        if self.outcome.is_some() {
            return None;
        }
        let tick = self.confirm.observe(&self.reader.get(), Instant::now());
        self.apply(tick)
    }

    /// Ввели логин и пароль. `Some` — окно пора закрывать.
    pub fn submit(&mut self, login: &str, password: &str) -> Option<Outcome> {
        if self.outcome.is_some() {
            return None;
        }
        let tick = self.confirm.password(login, password);
        self.apply(tick)
    }

    fn apply(&mut self, tick: Tick) -> Option<Outcome> {
        if let Some(r) = tick.rejected {
            self.log_rejected(&r);
        }
        let outcome = match tick.done? {
            Done::Confirmed(person, method) => {
                let card = access_card(&person);
                match self.mode {
                    Mode::Confirm => {
                        let text = format!("Подтвердил {} в Monitor: {}", method.word(), self.what());
                        self.journal.add(Kind::Action, Some(&card), text);
                        self.outcome = Some(Status {
                            text: format!("Подтверждено: {}", person.name),
                            tone: Tone::Good,
                        });
                    }
                    Mode::SignIn => {
                        // Пропуск на считывателе пускач видит и пишет в журнал сам.
                        if method == Method::Password {
                            self.journal.add(Kind::Access, Some(&card), "Вошёл в Monitor паролем");
                        }
                        self.outcome = Some(Status { text: format!("Вход: {}", person.name), tone: Tone::Good });
                    }
                }
                // С общим логином подтвердивший и есть тот, кто сейчас работает.
                if self.confirm.is_shared() {
                    self.cfg.set_current_person(Some(&person.login));
                }
                Outcome::Confirmed(person)
            }
            Done::TimedOut => {
                let text = format!("Не подтвердил за {} с: {}", self.timeout.as_secs(), self.what());
                self.log_owner(Kind::Denied, text);
                self.outcome = Some(Status {
                    text: "Время вышло, действие отменено".into(), tone: Tone::Bad
                });
                Outcome::TimedOut
            }
        };
        Some(outcome)
    }

    fn log_rejected(&mut self, r: &Rejected) {
        let how = if r.id.is_empty() { "Пароль" } else { "Пропуск" };
        let text = match self.mode {
            Mode::Confirm => format!("{how} не подошёл для {}: {}", self.what(), r.why),
            Mode::SignIn => format!("Вход в Monitor не удался: {}", r.why),
        };
        match &r.card {
            Some(card) => self.journal.add(Kind::Denied, Some(&access_card(card)), text),
            None => self.journal.add(Kind::Denied, None, text),
        }
    }

    /// Окно закрыли, нажали «Отмена» или Esc.
    pub fn cancel(&mut self) -> Outcome {
        if self.mode == Mode::Confirm {
            let text = format!("Отменил подтверждение в Monitor: {}", self.what());
            self.log_owner(Kind::Denied, text);
        }
        self.outcome = Some(Status { text: "Отменено".into(), tone: Tone::Bad });
        Outcome::Cancelled
    }

    /// Запись от имени того, кто работает: владелец логина Monitor, а с
    /// общим логином — тот, кто вошёл последним.
    fn log_owner(&mut self, kind: Kind, text: String) {
        let person = match self.confirm.owner() {
            Some(owner) => Some(owner),
            None => self.current.as_ref(),
        };
        match person.map(access_card) {
            Some(card) => self.journal.add(kind, Some(&card), text),
            None => {
                let login = self.confirm.request().login.trim().to_string();
                let who = if login.is_empty() { "Monitor".to_string() } else { login };
                self.journal.add_unregistered(kind, &who, text);
            }
        }
    }

    pub fn view(&self) -> View {
        let r = self.confirm.request();
        let status = self.outcome.clone().unwrap_or_else(|| self.confirm.status());
        let or_password = if self.passwords() { " или войдите паролем" } else { "" };
        if self.mode == Mode::SignIn {
            let subtitle = match &self.current {
                Some(c) => format!("Monitor открыт. Сейчас работает: {}", c.name),
                None => "Monitor открыт для просмотра. Кто работает?".to_string(),
            };
            let footer = if self.outcome.is_some() {
                String::new()
            } else {
                format!("Приложите пропуск{or_password}. Без входа на каждое действие Monitor спросит пропуск")
            };
            return View { title: "Вход в Monitor".into(), subtitle, status, footer };
        }
        let title =
            if r.caption.trim().is_empty() { r.prop.clone() } else { format!("{} — {}", r.prop, r.caption.trim()) };
        let who = match (self.confirm.owner(), &self.current) {
            (Some(card), _) => format!("Monitor: {} ({})", r.login.trim(), card.name),
            (None, Some(c)) => format!("Работает: {}", c.name),
            (None, None) => format!("Monitor: {}", r.login.trim()),
        };
        let subtitle = format!("{who} · нужен уровень {} — {}", r.level.as_u8(), r.level.title());
        let left = self.confirm.remaining(Instant::now()).as_secs_f32().ceil() as u64;
        let footer = if self.outcome.is_some() {
            String::new()
        } else {
            format!("Приложите пропуск{or_password}. Осталось {left}\u{a0}с; «Отмена» или Esc — действие не выполнится")
        };
        View { title, subtitle, status, footer }
    }
}

fn access_card(c: &CardLogin) -> Card {
    Card { id: c.id.clone(), name: c.name.clone(), level: Level::from_u8(c.level).unwrap_or(Level::View) }
}

/// Без окна: для проверки на Linux и для `--console`. Строка
/// `ЛОГИН ПАРОЛЬ` на входе — вход паролем.
fn console_run(mut session: Session) -> Outcome {
    let (lines, input) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { return };
            if lines.send(line).is_err() {
                return;
            }
        }
    });
    let mut last = String::new();
    let v = session.view();
    println!("{}\n{}\n{}", v.title, v.subtitle, v.footer);
    loop {
        let mut outcome = session.tick();
        if outcome.is_none()
            && let Ok(line) = input.try_recv()
        {
            let mut words = line.split_whitespace();
            let (login, password) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
            outcome = session.submit(login, password);
        }
        let v = session.view();
        if v.status.text != last {
            println!("{}", v.status.text);
            last = v.status.text;
        }
        if let Some(outcome) = outcome {
            return outcome;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn show_error(text: &str) {
    #[cfg(windows)]
    win::error_box(text);
    #[cfg(not(windows))]
    eprintln!("rfid-confirm: {text}");
}
