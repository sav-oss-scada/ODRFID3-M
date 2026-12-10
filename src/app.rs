//! Состояние пульта: доступ, проекты, журнал. Снимок состояния уходит в
//! браузер через SSE после каждого изменения и раз в период опроса.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Serialize;
use tokio::sync::watch;

use crate::access::{Access, AccessEvent, Card, Level, Session};
use crate::journal::{Entry, Journal, Kind};
use crate::plant::{Plant, PlantError, ProjectView, Store, now_ms};
use crate::service::SharedReader;

/// Сколько последних записей журнала уходит в браузер со снимком.
const JOURNAL_SEND: usize = 60;

pub struct Core {
    pub access: Access,
    pub plant: Plant,
    store: Store,
    journal: Journal,
    /// (есть связь с сервисом, считыватель на связи) — для записей в журнал.
    reader_link: Option<(bool, bool)>,
}

/// Ошибка запроса с текстом для оператора.
#[derive(Debug)]
pub enum ApiError {
    Forbidden(String),
    NotFound(String),
    Invalid(String),
    Internal(String),
}

impl From<PlantError> for ApiError {
    fn from(e: PlantError) -> Self {
        match e {
            PlantError::NotFound(_) => Self::NotFound(e.to_string()),
            PlantError::Invalid(msg) => Self::Invalid(msg),
        }
    }
}

impl Core {
    pub fn log(&mut self, kind: Kind, who: Option<&Card>, text: impl Into<String>) {
        self.journal.add(kind, who, text);
    }

    fn log_access(&mut self, event: AccessEvent) {
        let (who, text) = event.describe(self.access.grace());
        let who = who.cloned();
        self.log(Kind::Access, who.as_ref(), text);
    }

    pub fn save(&self) -> Result<(), ApiError> {
        self.store.save(&self.plant).map_err(|e| {
            tracing::error!("не удалось сохранить проекты: {e:#}");
            ApiError::Internal(format!("Не удалось сохранить: {e}"))
        })
    }
}

#[derive(Serialize)]
struct SessionView<'a> {
    state: &'static str,
    card: Option<&'a Card>,
    grace_left_ms: Option<u64>,
    grace_total_ms: u64,
}

#[derive(Serialize)]
struct ReaderStatus<'a> {
    kind: &'a str,
    /// Есть связь с сервисом считывателя.
    service: bool,
    connected: bool,
    info: &'a str,
    error: Option<&'a str>,
}

#[derive(Serialize)]
struct Snapshot<'a> {
    server_ms: u64,
    session: SessionView<'a>,
    reader: ReaderStatus<'a>,
    /// Номер карты на считывателе, если её нет в списке пропусков.
    unknown_card: Option<&'a str>,
    /// Без пропуска проекты и журнал не отдаём вовсе.
    projects: Option<Vec<ProjectView>>,
    journal: Option<Vec<&'a Entry>>,
    /// Журнал не записывается в файл — это должно быть видно.
    journal_error: Option<&'a str>,
    /// Только если сервис запущен с имитатором: пропуска для кнопок.
    sim_cards: Option<Vec<&'a Card>>,
}

pub struct App {
    core: Mutex<Core>,
    pub reader: SharedReader,
    tx: watch::Sender<Arc<str>>,
    closing: AtomicBool,
}

impl App {
    pub fn new(access: Access, plant: Plant, store: Store, journal: Journal, reader: SharedReader) -> Self {
        let mut core = Core { access, plant, store, journal, reader_link: None };
        core.log(Kind::System, None, "Пульт запущен");
        let (tx, _) = watch::channel(Arc::from("{}"));
        let app = Self { core: Mutex::new(core), reader, tx, closing: AtomicBool::new(false) };
        app.publish(&app.core.lock().unwrap());
        app
    }

