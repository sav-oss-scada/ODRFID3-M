//! Проекты и клапаны — «контроллер» пульта. Хранится в JSON-файле.
//!
//! Клапан не мгновенный: после команды он идёт к новому положению за
//! `travel_s` секунд. Положение считается по времени команды, отдельного
//! цикла управления нет.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plant {
    pub projects: Vec<Project>,
    next_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: u64,
    pub name: String,
    pub description: String,
    pub valves: Vec<Valve>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Valve {
    pub id: u64,
    /// Позиционное обозначение, например V101.
    pub tag: String,
    pub title: String,
    /// Время хода из одного крайнего положения в другое, с.
    pub travel_s: f64,
    /// Блокировка управления: открыть/закрыть может только уровень 2.
    pub locked: bool,
    /// Последняя команда: true — открыть.
    pub cmd_open: bool,
    /// Когда подана команда, мс с начала эпохи Unix.
    pub cmd_at_ms: u64,
    /// Положение в момент команды: 0 — закрыт, 1 — открыт.
    pub from_pos: f64,
}

/// Поля клапана, которые меняет наладчик.
#[derive(Debug, Clone, Deserialize)]
pub struct ValveEdit {
    pub tag: String,
    pub title: String,
    pub travel_s: f64,
    pub locked: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProjectEdit {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ValveView {
    pub id: u64,
    pub tag: String,
    pub title: String,
    pub travel_s: f64,
    pub locked: bool,
    pub cmd_open: bool,
    pub position: f64,
    pub state: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectView {
    pub id: u64,
    pub name: String,
    pub description: String,
    pub valves: Vec<ValveView>,
}

/// Ошибка, которую можно показать оператору как есть.
#[derive(Debug)]
pub enum PlantError {
    NotFound(&'static str),
    Invalid(String),
}

impl std::fmt::Display for PlantError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(what) => write!(f, "{what} не найден"),
            Self::Invalid(msg) => f.write_str(msg),
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Valve {
    fn new(id: u64, tag: &str, title: &str, travel_s: f64, locked: bool) -> Self {
        Self {
            id,
            tag: tag.into(),
            title: title.into(),
            travel_s,
            locked,
            cmd_open: false,
            cmd_at_ms: 0,
            from_pos: 0.0,
        }
    }

    pub fn position(&self, now_ms: u64) -> f64 {
        let target = if self.cmd_open { 1.0 } else { 0.0 };
        let elapsed = now_ms.saturating_sub(self.cmd_at_ms) as f64 / 1000.0;
        let step = elapsed / self.travel_s.max(0.1);
        if target > self.from_pos {
            (self.from_pos + step).min(target)
        } else {
            (self.from_pos - step).max(target)
        }
    }

    fn view(&self, now_ms: u64) -> ValveView {
        let position = self.position(now_ms);
        let state = match (self.cmd_open, position) {
            (true, p) if p >= 1.0 => "open",
            (true, _) => "opening",
            (false, p) if p <= 0.0 => "closed",
            (false, _) => "closing",
        };
        ValveView {
            id: self.id,
            tag: self.tag.clone(),
            title: self.title.clone(),
            travel_s: self.travel_s,
            locked: self.locked,
            cmd_open: self.cmd_open,
            position,
            state,
        }
    }
}

impl Plant {
    /// Пример для первого запуска.
    fn demo() -> Self {
        let mut plant = Plant { projects: Vec::new(), next_id: 1 };
        let cip = plant.alloc();
        let tank = plant.alloc();
        let mut valves = |rows: &[(&str, &str, f64, bool)]| {
            rows.iter()
                .map(|(tag, title, travel, locked)| {
                    Valve::new(plant.alloc(), tag, title, *travel, *locked)
                })
                .collect::<Vec<_>>()
        };
        let cip_valves = valves(&[
            ("V101", "Подача воды", 3.0, false),
            ("V102", "Подача щёлочи", 5.0, false),
            ("V103", "Подача кислоты", 5.0, false),
            ("V104", "Возврат в танк мойки", 4.0, false),
            ("V105", "Дренаж", 2.0, true),
        ]);
        let tank_valves = valves(&[
            ("V201", "Вход в танк Т1", 6.0, false),
            ("V202", "Выход из танка Т1", 6.0, false),
            ("V203", "Мойка танка Т1", 3.0, true),
        ]);
        plant.projects.push(Project {
            id: cip,
            name: "Мойка CIP-1".into(),
            description: "Станция безразборной мойки, контур 1".into(),
            valves: cip_valves,
        });
        plant.projects.push(Project {
            id: tank,
            name: "Приёмка молока".into(),
            description: "Танк Т1, линия приёмки".into(),
            valves: tank_valves,
        });
        plant
    }

    fn alloc(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn views(&self, now_ms: u64) -> Vec<ProjectView> {
        self.projects
            .iter()
            .map(|p| ProjectView {
                id: p.id,
                name: p.name.clone(),
                description: p.description.clone(),
                valves: p.valves.iter().map(|v| v.view(now_ms)).collect(),
            })
            .collect()
    }

    pub fn valve(&self, id: u64) -> Result<&Valve, PlantError> {
        self.projects
            .iter()
            .flat_map(|p| &p.valves)
            .find(|v| v.id == id)
            .ok_or(PlantError::NotFound("Клапан"))
    }

    fn valve_mut(&mut self, id: u64) -> Result<(&mut Project, usize), PlantError> {
        for project in &mut self.projects {
            if let Some(idx) = project.valves.iter().position(|v| v.id == id) {
                return Ok((project, idx));
            }
        }
        Err(PlantError::NotFound("Клапан"))
    }

    fn project_mut(&mut self, id: u64) -> Result<&mut Project, PlantError> {
        self.projects.iter_mut().find(|p| p.id == id).ok_or(PlantError::NotFound("Проект"))
    }

    /// Команда клапану. Возвращает false, если клапан уже в этом положении
    /// или идёт к нему.
    pub fn command(&mut self, id: u64, open: bool, now_ms: u64) -> Result<bool, PlantError> {
        let (project, idx) = self.valve_mut(id)?;
        let valve = &mut project.valves[idx];
        if valve.cmd_open == open {
            return Ok(false);
        }
        valve.from_pos = valve.position(now_ms);
        valve.cmd_open = open;
        valve.cmd_at_ms = now_ms;
        Ok(true)
    }

    pub fn edit_valve(&mut self, id: u64, edit: ValveEdit, now_ms: u64) -> Result<(), PlantError> {
        let edit = check_valve(edit)?;
        let (project, idx) = self.valve_mut(id)?;
        if project.valves.iter().any(|v| v.id != id && v.tag == edit.tag) {
            return Err(PlantError::Invalid(format!("Клапан {} уже есть в проекте", edit.tag)));
        }
        let valve = &mut project.valves[idx];
        // Новое время хода не должно «телепортировать» клапан: фиксируем
        // текущее положение как начало хода.
        valve.from_pos = valve.position(now_ms);
        valve.cmd_at_ms = now_ms;
        valve.tag = edit.tag;
        valve.title = edit.title;
        valve.travel_s = edit.travel_s;
        valve.locked = edit.locked;
        Ok(())
    }

    pub fn add_valve(&mut self, project_id: u64, edit: ValveEdit) -> Result<u64, PlantError> {
        let edit = check_valve(edit)?;
        let id = self.next_id;
        let project = self.project_mut(project_id)?;
        if project.valves.iter().any(|v| v.tag == edit.tag) {
            return Err(PlantError::Invalid(format!("Клапан {} уже есть в проекте", edit.tag)));
        }
        project.valves.push(Valve::new(id, &edit.tag, &edit.title, edit.travel_s, edit.locked));
        self.next_id += 1;
        Ok(id)
    }

    pub fn delete_valve(&mut self, id: u64) -> Result<Valve, PlantError> {
        let (project, idx) = self.valve_mut(id)?;
        Ok(project.valves.remove(idx))
    }

    pub fn add_project(&mut self, edit: ProjectEdit) -> Result<u64, PlantError> {
        let edit = check_project(edit)?;
        let id = self.alloc();
        self.projects.push(Project {
            id,
            name: edit.name,
            description: edit.description,
            valves: Vec::new(),
        });
        Ok(id)
    }

    pub fn edit_project(&mut self, id: u64, edit: ProjectEdit) -> Result<(), PlantError> {
        let edit = check_project(edit)?;
        let project = self.project_mut(id)?;
        project.name = edit.name;
        project.description = edit.description;
        Ok(())
    }

    pub fn delete_project(&mut self, id: u64) -> Result<Project, PlantError> {
        let idx = self
            .projects
            .iter()
            .position(|p| p.id == id)
            .ok_or(PlantError::NotFound("Проект"))?;
        Ok(self.projects.remove(idx))
    }
}

fn check_valve(mut e: ValveEdit) -> Result<ValveEdit, PlantError> {
    e.tag = e.tag.trim().to_uppercase();
    e.title = e.title.trim().to_string();
    if e.tag.is_empty() || e.tag.chars().count() > 16 {
        return Err(PlantError::Invalid("Обозначение клапана: от 1 до 16 символов".into()));
    }
    if e.title.chars().count() > 64 {
        return Err(PlantError::Invalid("Название клапана: не длиннее 64 символов".into()));
    }
    if !e.travel_s.is_finite() || !(0.5..=120.0).contains(&e.travel_s) {
        return Err(PlantError::Invalid("Время хода: от 0,5 до 120 с".into()));
    }
    Ok(e)
}

fn check_project(mut e: ProjectEdit) -> Result<ProjectEdit, PlantError> {
    e.name = e.name.trim().to_string();
    e.description = e.description.trim().to_string();
    if e.name.is_empty() || e.name.chars().count() > 64 {
        return Err(PlantError::Invalid("Название проекта: от 1 до 64 символов".into()));
    }
    if e.description.chars().count() > 200 {
        return Err(PlantError::Invalid("Описание проекта: не длиннее 200 символов".into()));
    }
    Ok(e)
}

/// Файл с проектами.
pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(path: &Path) -> Self {
        Self { path: path.to_path_buf() }
    }

    /// Прочитать проекты; если файла нет — создать пример.
    pub fn load_or_seed(&self) -> anyhow::Result<Plant> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("ошибка в {}", self.path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let plant = Plant::demo();
                self.save(&plant)?;
                tracing::info!("создан пример проектов: {}", self.path.display());
                Ok(plant)
            }
            Err(e) => Err(e).with_context(|| format!("не удалось прочитать {}", self.path.display())),
        }
    }

    /// Записать через временный файл, чтобы обрыв питания не оставил
    /// половину JSON.
    pub fn save(&self, plant: &Plant) -> anyhow::Result<()> {
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(plant)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valve_travels_and_reverses() {
        let mut plant = Plant::demo();
        let id = plant.projects[0].valves[0].id; // V101, 3 с
        assert!(plant.command(id, true, 10_000).unwrap());
        assert!(!plant.command(id, true, 10_500).unwrap());
        let v = plant.valve(id).unwrap();
        assert!((v.position(11_500) - 0.5).abs() < 1e-9);
        assert_eq!(v.view(11_500).state, "opening");
        assert_eq!(v.view(13_000).state, "open");

        // Реверс на середине хода: закрытие с 0.5 займёт 1.5 с.
        plant.command(id, false, 11_500).unwrap();
        let v = plant.valve(id).unwrap();
        assert_eq!(v.view(12_000).state, "closing");
        assert_eq!(v.view(13_000).state, "closed");
    }

    #[test]
    fn edit_validates_and_rejects_duplicate_tag() {
        let mut plant = Plant::demo();
        let id = plant.projects[0].valves[0].id;
        let dup = ValveEdit { tag: "v102".into(), title: "x".into(), travel_s: 2.0, locked: false };
        assert!(matches!(plant.edit_valve(id, dup, 0), Err(PlantError::Invalid(_))));
        let bad = ValveEdit { tag: "V101".into(), title: "x".into(), travel_s: 0.0, locked: false };
        assert!(matches!(plant.edit_valve(id, bad, 0), Err(PlantError::Invalid(_))));
        let ok = ValveEdit { tag: " v109 ".into(), title: "Новый".into(), travel_s: 7.5, locked: true };
        plant.edit_valve(id, ok, 0).unwrap();
        let v = plant.valve(id).unwrap();
        assert_eq!((v.tag.as_str(), v.travel_s, v.locked), ("V109", 7.5, true));
    }

    #[test]
    fn ids_stay_unique_after_add() {
        let mut plant = Plant::demo();
        let p = plant.add_project(ProjectEdit { name: "Новый".into(), description: String::new() }).unwrap();
        let v = plant
            .add_valve(p, ValveEdit { tag: "V1".into(), title: String::new(), travel_s: 1.0, locked: false })
            .unwrap();
        let mut ids: Vec<u64> = plant.projects.iter().map(|p| p.id).collect();
        ids.extend(plant.projects.iter().flat_map(|p| p.valves.iter().map(|v| v.id)));
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n);
        assert!(plant.valve(v).is_ok());
    }
}
