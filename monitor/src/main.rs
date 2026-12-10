//! Пускач Monitor по пропуску.
//!
//! Держит открытым Monitor (старая SCADA) под логином EasyServer того, чей
//! пропуск лежит на считывателе, и ведёт журнал, кто что делал: события
//! пропуска, открытие и закрытие Monitor, вход в EasyServer и записи в теги
//! из журналов самого EasyServer.
//!
//! С общим логином (`[monitor] login`) Monitor открывается сразу под ним и
//! не перезапускается; поверх него — окно входа (пропуск или пароль), кто
//! работает, решает пропуск. Закрыли Monitor — пускач завершается.
//!
//! Запуск: `rfid-monitor [monitor.toml] [--sim]`. Окно консоли — окно событий.
//! `--sim` — сервис запущен с имитатором (`rfid-service --sim`), пропуск
//! кладётся вводом в этом окне.
//! `rfid-monitor [monitor.toml] --csv [файл.csv]` — выгрузить журнал для Excel.
//! `rfid-monitor [monitor.toml] --confirm-install [проект.mpr] [--only A5HL*.ST,…]` —
//! вписать в проект подтверждение действий пропуском (`rfid-confirm`);
//! `--confirm-remove [проект.mpr]` — убрать, `--confirm-list [проект.mpr]` — показать.
//! `rfid-monitor --password` — строка `password = "…"` для `monitor.toml`.

mod easylog;
mod launcher;
mod process;
mod project;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use rfid_common::access::Access;
use rfid_common::journal::{self, Journal, Kind};
use rfid_common::service::SharedReader;
use rfid_common::{console, service};
use tokio::time::MissedTickBehavior;

// Настройки общие с rfid-confirm, поэтому живут в библиотеке пакета.
use crate::config::{CardLogin, Config};
use crate::easylog::{EasyLogs, Follower};
use crate::launcher::{Launcher, Shared};
use crate::process::Processes;
use rfid_monitor::config;

/// При закрытии окна консоли Windows ждёт программу лишь несколько секунд.
const SHUTDOWN_CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

#[tokio::main]
async fn main() {
    console::init("Пускач Monitor: события");
    if let Err(e) = run().await {
        tracing::error!("{e:#}");
        console::wait_before_close();
        std::process::exit(1);
    }
}

#[derive(Debug, PartialEq)]
struct Args {
    config: PathBuf,
    /// `Some(None)` — выгрузить CSV рядом с журналом.
    csv: Option<Option<PathBuf>>,
    sim: bool,
    project: Option<project::Command>,
    /// Сделать строку пароля для `monitor.toml`.
    password: bool,
}

async fn run() -> anyhow::Result<()> {
    let args = parse_args(&std::env::args().skip(1).collect::<Vec<_>>())?;
    if args.password {
        return make_password();
    }
    let cfg = Config::load(&args.config)?;

    if let Some(out) = args.csv {
        let out = out.unwrap_or_else(|| cfg.journal_file.with_extension("csv"));
        return export_csv(&cfg.journal_file, &out);
    }
    if let Some(cmd) = &args.project {
        return project::run(cmd, &cfg);
    }

    let place = args.config.display();
    if !cfg.monitor.exe.is_file() {
        bail!("нет файла Monitor: {} ([monitor] exe в {place})", cfg.monitor.exe.display());
    }
    if !cfg.monitor.project.is_file() {
        bail!("нет файла проекта: {} ([monitor] project в {place})", cfg.monitor.project.display());
    }
    let mut journal = Journal::open(&cfg.journal_file)?;
    tracing::info!("журнал: {}", cfg.journal_file.display());
    let mut processes = Processes::new(&cfg.monitor);
    let shared = cfg.shared_login().map(|login| Shared { login: login.to_string(), person_file: cfg.person_file() });
    match &shared {
        Some(s) => {
            tracing::info!("Monitor: {} {}", cfg.monitor.exe.display(), processes.args(&s.login).join(" "));
            tracing::info!(
                "общий логин {}: кто работает — по пропуску или паролю, Monitor не перезапускается",
                s.login
            );
            let confirm = std::env::current_exe()
                .context("не удалось узнать, где лежит пускач")?
                .with_file_name(if cfg!(windows) { "rfid-confirm.exe" } else { "rfid-confirm" });
            let config = std::path::absolute(&args.config).unwrap_or_else(|_| args.config.clone());
            processes = processes.with_sign_in(confirm, config);
        }
        None => tracing::info!("Monitor: {} {}", cfg.monitor.exe.display(), processes.args("<логин>").join(" ")),
    }

    let mut easylogs = cfg.easyserver.logs_dir.as_deref().map(EasyLogs::open);
    match &easylogs {
        Some(logs) => {
            for file in logs.files() {
                tracing::info!("журнал EasyServer: {}", file.display());
            }
        }
        None => tracing::warn!("[easyserver] logs_dir не задан: что делали в Monitor, в журнал не попадёт"),
    }
    // Подтверждения пропуском пишет rfid-confirm в свой файл; переносим их сюда.
    let mut confirms =
        Follower::new(cfg.confirm.journal_file.clone(), ("журнал подтверждений", "журнала подтверждений"));
    confirms.skip_to_end();

    let project = cfg.monitor.project.file_name().unwrap_or_default().to_string_lossy();
    journal.add(Kind::System, None, format!("Пускач Monitor запущен: проект {project}, сервер {}", cfg.monitor.server));
    let access = Access::new(&cfg.card_configs(), Duration::from_secs(cfg.grace_seconds));
    let close_timeout = Duration::from_secs(cfg.monitor.close_timeout_seconds);
    let mut launcher = Launcher::new(access, journal, processes, &cfg.cards, close_timeout, shared);

    let poll = Duration::from_millis(cfg.poll_interval_ms);
    let reader = service::spawn(cfg.service_url.clone(), poll);
    tracing::info!("сервис считывателя: {}", cfg.service_url);
    if args.sim {
        sim_input(reader.clone(), cfg.cards.clone());
    }
    tracing::info!("остановить: Ctrl+C или закрыть окно (Monitor тоже закроется)");

    let mut interval = tokio::time::interval(poll);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = interval.tick() => {}
            _ = reader.changed.notified() => {}
        }
        launcher.tick(&reader.get(), Instant::now()).await;
        if let Some(logs) = &mut easylogs {
            let events = logs.poll();
            launcher.log_server(events);
        }
        let entries: Vec<_> = confirms.read_new().iter().filter_map(|l| journal::parse_line(l)).collect();
        launcher.log_confirm(&entries);
        if launcher.finished() {
            tracing::info!("Monitor закрыт — пускач завершает работу");
            break;
        }
    }

    tracing::info!("остановка");
    launcher.shutdown(SHUTDOWN_CLOSE_TIMEOUT.min(close_timeout)).await;
    if let Some(logs) = &mut easylogs {
        // Выход из EasyServer после закрытия Monitor.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let events = logs.poll();
        launcher.log_server(events);
    }
    Ok(())
}

