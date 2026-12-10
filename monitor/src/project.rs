//! Вписать в проект Monitor подтверждение пропуском (`rfid-confirm`),
//! убрать его и показать, где оно стоит.
//!
//! Скрипт вписывается в событие OnCanChange свойств-тегов (тех, что пишут в
//! контроллер). Свойства, где OnCanChange уже занят своим скриптом, не
//! трогаем и называем. Перед записью рядом остаётся копия проекта.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use rfid_monitor::config::{Config, wildcard_match};
use rfid_monitor::confirm::{self, ExePath, SCRIPT_MARK};
use rfid_monitor::mpr::{Change, Project, Prop};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Remove,
    List,
}

#[derive(Debug, PartialEq)]
pub struct Command {
    pub action: Action,
    /// Не указан — `[monitor] project` из настроек.
    pub project: Option<PathBuf>,
    /// `ОБЪЕКТ.СВОЙСТВО` с `*`; пусто — все свойства-теги.
    pub only: Vec<String>,
}

pub fn run(cmd: &Command, cfg: &Config) -> anyhow::Result<()> {
    let path = cmd.project.clone().unwrap_or_else(|| cfg.monitor.project.clone());
    let data = std::fs::read(&path).with_context(|| format!("не удалось прочитать проект {}", path.display()))?;
    let project = Project::parse(data.clone()).with_context(|| format!("проект {}", path.display()))?;
    println!(
        "Проект: {} (объектов: {}, сохранение № {})",
        path.display(),
        project.units().len(),
        project.file_version()
    );

    let changes = match cmd.action {
        Action::List => {
            list(&project, cfg);
            return Ok(());
        }
        Action::Install => plan_install(&project, &cmd.only, &confirm_exe(cfg)?)?,
        Action::Remove => plan_remove(&project),
    };
    if changes.is_empty() {
        println!("Менять нечего.");
        return Ok(());
    }
    let out = project.with_changes(&changes)?;
    let backup = write(&path, &data, &out)?;
    println!("Проект записан. Прежний сохранён как {}", backup.display());
    println!("Перезапустите EasyServer и Monitor: проект читается при запуске.");
    Ok(())
}

fn ours(p: &Prop) -> bool {
    p.on_can_change.trim_start().starts_with(SCRIPT_MARK)
}

fn full_name(unit: &str, prop: &str) -> String {
    format!("{unit}.{prop}")
}

/// `rfid-confirm.exe` рядом с пускачом. В проект путь к нему попадёт от
/// папки Monitor из `[monitor] exe`, чтобы общую папку можно было переносить.
fn confirm_exe(cfg: &Config) -> anyhow::Result<ExePath> {
    let name = if cfg!(windows) { "rfid-confirm.exe" } else { "rfid-confirm" };
    let exe = std::env::current_exe().context("не удалось узнать, где лежит пускач")?.with_file_name(name);
    if !exe.is_file() {
        bail!("нет {}: он должен лежать рядом с rfid-monitor", exe.display());
    }
    if exe.to_string_lossy().contains(['\'', '"']) {
        bail!("в пути {} есть кавычка: скрипт Monitor такой путь не запишет, переложите папку", exe.display());
    }
    let monitor_dir = cfg.monitor.exe.parent().unwrap_or(Path::new(""));
    Ok(ExePath::new(monitor_dir, &exe))
}

/// Подтверждение ровно на выбранных свойствах: на нужных вписать (или
/// обновить путь), с остальных своё убрать.
fn plan_install(project: &Project, only: &[String], exe: &ExePath) -> anyhow::Result<Vec<Change>> {
    let mut changes = Vec::new();
    let (mut added, mut updated, mut removed) = (0, 0, 0);
    let mut busy = Vec::new();
    let mut odd = Vec::new();
    for (ui, unit) in project.units().iter().enumerate() {
        for (pi, prop) in unit.props.iter().enumerate() {
            let name = full_name(&unit.name, &prop.name);
            let wanted = prop.is_tag() && (only.is_empty() || only.iter().any(|p| wildcard_match(p, &name)));
            let script = confirm::script(exe, &name, &prop.caption);
            if wanted && !confirm::scriptable_name(&prop.name) {
                odd.push(name);
                continue;
            }
            if wanted {
                if prop.on_can_change.trim().is_empty() {
                    added += 1;
                } else if !ours(prop) {
                    busy.push(name);
                    continue;
                } else if prop.on_can_change == script {
                    continue;
                } else {
                    updated += 1;
                }
                changes.push(Change { unit: ui, prop: pi, script });
            } else if ours(prop) {
                removed += 1;
                changes.push(Change { unit: ui, prop: pi, script: String::new() });
            }
        }
    }
    if added + updated == 0 && changes.is_empty() && busy.is_empty() && odd.is_empty() {
        let protected = project.units().iter().flat_map(|u| &u.props).filter(|p| ours(p)).count();
        if protected == 0 {
            bail!("ни одно свойство-тег не подошло под --only {}", only.join(","));
        }
    }
    println!("Подтверждение пропуском: вписано {added}, путь обновлён {updated}, убрано {removed}.");
    println!("Программа подтверждения: {}", exe.describe());
    if !odd.is_empty() {
        println!(
            "Не тронуты: имя свойства не годится для скрипта Monitor, запись в них — без пропуска ({}): {}",
            odd.len(),
            odd.join(", ")
        );
    }
    if !busy.is_empty() {
        println!("Не тронуты: в OnCanChange уже свой скрипт ({}): {}", busy.len(), busy.join(", "));
    }
    Ok(changes)
}

fn plan_remove(project: &Project) -> Vec<Change> {
    let changes: Vec<Change> = project
        .units()
        .iter()
        .enumerate()
        .flat_map(|(ui, u)| {
            u.props.iter().enumerate().filter(|(_, p)| ours(p)).map(move |(pi, _)| Change {
                unit: ui,
                prop: pi,
                script: String::new(),
            })
        })
        .collect();
    println!("Подтверждение пропуском убрано у свойств: {}", changes.len());
    changes
}

fn list(project: &Project, cfg: &Config) {
    let (mut protected, mut tags) = (0, 0);
    for unit in project.units() {
        if unit.props.is_empty() {
            continue;
        }
        println!("{} ({})", unit.name, unit.type_name);
        for prop in &unit.props {
            let name = full_name(&unit.name, &prop.name);
            let state = if ours(prop) {
                protected += 1;
                format!("пропуск, уровень {}", cfg.confirm.level_for(&name))
            } else if !prop.on_can_change.trim().is_empty() {
                "свой скрипт OnCanChange".to_string()
            } else if prop.is_tag() {
                "без подтверждения".to_string()
            } else {
                "не тег".to_string()
            };
            tags += usize::from(prop.is_tag());
            println!("    {:<12} {:<28} {state}", prop.name, prop.caption);
        }
    }
    println!("Свойств-тегов: {tags}, с подтверждением пропуском: {protected}.");
}

/// Копия прежнего файла рядом, новый — через временный файл.
fn write(path: &Path, old: &[u8], new: &[u8]) -> anyhow::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let backup = path.with_file_name(format!("{name}.bak-{stamp}"));
    std::fs::write(&backup, old).with_context(|| format!("не удалось сохранить копию {}", backup.display()))?;
    let tmp = path.with_file_name(format!("{name}.tmp"));
    std::fs::write(&tmp, new).with_context(|| format!("не удалось записать {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("не удалось заменить {} (открыт в редакторе Monitor?)", path.display()))?;
    Ok(backup)
}