    /// Шаг опроса: что лежит на считывателе (по последнему ответу сервиса) →
    /// доступ → снимок в браузер.
    pub fn tick(&self) {
        let view = self.reader.get();
        let mut core = self.core.lock().unwrap();

        let link = (view.service, view.connected);
        let connecting = !view.service && view.error.is_none();
        if !connecting && core.reader_link != Some(link) {
            core.reader_link = Some(link);
            let why = view.error.as_deref().unwrap_or("ожидание подключения");
            let text = match link {
                (_, true) => format!("Считыватель на связи: {}", view.info),
                (true, false) => format!("Нет связи со считывателем: {why}"),
                (false, _) => format!("Нет связи с сервисом считывателя: {why}"),
            };
            core.log(Kind::System, None, text);
        }

        // Нет связи со считывателем — значит, пропуск не подтверждён.
        let seen = if view.connected { view.card.as_deref() } else { None };
        for event in core.access.observe(seen, Instant::now()) {
            core.log_access(event);
        }
        self.publish(&core);
    }

    /// Нажатие оператора: проверить уровень, выполнить, записать в журнал,
    /// сохранить, разослать снимок.
    ///
    /// `what` — что пытались сделать, для записи об отказе: «V105 (Мойка CIP-1):
    /// команда «открыть». Клапан V105 заблокирован…», тип записи — отказ. `f` возвращает
    /// результат и запись в журнал о том, что сделано. Отказ (`Forbidden`)
    /// `f` должна вернуть до того, как что-то поменяла.
    pub fn mutate<T>(
        &self,
        need: Level,
        what: impl FnOnce(&Plant) -> String,
        f: impl FnOnce(&mut Core, &Card) -> Result<(T, String), ApiError>,
    ) -> Result<T, ApiError> {
        let mut core = self.core.lock().unwrap();
        let holder = core.access.holder().cloned();
        let result = match &holder {
            None => Err(ApiError::Forbidden("Доступ закрыт: приложите пропуск".into())),
            Some(c) if c.level < need => Err(ApiError::Forbidden(format!(
                "Недостаточно прав: нужен уровень {} ({})",
                need.as_u8(),
                need.title()
            ))),
            Some(card) => f(&mut core, card).and_then(|(value, text)| {
                core.log(Kind::Action, Some(card), text);
                core.save()?;
                Ok(value)
            }),
        };
        match &result {
            Err(ApiError::Forbidden(why)) => {
                let what = what(&core.plant);
                core.log(Kind::Denied, holder.as_ref(), format!("{what}. {why}"));
            }
            Err(ApiError::Internal(why)) => core.log(Kind::System, None, why.clone()),
            _ => {}
        }
        self.publish(&core);
        result
    }

    /// Можно ли сейчас смотреть журнал (открыт ли доступ), где его файл и
    /// чьи пропуска есть в настройках — для отбора по людям.
    pub fn journal_access(&self) -> Result<(PathBuf, Vec<Card>), ApiError> {
        let core = self.core.lock().unwrap();
        if core.access.holder().is_none() {
            return Err(ApiError::Forbidden("Доступ закрыт: приложите пропуск".into()));
        }
        let mut people: Vec<Card> = core.access.cards().cloned().collect();
        people.sort_by(|a, b| (a.level, &a.name).cmp(&(b.level, &b.name)));
        people.dedup_by(|a, b| a.name == b.name);
        Ok((core.journal.path().to_path_buf(), people))
    }