fn parse_args(args: &[String]) -> anyhow::Result<Args> {
    let mut config = None;
    let mut csv = None;
    let mut sim = false;
    let mut password = false;
    let mut project: Option<project::Command> = None;
    let mut only = Vec::new();
    let mut it = args.iter().peekable();
    while let Some(arg) = it.next() {
        let action = match arg.as_str() {
            "--confirm-install" => Some(project::Action::Install),
            "--confirm-remove" => Some(project::Action::Remove),
            "--confirm-list" => Some(project::Action::List),
            _ => None,
        };
        if let Some(action) = action {
            let file = it.next_if(|a| a.to_lowercase().ends_with(".mpr")).map(PathBuf::from);
            project = Some(project::Command { action, project: file, only: Vec::new() });
            continue;
        }
        match arg.as_str() {
            "--csv" => csv = Some(it.next_if(|a| !a.starts_with("--")).map(PathBuf::from)),
            "--sim" => sim = true,
            "--password" => password = true,
            "--only" => {
                let list = it.next().context("после --only нужен список: A5HL*.ST,A2HL*.ST")?;
                only.extend(list.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from));
            }
            a if a.starts_with("--") => bail!(
                "неизвестный ключ {a}; есть --sim, --csv [файл], --confirm-install [проект] [--only …], \
                 --confirm-remove [проект], --confirm-list [проект], --password"
            ),
            a if config.is_none() => config = Some(PathBuf::from(a)),
            a => bail!("лишний аргумент {a}"),
        }
    }
    if !only.is_empty() {
        match project.as_mut() {
            Some(cmd) if cmd.action == project::Action::Install => cmd.only = only,
            _ => bail!("--only бывает только с --confirm-install"),
        }
    }
    Ok(Args { config: config.unwrap_or_else(|| "monitor.toml".into()), csv, sim, project, password })
}

/// Спросить пароль дважды и напечатать строку для `monitor.toml`.
fn make_password() -> anyhow::Result<()> {
    println!("Пароль для входа в Monitor без пропуска. В monitor.toml попадёт не он, а его хеш.");
    let first = read_secret("Пароль: ")?;
    if first.chars().count() < 4 {
        bail!("пароль короче 4 символов");
    }
    if read_secret("Ещё раз: ")? != first {
        bail!("пароли не совпали");
    }
    let line = rfid_monitor::password::hash(&first)?;
    println!();
    println!("Вставьте эту строку в monitor.toml в раздел [[cards]] нужного человека:");
    println!();
    println!("password = \"{line}\"");
    println!();
    Ok(())
}

