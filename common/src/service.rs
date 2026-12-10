//! Связь с сервисом считывателя (`rfid-service`) по WebSocket.
//!
//! Раз в период опроса спрашиваем `{"cmd":"state"}`, в ответ приходит
//! `{"reader":1,"card":1,"number":"0001234562","kind":"odrfid","info":"…"}`.
//! Ответ кладём в общий [`ReaderView`]; решает по нему программа-клиент.
//! Нет связи с сервисом — считыватель считается отключённым, пропуск убранным.
//! Протокол описан в `service/src/ws.rs`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio::time::{MissedTickBehavior, timeout};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const REPLY_TIMEOUT: Duration = Duration::from_secs(1);
const RECONNECT_PAUSE: Duration = Duration::from_secs(2);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug, Clone, Default)]
pub struct ReaderView {
    /// `odrfid` или `sim` — как запущен сервис.
    pub kind: String,
    /// Есть связь с сервисом.
    pub service: bool,
    /// Считыватель на связи (по словам сервиса).
    pub connected: bool,
    /// Порт и S/N считывателя — для строки состояния.
    pub info: String,
    /// Почему нет считывателя или сервиса.
    pub error: Option<String>,
    /// Номер карты на считывателе.
    pub card: Option<String>,
}

/// Последний ответ сервиса + будильник для основного цикла, чтобы
/// вход по пропуску не ждал следующего такта.
#[derive(Clone)]
pub struct SharedReader {
    view: Arc<Mutex<ReaderView>>,
    pub changed: Arc<Notify>,
    sim: mpsc::UnboundedSender<Option<String>>,
}

impl SharedReader {
    pub fn get(&self) -> ReaderView {
        self.view.lock().unwrap().clone()
    }

    fn update(&self, f: impl FnOnce(&mut ReaderView)) {
        f(&mut self.view.lock().unwrap());
        self.changed.notify_one();
    }

    /// Имитатор: попросить сервис положить карту на «считыватель» (`None` — убрать).
    pub fn sim_card(&self, card: Option<String>) {
        let _ = self.sim.send(card);
    }
}

/// Запустить связь с сервисом; она сама переподключается.
pub fn spawn(url: String, poll: Duration) -> SharedReader {
    let (sim_tx, sim_rx) = mpsc::unbounded_channel();
    let shared = SharedReader {
        // Пока идёт первое подключение, ошибки нет: `service = false, error = None`.
        view: Arc::new(Mutex::new(ReaderView::default())),
        changed: Arc::new(Notify::new()),
        sim: sim_tx,
    };
    tokio::spawn(run(url, poll, shared.clone(), sim_rx));
    shared
}

async fn run(url: String, poll: Duration, shared: SharedReader, mut sim_rx: mpsc::UnboundedReceiver<Option<String>>) {
    // Пока сервиса нет, попытка идёт каждые 2 с; одну и ту же причину не повторяем.
    let mut last_error: Option<String> = None;
    loop {
        let error = match session(&url, poll, &shared, &mut sim_rx).await {
            Ok(()) => "сервис закрыл соединение".to_string(),
            Err(e) => format!("{e:#}"),
        };
        if shared.get().service || last_error.as_ref() != Some(&error) {
            tracing::warn!("сервис считывателя {url}: {error}");
        }
        last_error = Some(error.clone());
        shared.update(|v| {
            v.service = false;
            v.connected = false;
            v.card = None;
            v.info.clear();
            v.error = Some(error);
        });
        // Карты имитатора, «положенные» без связи, не копим.
        while sim_rx.try_recv().is_ok() {}
        tokio::time::sleep(RECONNECT_PAUSE).await;
    }
}

/// Одно подключение: от соединения до обрыва.
async fn session(
    url: &str,
    poll: Duration,
    shared: &SharedReader,
    sim_rx: &mut mpsc::UnboundedReceiver<Option<String>>,
) -> anyhow::Result<()> {
    let (mut ws, _) =
        timeout(CONNECT_TIMEOUT, connect_async(url)).await.context("сервис не ответил")?.map_err(connect_error)?;
    tracing::info!("на связи с сервисом считывателя {url}");

    let mut interval = tokio::time::interval(poll);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let request = tokio::select! {
            _ = interval.tick() => json!({ "cmd": "state" }),
            Some(card) = sim_rx.recv() => json!({ "cmd": "sim_card", "card": card }),
        };
        ws.send(Message::Text(request.to_string().into())).await.context("отправка запроса")?;
        let text = timeout(REPLY_TIMEOUT, next_text(&mut ws)).await.context("сервис не ответил за 1 с")??;
        let reply: Reply = serde_json::from_str(&text).with_context(|| format!("непонятный ответ: {text}"))?;
        if let Some(e) = reply.error {
            // Например, команда имитатора, а сервис запущен со считывателем.
            tracing::warn!("сервис считывателя: {e}");
            continue;
        }
        shared.update(|v| {
            let connected = reply.reader == 1;
            v.kind = reply.kind;
            v.service = true;
            v.connected = connected;
            v.card = (connected && reply.card == 1 && !reply.number.is_empty()).then_some(reply.number);
            if connected {
                v.info = reply.info;
                v.error = None;
            } else {
                v.info.clear();
                v.error = Some(reply.info).filter(|s| !s.is_empty());
            }
        });
    }
}

/// Причина для оператора, без повторов вложенных ошибок.
fn connect_error(e: WsError) -> anyhow::Error {
    match e {
        WsError::Io(io) if io.kind() == std::io::ErrorKind::ConnectionRefused => {
            anyhow!("сервис не запущен")
        }
        WsError::Io(io) => anyhow!("не удалось подключиться: {io}"),
        WsError::Http(resp) => anyhow!("сервис отказал в подключении: HTTP {}", resp.status()),
        other => anyhow!("не удалось подключиться: {other}"),
    }
}

async fn next_text(ws: &mut Socket) -> anyhow::Result<String> {
    while let Some(msg) = ws.next().await {
        match msg.context("чтение ответа")? {
            Message::Text(text) => return Ok(text.to_string()),
            Message::Close(_) => bail!("сервис закрыл соединение"),
            _ => {}
        }
    }
    bail!("сервис закрыл соединение")
}

#[derive(Debug, Deserialize)]
struct Reply {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    reader: u8,
    #[serde(default)]
    card: u8,
    #[serde(default)]
    number: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    info: String,
}
