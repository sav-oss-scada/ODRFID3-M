//! HTTP API и раздача фронтенда.
//!
//! Права проверяются здесь, на сервере, по пропуску на считывателе;
//! интерфейс только прячет недоступные кнопки.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::WatchStream;
use tower_http::services::{ServeDir, ServeFile};

use crate::access::Level;
use crate::app::{ApiError, App};
use crate::journal;
use crate::plant::{Plant, ProjectEdit, ValveEdit, now_ms};

type AppState = State<Arc<App>>;
type ApiResult<T> = Result<T, ApiError>;

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            Self::Forbidden(m) => (StatusCode::FORBIDDEN, m),
            Self::NotFound(m) => (StatusCode::NOT_FOUND, m),
            Self::Invalid(m) => (StatusCode::BAD_REQUEST, m),
            Self::Internal(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

pub fn router(app: Arc<App>, web_dir: &Path) -> Router {
    let api = Router::new()
        .route("/events", get(events))
        .route("/snapshot", get(snapshot))
        .route("/session/close", post(close_session))
        .route("/journal", get(journal_page))
        .route("/journal.csv", get(journal_csv))
        .route("/valves/{id}/command", post(valve_command))
        .route("/valves/{id}", put(edit_valve).delete(delete_valve))
        .route("/projects", post(add_project))
        .route("/projects/{id}", put(edit_project).delete(delete_project))
        .route("/projects/{id}/valves", post(add_valve))
        .route("/sim/card", post(sim_card));

    let index = web_dir.join("index.html");
    if !index.exists() {
        tracing::warn!(
            "фронтенд не собран ({} нет): cd web && npm install && npm run build",
            index.display()
        );
    }
    let static_files = ServeDir::new(web_dir).fallback(ServeFile::new(index));

    Router::new().nest("/api", api).fallback_service(static_files).with_state(app)
}

/// Поток снимков состояния (Server-Sent Events).
async fn events(State(app): AppState) -> impl IntoResponse {
    let closing = app.clone();
    let stream = WatchStream::new(app.subscribe())
        .take_while(move |_| !closing.is_closing())
        .map(|json| Ok::<_, Infallible>(Event::default().data(&*json)));
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn snapshot(State(app): AppState) -> impl IntoResponse {
    ([("content-type", "application/json")], app.snapshot_json().to_string())
}

async fn close_session(State(app): AppState) -> ApiResult<StatusCode> {
    if app.close_session() {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::Invalid("Закрыть можно только во время отсчёта".into()))
    }
}

#[derive(Deserialize)]
struct CommandBody {
    open: bool,
}

async fn valve_command(
    State(app): AppState,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<CommandBody>,
) -> ApiResult<StatusCode> {
    let what = if body.open { "открыть" } else { "закрыть" };
    app.mutate(
        Level::Operate,
        |plant| format!("{}: команда «{what}»", valve_name(plant, id)),
        |core, card| {
            let valve = core.plant.valve(id)?;
            if valve.locked && card.level < Level::Engineer {
                return Err(ApiError::Forbidden(format!(
                    "Клапан {} заблокирован: управлять им может только уровень 2",
                    valve.tag
                )));
            }
            let name = valve_name(&core.plant, id);
            let changed = core.plant.command(id, body.open, now_ms())?;
            let text = if changed {
                format!("{name}: команда «{what}»")
            } else {
                let state = if body.open { "открыт или открывается" } else { "закрыт или закрывается" };
                format!("{name}: команда «{what}» повторно, клапан уже {state}")
            };
            Ok(((), text))
        },
    )?;
    Ok(StatusCode::NO_CONTENT)
}

async fn edit_valve(
    State(app): AppState,
    UrlPath(id): UrlPath<u64>,
    Json(edit): Json<ValveEdit>,
) -> ApiResult<StatusCode> {
    app.mutate(
        Level::Engineer,
        |plant| format!("{}: запись параметров", valve_name(plant, id)),
        |core, _| {
            let name = valve_name(&core.plant, id);
            let before = core.plant.valve(id)?.clone();
            core.plant.edit_valve(id, edit, now_ms())?;
            let after = core.plant.valve(id)?;
            let mut changes = Vec::new();
            if before.tag != after.tag {
                changes.push(format!("обозначение {} → {}", before.tag, after.tag));
            }
            if before.title != after.title {
                changes.push(format!("название «{}» → «{}»", before.title, after.title));
            }
            if before.travel_s != after.travel_s {
                changes.push(format!("время хода {} → {} с", secs(before.travel_s), secs(after.travel_s)));
            }
            if before.locked != after.locked {
                changes.push(if after.locked { "блокировка включена" } else { "блокировка снята" }.into());
            }
            let text = if changes.is_empty() {
                format!("{name}: параметры записаны без изменений")
            } else {
                format!("{name}: параметры записаны ({})", changes.join(", "))
            };
            Ok(((), text))
        },
    )?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_valve(State(app): AppState, UrlPath(id): UrlPath<u64>) -> ApiResult<StatusCode> {
    app.mutate(
        Level::Engineer,
        |plant| format!("{}: удаление клапана", valve_name(plant, id)),
        |core, _| {
            let name = valve_name(&core.plant, id);
            core.plant.delete_valve(id)?;
            Ok(((), format!("Клапан {name} удалён")))
        },
    )?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_valve(
    State(app): AppState,
    UrlPath(project_id): UrlPath<u64>,
    Json(edit): Json<ValveEdit>,
) -> ApiResult<Json<serde_json::Value>> {
    let id = app.mutate(
        Level::Engineer,
        |plant| format!("Добавление клапана в проект {}", project_name(plant, project_id)),
        |core, _| {
            let id = core.plant.add_valve(project_id, edit)?;
            let v = core.plant.valve(id)?;
            let lock = if v.locked { ", блокировка" } else { "" };
            let text = format!(
                "Добавлен клапан {} в проект {}: время хода {} с{lock}",
                v.tag,
                project_name(&core.plant, project_id),
                secs(v.travel_s)
            );
            Ok((id, text))
        },
    )?;
    Ok(Json(json!({ "id": id })))
}

async fn add_project(
    State(app): AppState,
    Json(edit): Json<ProjectEdit>,
) -> ApiResult<Json<serde_json::Value>> {
    let name = edit.name.trim().to_string();
    let id = app.mutate(
        Level::Engineer,
        |_| format!("Создание проекта «{name}»"),
        |core, _| {
            let id = core.plant.add_project(edit)?;
            Ok((id, format!("Создан проект {}", project_name(&core.plant, id))))
        },
    )?;
    Ok(Json(json!({ "id": id })))
}

async fn edit_project(
    State(app): AppState,
    UrlPath(id): UrlPath<u64>,
    Json(edit): Json<ProjectEdit>,
) -> ApiResult<StatusCode> {
    app.mutate(
        Level::Engineer,
        |plant| format!("Изменение проекта {}", project_name(plant, id)),
        |core, _| {
            let before = core.plant.projects.iter().find(|p| p.id == id).cloned();
            core.plant.edit_project(id, edit)?;
            let (Some(before), Some(after)) = (before, core.plant.projects.iter().find(|p| p.id == id))
            else {
                return Err(ApiError::NotFound("Проект не найден".into()));
            };
            let mut changes = Vec::new();
            if before.name != after.name {
                changes.push(format!("название → «{}»", after.name));
            }
            if before.description != after.description {
                changes.push(format!("описание «{}» → «{}»", before.description, after.description));
            }
            let text = if changes.is_empty() {
                format!("Проект «{}» записан без изменений", before.name)
            } else {
                format!("Проект «{}» изменён: {}", before.name, changes.join(", "))
            };
            Ok(((), text))
        },
    )?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_project(State(app): AppState, UrlPath(id): UrlPath<u64>) -> ApiResult<StatusCode> {
    app.mutate(
        Level::Engineer,
        |plant| format!("Удаление проекта {}", project_name(plant, id)),
        |core, _| {
            let project = core.plant.delete_project(id)?;
            let tags: Vec<&str> = project.valves.iter().map(|v| v.tag.as_str()).collect();
            let text = if tags.is_empty() {
                format!("Проект «{}» удалён, клапанов в нём не было", project.name)
            } else {
                format!("Проект «{}» удалён вместе с клапанами: {}", project.name, tags.join(", "))
            };
            Ok(((), text))
        },
    )?;
    Ok(StatusCode::NO_CONTENT)
}

/// «V101 (Мойка CIP-1)»: обозначения в разных проектах могут совпадать.
fn valve_name(plant: &Plant, id: u64) -> String {
    plant
        .projects
        .iter()
        .find_map(|p| p.valves.iter().find(|v| v.id == id).map(|v| format!("{} ({})", v.tag, p.name)))
        .unwrap_or_else(|| format!("клапан №{id}"))
}

fn project_name(plant: &Plant, id: u64) -> String {
    plant
        .projects
        .iter()
        .find(|p| p.id == id)
        .map(|p| format!("«{}»", p.name))
        .unwrap_or_else(|| format!("№{id}"))
}

/// 2.5 → «2,5».
fn secs(v: f64) -> String {
    v.to_string().replace('.', ",")
}

// --------------------------------------------------------------- журнал ---

/// Страница журнала для экрана, новые записи сначала.
async fn journal_page(
    State(app): AppState,
    Query(filter): Query<journal::Filter>,
) -> ApiResult<Json<serde_json::Value>> {
    let (path, people) = app.journal_access()?;
    let page = journal::page(read_journal(path).await?, &filter);
    let people: Vec<_> = people.iter().map(|c| json!({ "name": c.name, "level": c.level })).collect();
    Ok(Json(json!({ "entries": page.entries, "more": page.more, "people": people })))
}

/// Журнал целиком (с тем же отбором) — таблица для Excel.
async fn journal_csv(
    State(app): AppState,
    Query(filter): Query<journal::Filter>,
) -> ApiResult<Response> {
    let (path, _) = app.journal_access()?;
    let all = read_journal(path).await?;
    let csv = journal::to_csv(all.iter().filter(|e| filter.matches(e)));
    let file = format!("journal-{}.csv", chrono::Local::now().format("%Y-%m-%d"));
    let headers = [
        (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file}\"")),
    ];
    Ok((headers, csv).into_response())
}

async fn read_journal(path: PathBuf) -> ApiResult<Vec<journal::Entry>> {
    tokio::task::spawn_blocking(move || journal::read_all(&path))
        .await
        .map_err(|e| ApiError::Internal(format!("Чтение журнала: {e}")))?
        .map_err(|e| ApiError::Internal(format!("Не удалось прочитать журнал: {e:#}")))
}

#[derive(Deserialize)]
struct SimCard {
    card: Option<String>,
}

/// Имитатор: попросить сервис положить карту на «считыватель» или убрать её.
async fn sim_card(State(app): AppState, Json(body): Json<SimCard>) -> ApiResult<StatusCode> {
    let view = app.reader.get();
    if !(view.service && view.kind == "sim") {
        return Err(ApiError::NotFound("Имитатор выключен: сервис запущен без --sim".into()));
    }
    let card = body.card.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    app.reader.sim_card(card);
    Ok(StatusCode::NO_CONTENT)
}
