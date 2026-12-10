//! WebSocket `ws://127.0.0.1:8090/ws`: клиент спрашивает, сервис отвечает.
//!
//! Запрос:   `{"cmd":"state"}`
//! Ответ:    `{"reader":1,"card":1,"number":"0001234562","kind":"odrfid","info":"COM3 · S/N …"}`
//!           `reader` — считыватель на связи (1/0), `card` — пропуск лежит (1/0),
//!           `number` — номер пропуска или пустая строка, `kind` — `odrfid` или `sim`,
//!           `info` — порт и S/N, а без считывателя — причина.
//! Имитатор: `{"cmd":"sim_card","card":"0001234562"}` (`null` — убрать карту),
//!           в ответ приходит состояние. Работает, только если сервис запущен с `--sim`.
//! Ошибка:   `{"error":"…"}`

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::reader::SharedReader;

#[derive(Clone)]
pub struct WsState {
    pub reader: SharedReader,
    /// Станет `true`, когда сервис останавливается: клиентов надо отпустить.
    pub closing: watch::Receiver<bool>,
    pub allowed_origins: Arc<Vec<String>>,
    /// Сколько клиентов подключено сейчас.
    pub clients: Arc<watch::Sender<usize>>,
}

/// Клиент на связи, пока жив этот объект.
struct Counted(Arc<watch::Sender<usize>>);

