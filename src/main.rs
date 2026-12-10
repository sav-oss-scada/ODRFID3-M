//! Пульт клапанов с доступом по RFID-пропуску.
//!
//! Запуск: `rfid-valve-panel [config.toml]`. Со считывателем пульт сам не
//! работает: раз в секунду спрашивает о нём сервис `rfid-service` по
//! WebSocket и по ответу решает, пускать ли человека. Имитатор считывателя
//! включается в сервисе: `rfid-service --sim`.

mod api;
mod app;
mod config;
mod plant;

// Пропуска, доступ, журнал и связь с сервисом — общие с пускачем Monitor.
use rfid_common::{access, journal, service};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tokio::time::MissedTickBehavior;
use tracing_subscriber::EnvFilter;

use crate::access::Access;
use crate::app::App;
use crate::config::Config;
use crate::journal::Journal;
use crate::plant::Store;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        // Консоль Windows без включённого VT-режима показывает escape-коды
        // цвета как мусор.
        .with_ansi(cfg!(not(windows)))
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--sim") {
        tracing::warn!("--sim больше не нужен: имитатор включается в сервисе (rfid-service --sim)");
    }
    let config_path =
        args.iter().find(|a| !a.starts_with("--")).map(PathBuf::from).unwrap_or("config.toml".into());

    let cfg = Config::load(&config_path)?;
    let store = Store::new(&cfg.data_file);
    let plant = store.load_or_seed()?;
    let journal = Journal::open(&cfg.journal_file)?;
    tracing::info!("журнал: {}", cfg.journal_file.display());
    let access = Access::new(&cfg.cards, Duration::from_secs(cfg.grace_seconds));
    let poll = Duration::from_millis(cfg.poll_interval_ms);

    let reader = service::spawn(cfg.service_url.clone(), poll);
    let app = Arc::new(App::new(access, plant, store, journal, reader));

    // Пересчёт доступа: раз в период (идёт отсчёт) и сразу после ответа сервиса.
    let ticker = app.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(poll);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                _ = ticker.reader.changed.notified() => {}
            }
            ticker.tick();
        }
    });

    let listener = tokio::net::TcpListener::bind(&cfg.listen)
        .await
        .with_context(|| format!("не удалось занять {}", cfg.listen))?;
    tracing::info!("пульт клапанов: http://{}", cfg.listen);

    let stopping = app.clone();
    axum::serve(listener, api::router(app, &cfg.web_dir))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            tracing::info!("остановка");
            stopping.begin_shutdown();
        })
        .await?;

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
