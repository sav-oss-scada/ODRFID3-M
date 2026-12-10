//! Сервис считывателя пропусков ODRFID3-M.
//!
//! Раз в секунду проверяет считыватель и по WebSocket отвечает клиенту
//! (программе пульта), что на нём сейчас: считыватель 1/0, пропуск 1/0,
//! номер. Решать, пускать ли человека, — дело клиента.
//!
//! Запуск: `rfid-service [service.toml] [--sim] [--exit-with-clients]`.
//! Окно консоли — это окно событий: туда пишется, что происходит со
//! считывателем и клиентами.
//! `--sim` — вместо считывателя имитатор, карту кладёт клиент.
//! `--exit-with-clients` — завершиться, когда последний клиент отключился
//! и за [`UNUSED_GRACE`] никто не подключился (так monitor.bat закрывает
//! сервис вместе с пускачом Monitor).

mod config;
mod reader;
mod ws;

use rfid_common::console;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::sync::watch;

use crate::config::{Config, ReaderConfig};
use crate::reader::SharedReader;
use crate::ws::WsState;

/// Сколько ждать после ухода последнего клиента: клиент переподключается
/// через 2 с, такой обрыв уходом не считается.
const UNUSED_GRACE: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() {
    console::init("RFID-сервис: события");
    if let Err(e) = run().await {
        tracing::error!("{e:#}");
        console::wait_before_close();
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let sim = args.iter().any(|a| a == "--sim");
    let exit_with_clients = args.iter().any(|a| a == "--exit-with-clients");
    if let Some(bad) = args.iter().find(|a| a.starts_with("--") && *a != "--sim" && *a != "--exit-with-clients") {
        bail!("неизвестный ключ {bad}; есть --sim, --exit-with-clients");
    }
    let config_path =
        args.iter().find(|a| !a.starts_with("--")).map(PathBuf::from).unwrap_or("service.toml".into());

    let mut cfg = Config::load(&config_path)?;
    if sim {
        cfg.reader = ReaderConfig::Sim;
    }
    let poll = Duration::from_millis(cfg.poll_interval_ms);

    let listener = tokio::net::TcpListener::bind(&cfg.listen)
        .await
        .with_context(|| format!("не удалось занять {}", cfg.listen))?;
    let addr = listener.local_addr()?;
    if !addr.ip().is_loopback() {
        // Сервис отдаёт номера пропусков без проверки, кто спрашивает.
        bail!("listen = {addr}: сервис можно открыть только на 127.0.0.1");
    }

    let (reader, odrfid) = match &cfg.reader {
        ReaderConfig::Odrfid { port, serial, disable_keyboard } => {
            let shared = SharedReader::new("odrfid");
            let target = reader::ReaderTarget { port: port.clone(), serial: serial.clone() };
            let handle = reader::spawn_odrfid(target, *disable_keyboard, poll, shared.clone());
            (shared, Some(handle))
        }
        ReaderConfig::Sim => {
            let shared = SharedReader::new("sim");
            shared.update(|v| {
                v.connected = true;
                v.info = "имитатор".into();
            });
            (shared, None)
        }
    };

    tracing::info!(
        "сервис запущен: ws://{addr}/ws, {}",
        if odrfid.is_some() { "считыватель ODRFID3-M" } else { "имитатор считывателя" }
    );
    tracing::info!("остановить: Ctrl+C или закрыть окно");
    if exit_with_clients {
        tracing::info!("сервис закроется сам, когда отключится последний клиент");
    }

    let (closing_tx, closing_rx) = watch::channel(false);
    let clients = Arc::new(watch::Sender::new(0usize));
    let unused = clients.subscribe();
    let state = WsState {
        reader,
        closing: closing_rx,
        allowed_origins: Arc::new(cfg.allowed_origins.clone()),
        clients,
    };
    axum::serve(listener, ws::router(state).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move {
            let unused = async {
                if exit_with_clients {
                    ws::clients_gone(unused, UNUSED_GRACE).await;
                    tracing::info!("клиентов нет {} с", UNUSED_GRACE.as_secs());
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = unused => {}
            }
            tracing::info!("остановка");
            // Открытые WebSocket иначе держали бы сервер вечно.
            let _ = closing_tx.send(true);
        })
        .await?;

    if let Some(handle) = odrfid {
        // Вернуть считывателю клавиатуру и прежний режим.
        tokio::task::spawn_blocking(move || handle.shutdown()).await?;
    }
    Ok(())
}

/// Ctrl+C или SIGTERM (systemd, `kill`).
#[cfg(unix)]
async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("обработчик SIGTERM");
    tokio::select! {
        _ = ctrl_c => {}
        _ = term.recv() => {}
    }
}

/// Ctrl+C, Ctrl+Break, закрытие окна консоли, выход из Windows.
/// После закрытия окна Windows даёт программе лишь несколько секунд —
/// этого хватает, чтобы вернуть считывателю прежний режим.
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