    pub fn close_session(&self) -> bool {
        let mut core = self.core.lock().unwrap();
        let Some(event) = core.access.close_now() else {
            return false;
        };
        core.log_access(event);
        self.publish(&core);
        true
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<str>> {
        self.tx.subscribe()
    }

    pub fn snapshot_json(&self) -> Arc<str> {
        self.tx.borrow().clone()
    }

    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Relaxed)
    }

    /// Остановка сервера: записать в журнал и разбудить SSE-потоки, чтобы
    /// они завершились.
    pub fn begin_shutdown(&self) {
        let mut core = self.core.lock().unwrap();
        core.log(Kind::System, None, "Пульт остановлен");
        self.closing.store(true, Ordering::Relaxed);
        self.publish(&core);
    }

    fn publish(&self, core: &Core) {
        let now = now_ms();
        let instant = Instant::now();
        let view = self.reader.get();
        let session = core.access.session();
        let unlocked = !matches!(session, Session::Locked);
        let snapshot = Snapshot {
            server_ms: now,
            session: SessionView {
                state: match session {
                    Session::Locked => "locked",
                    Session::Active { .. } => "active",
                    Session::Grace { .. } => "grace",
                },
                card: core.access.holder(),
                grace_left_ms: match session {
                    Session::Grace { deadline, .. } => {
                        Some(deadline.saturating_duration_since(instant).as_millis() as u64)
                    }
                    _ => None,
                },
                grace_total_ms: core.access.grace().as_millis() as u64,
            },
            reader: ReaderStatus {
                kind: &view.kind,
                service: view.service,
                connected: view.connected,
                info: &view.info,
                error: view.error.as_deref(),
            },
            unknown_card: core.access.unknown_on_reader(),
            projects: unlocked.then(|| core.plant.views(now)),
            journal: unlocked.then(|| core.journal.recent().take(JOURNAL_SEND).collect()),
            journal_error: core.journal.error(),
            sim_cards: (view.service && view.kind == "sim").then(|| {
                let mut cards: Vec<&Card> = core.access.cards().collect();
                cards.sort_by_key(|c| (c.level, c.id.clone()));
                cards
            }),
        };
        match serde_json::to_string(&snapshot) {
            Ok(json) => {
                self.tx.send_replace(Arc::from(json));
            }
            Err(e) => tracing::error!("снимок состояния: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use rfid_common::cards::CardConfig;
    use crate::journal;

    #[tokio::test]
    async fn journal_records_actions_and_denials() {
        let dir = std::env::temp_dir().join(format!("rfid-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cards = [CardConfig { id: "0001234561".into(), name: "Петров".into(), level: 1 }];
        let mut access = Access::new(&cards, Duration::from_secs(60));
        access.observe(Some("0001234561"), Instant::now());
        let store = Store::new(&dir.join("projects.json"));
        let plant = store.load_or_seed().unwrap();
        let journal = Journal::open(&dir.join("journal.jsonl")).unwrap();
        // Сервиса нет: связь с ним в этом тесте не нужна.
        let reader = crate::service::spawn("ws://127.0.0.1:9/ws".into(), Duration::from_secs(1));
        let app = App::new(access, plant, store, journal, reader);

        // Уровня 1 не хватает для параметров.
        let r = app.mutate(Level::Engineer, |_| "V101: запись параметров".into(), |_, _| {
            Ok(((), "не должно выполниться".into()))
        });
        assert!(matches!(r, Err(ApiError::Forbidden(_))));
        // Отказ после проверки самого клапана.
        let r = app.mutate(Level::Operate, |_| "V105: команда «открыть»".into(), |_, _| {
            Err::<((), String), _>(ApiError::Forbidden("Клапан V105 заблокирован".into()))
        });
        assert!(matches!(r, Err(ApiError::Forbidden(_))));
        // Выполнено.
        app.mutate(Level::Operate, |_| unreachable!(), |_, _| Ok(((), "V101: команда «открыть»".into())))
            .unwrap();
        // Ошибка ввода ничего не меняет и в журнал не идёт.
        let r = app.mutate(Level::Operate, |_| "V101".into(), |_, _| {
            Err::<((), String), _>(ApiError::Invalid("Время хода: от 0,5 до 120 с".into()))
        });
        assert!(matches!(r, Err(ApiError::Invalid(_))));
        app.begin_shutdown();

        let all = journal::read_all(&dir.join("journal.jsonl")).unwrap();
        let rows: Vec<_> =
            all.iter().map(|e| (e.kind, e.who.as_deref(), e.level, e.text.as_str())).collect();
        let p = Some("Петров");
        assert_eq!(
            rows,
            vec![
                (Kind::System, None, None, "Пульт запущен"),
                (
                    Kind::Denied,
                    p,
                    Some(1),
                    "V101: запись параметров. Недостаточно прав: нужен уровень 2 (полный доступ)"
                ),
                (Kind::Denied, p, Some(1), "V105: команда «открыть». Клапан V105 заблокирован"),
                (Kind::Action, p, Some(1), "V101: команда «открыть»"),
                (Kind::System, None, None, "Пульт остановлен"),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