/// Строка с консоли; в Windows — без эха, чтобы пароль не остался на экране.
fn read_secret(prompt: &str) -> anyhow::Result<String> {
    use std::io::Write;
    print!("{prompt}");
    std::io::stdout().flush()?;
    let _echo = console_echo_off();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).context("не удалось прочитать пароль")?;
    println!();
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Выключить эхо консоли до конца области видимости.
#[cfg(windows)]
fn console_echo_off() -> impl Drop {
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
    };
    struct Restore(windows_sys::Win32::Foundation::HANDLE, u32);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: дескриптор консоли процесса, режим — прежний.
            unsafe { SetConsoleMode(self.0, self.1) };
        }
    }
    // SAFETY: стандартный ввод процесса; если это не консоль, вызовы вернут ошибку.
    unsafe {
        let input = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0u32;
        GetConsoleMode(input, &mut mode);
        SetConsoleMode(input, mode & !ENABLE_ECHO_INPUT);
        Restore(input, mode)
    }
}

#[cfg(not(windows))]
fn console_echo_off() -> impl Drop {
    struct Nothing;
    impl Drop for Nothing {
        fn drop(&mut self) {}
    }
    Nothing
}

/// Имитатор: пропуск кладётся вводом в окне пускача. Номер из списка или
/// номер пропуска — положить, пустая строка — убрать.
fn sim_input(reader: SharedReader, cards: Vec<CardLogin>) {
    tracing::info!("имитатор: введите номер из списка и Enter — положить пропуск, пустой Enter — убрать");
    for (i, c) in cards.iter().enumerate() {
        let card =
            if c.id.is_empty() { "без пропуска".to_string() } else { format!("пропуск {}", c.id) };
        tracing::info!("  {} — {} (уровень {}, логин {}, {card})", i + 1, c.name, c.level, c.login);
    }
    std::thread::spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            match std::io::stdin().read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let input = line.trim();
            let card = match input.parse::<usize>() {
                _ if input.is_empty() => None,
                Ok(n) if (1..=cards.len()).contains(&n) => Some(cards[n - 1].id.clone()),
                _ => Some(input.to_string()),
            };
            match &card {
                Some(id) => tracing::info!("имитатор: кладу пропуск {id}"),
                None => tracing::info!("имитатор: убираю пропуск"),
            }
            reader.sim_card(card);
        }
    });
}

fn export_csv(journal_file: &Path, out: &Path) -> anyhow::Result<()> {
    let entries = journal::read_all(journal_file)?;
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("не удалось создать папку {}", dir.display()))?;
    }
    std::fs::write(out, journal::to_csv(&entries)).with_context(|| format!("не удалось записать {}", out.display()))?;
    println!("Журнал выгружен: {} (записей: {})", out.display(), entries.len());
    Ok(())
}

/// Ctrl+C или SIGTERM.
#[cfg(unix)]
async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("обработчик SIGTERM");
    tokio::select! {
        _ = ctrl_c => {}
        _ = term.recv() => {}
    }
}

/// Ctrl+C, Ctrl+Break, закрытие окна консоли, выход из Windows.
#[cfg(windows)]
async fn shutdown_signal() {
    use tokio::signal::windows;
    let mut ctrl_break = windows::ctrl_break().expect("обработчик Ctrl+Break");
    let mut close = windows::ctrl_close().expect("обработчик закрытия окна");
    let mut shutdown = windows::ctrl_shutdown().expect("обработчик выключения");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = ctrl_break.recv() => {}
        _ = close.recv() => {}
        _ = shutdown.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(list: &[&str]) -> anyhow::Result<Args> {
        parse_args(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn arguments() {
        let a = parse(&[]).unwrap();
        assert_eq!(a, Args { config: "monitor.toml".into(), csv: None, sim: false, project: None, password: false });
        let a = parse(&["my.toml", "--csv"]).unwrap();
        assert_eq!(a, Args { config: "my.toml".into(), csv: Some(None), sim: false, project: None, password: false });
        let a = parse(&["--csv", "out.csv", "--sim"]).unwrap();
        let want = Args {
            config: "monitor.toml".into(),
            csv: Some(Some("out.csv".into())),
            sim: true,
            project: None,
            password: false,
        };
        assert_eq!(a, want);
        assert!(parse(&["monitor.toml", "--password"]).unwrap().password);
        assert!(parse(&["--test"]).is_err());
        assert!(parse(&["a.toml", "b.toml"]).is_err());

        let a = parse(&["m.toml", "--confirm-install", "D:\\P\\T1.MPR", "--only", "A5HL*.ST, A2HL*.ST"]).unwrap();
        let cmd = a.project.unwrap();
        assert_eq!(a.config, PathBuf::from("m.toml"));
        assert_eq!(cmd.action, project::Action::Install);
        assert_eq!(cmd.project, Some(PathBuf::from("D:\\P\\T1.MPR")));
        assert_eq!(cmd.only, ["A5HL*.ST", "A2HL*.ST"]);
        let a = parse(&["--confirm-list", "m.toml"]).unwrap();
        assert_eq!((a.project.unwrap().project, a.config), (None, PathBuf::from("m.toml")));
        assert!(parse(&["--confirm-remove", "--only", "X.Y"]).is_err());
    }
}