impl Counted {
    fn new(clients: &Arc<watch::Sender<usize>>) -> Self {
        clients.send_modify(|n| *n += 1);
        Self(clients.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// Завершается, когда клиенты были, а теперь их нет уже `grace`. До
/// первого клиента ждёт сколько угодно; кто переподключился за `grace` —
/// тот не ушёл.
pub async fn clients_gone(mut count: watch::Receiver<usize>, grace: Duration) {
    if count.wait_for(|n| *n > 0).await.is_err() {
        return std::future::pending().await;
    }
    loop {
        if count.wait_for(|n| *n == 0).await.is_err() {
            return std::future::pending().await;
        }
        let back = tokio::time::timeout(grace, count.wait_for(|n| *n > 0)).await.map(|r| r.is_ok());
        match back {
            Err(_) => return,
            Ok(true) => {}
            Ok(false) => return std::future::pending().await,
        }
    }
}

pub fn router(state: WsState) -> Router {
    Router::new().route("/ws", get(upgrade)).with_state(state)
}

async fn upgrade(
    ws: WebSocketUpgrade,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<WsState>,
) -> Response {
    // Браузер всегда присылает Origin, программа-клиент — нет. На WebSocket
    // не действует CORS, и без этой проверки любая открытая в браузере
    // страница могла бы читать номера пропусков.
    if let Some(origin) = headers.get(header::ORIGIN) {
        let origin = origin.to_str().unwrap_or("?");
        if !state.allowed_origins.iter().any(|o| o == origin) {
            tracing::warn!("отказ: подключение со страницы {origin} ({addr})");
            return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
        }
    }
    ws.on_upgrade(move |socket| serve_client(socket, addr, state))
}

async fn serve_client(mut socket: WebSocket, addr: SocketAddr, mut state: WsState) {
    let _counted = Counted::new(&state.clients);
    tracing::info!("клиент подключился: {addr}");
    let why = loop {
        tokio::select! {
            msg = socket.recv() => match msg {
                Some(Ok(Message::Text(text))) => {
                    let reply = handle(&text, &state.reader);
                    if let Err(e) = socket.send(Message::Text(reply.into())).await {
                        break format!("обрыв связи ({e})");
                    }
                }
                Some(Ok(Message::Close(_))) | None => break "отключился".to_string(),
                // На ping axum отвечает сам.
                Some(Ok(_)) => {}
                Some(Err(e)) => break format!("обрыв связи ({e})"),
            },
            _ = state.closing.changed() => {
                let _ = socket.send(Message::Close(None)).await;
                break "сервис останавливается".to_string();
            }
        }
    };
    tracing::info!("клиент {addr}: {why}");
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    State,
    SimCard { card: Option<String> },
}

#[derive(Debug, Serialize)]
struct StateReply<'a> {
    reader: u8,
    card: u8,
    number: &'a str,
    kind: &'a str,
    info: &'a str,
}

/// Один запрос → один ответ (JSON).
fn handle(text: &str, reader: &SharedReader) -> String {
    let request = match serde_json::from_str::<Request>(text) {
        Ok(r) => r,
        Err(e) => return error(&format!("непонятный запрос: {e}")),
    };
    match request {
        Request::State => {}
        Request::SimCard { card } => {
            if reader.get().kind != "sim" {
                return error("имитатор выключен: сервис запущен с настоящим считывателем");
            }
            let card = card.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
            match &card {
                Some(id) => tracing::info!("имитатор: карта положена {id}"),
                None => tracing::info!("имитатор: карта убрана"),
            }
            reader.update(|v| v.card = card);
        }
    }
    state_json(reader)
}

fn state_json(reader: &SharedReader) -> String {
    let v = reader.get();
    // Без связи со считывателем карты на нём для клиента нет.
    let number = if v.connected { v.card.as_deref().unwrap_or("") } else { "" };
    let info = if v.connected {
        v.info.as_str()
    } else {
        v.error.as_deref().unwrap_or("ожидание подключения")
    };
    let reply = StateReply {
        reader: v.connected as u8,
        card: !number.is_empty() as u8,
        number,
        kind: v.kind,
        info,
    };
    serde_json::to_string(&reply).expect("ответ сериализуется")
}

fn error(text: &str) -> String {
    serde_json::json!({ "error": text }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn sim() -> SharedReader {
        let r = SharedReader::new("sim");
        r.update(|v| {
            v.connected = true;
            v.info = "имитатор".into();
        });
        r
    }

    fn ask(reader: &SharedReader, request: &str) -> Value {
        serde_json::from_str(&handle(request, reader)).unwrap()
    }

    #[test]
    fn state_without_card() {
        let reply = ask(&sim(), r#"{"cmd":"state"}"#);
        assert_eq!(
            reply,
            json!({"reader": 1, "card": 0, "number": "", "kind": "sim", "info": "имитатор"})
        );
    }

    #[test]
    fn sim_card_put_and_remove() {
        let r = sim();
        let reply = ask(&r, r#"{"cmd":"sim_card","card":" 0001234562 "}"#);
        assert_eq!((reply["card"].clone(), reply["number"].clone()), (json!(1), json!("0001234562")));
        assert_eq!(ask(&r, r#"{"cmd":"state"}"#)["number"], "0001234562");
        let reply = ask(&r, r#"{"cmd":"sim_card","card":null}"#);
        assert_eq!((reply["card"].clone(), reply["number"].clone()), (json!(0), json!("")));
    }

    #[test]
    fn no_reader_means_no_card() {
        let r = SharedReader::new("odrfid");
        r.update(|v| {
            v.card = Some("0001234562".into());
            v.error = Some("считыватель не подключён".into());
        });
        let reply = ask(&r, r#"{"cmd":"state"}"#);
        assert_eq!(
            reply,
            json!({"reader": 0, "card": 0, "number": "", "kind": "odrfid", "info": "считыватель не подключён"})
        );
    }

    #[test]
    fn sim_card_refused_with_real_reader() {
        let r = SharedReader::new("odrfid");
        let reply = ask(&r, r#"{"cmd":"sim_card","card":"1"}"#);
        assert!(reply["error"].as_str().unwrap().contains("имитатор выключен"));
        assert_eq!(r.get().card, None);
    }

    #[tokio::test]
    async fn exits_only_after_last_client_is_gone() {
        let grace = Duration::from_millis(150);
        let clients = Arc::new(watch::Sender::new(0usize));
        let gone = tokio::spawn(clients_gone(clients.subscribe(), grace));
        let wait = |ms| tokio::time::sleep(Duration::from_millis(ms));

        // До первого клиента не завершается.
        wait(300).await;
        assert!(!gone.is_finished());
        let first = Counted::new(&clients);
        let second = Counted::new(&clients);
        drop(first);
        wait(300).await;
        assert!(!gone.is_finished(), "один клиент ещё на связи");

        // Переподключился за grace — не ушёл.
        drop(second);
        wait(50).await;
        let again = Counted::new(&clients);
        wait(300).await;
        assert!(!gone.is_finished());

        drop(again);
        tokio::time::timeout(Duration::from_secs(2), gone).await.expect("завершился").unwrap();
        assert_eq!(*clients.borrow(), 0);
    }

    #[test]
    fn bad_request() {
        let reply = ask(&sim(), r#"{"cmd":"open_all"}"#);
        assert!(reply["error"].as_str().unwrap().starts_with("непонятный запрос"));
        let reply = ask(&sim(), "state?");
        assert!(reply["error"].is_string());
    }
}
