//! Запуск и закрытие `Monitor.exe`.
//!
//! Monitor входит на сервер ключами командной строки:
//! `Monitor.exe -p=<проект.mpr> -l=<логин> -s=<сервер>`. Пароль при таком
//! входе Monitor отправляет пустой, поэтому у логинов в `Config\Rules.xml`
//! пароля быть не должно.
//!
//! Закрываем Monitor так же, как кнопкой «закрыть окно»: сообщение WM_CLOSE
//! главному окну (`TRunTimeForm`). Тогда Monitor сам сообщает серверу о выходе,
//! и в журнале подключений EasyServer появляется `Disconnect`. Если за
//! `close_timeout_seconds` он не закрылся — завершаем процесс.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::config::MonitorConfig;

/// Как закрылся Monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closed {
    /// Закрылся сам по WM_CLOSE.
    Gracefully,
    /// Не закрылся вовремя, процесс завершён.
    Killed,
    /// Уже был закрыт.
    AlreadyExited,
}

/// Что умеет пускач с Monitor. Отдельно от процессов — чтобы проверить
/// логику пускача тестами без Windows.
pub trait MonitorControl {
    type Proc;
    fn start(&mut self, login: &str) -> anyhow::Result<Self::Proc>;
    fn pid(&self, proc: &Self::Proc) -> u32;
    /// Завершился ли процесс сам; `Some` — с каким кодом.
    fn exited(&mut self, proc: &mut Self::Proc) -> Option<String>;
    fn close(&mut self, proc: Self::Proc, timeout: Duration) -> impl Future<Output = Closed>;
    /// Показалось ли главное окно Monitor.
    fn ready(&mut self, proc: &Self::Proc) -> bool;
    /// Открыть окно входа (`rfid-confirm --sign-in`) и не ждать его.
    fn sign_in(&mut self) -> anyhow::Result<()>;
}

pub struct Processes {
    exe: PathBuf,
    project: PathBuf,
    server: String,
    args: Vec<String>,
    /// `rfid-confirm` и `monitor.toml` для окна входа.
    sign_in: Option<(PathBuf, PathBuf)>,
}

impl Processes {
    pub fn new(cfg: &MonitorConfig) -> Self {
        Self {
            exe: cfg.exe.clone(),
            project: cfg.project.clone(),
            server: cfg.server.clone(),
            args: cfg.args.clone(),
            sign_in: None,
        }
    }

    /// Окно входа: программа `confirm` с настройками `config`.
    pub fn with_sign_in(mut self, confirm: PathBuf, config: PathBuf) -> Self {
        self.sign_in = Some((confirm, config));
        self
    }

    /// Ключи командной строки для входа под логином.
    pub fn args(&self, login: &str) -> Vec<String> {
        let mut args =
            vec![format!("-p={}", self.project.display()), format!("-l={login}"), format!("-s={}", self.server)];
        args.extend(self.args.iter().cloned());
        args
    }
}

impl MonitorControl for Processes {
    type Proc = Child;

    fn start(&mut self, login: &str) -> anyhow::Result<Child> {
        // Monitor ищет свои файлы (MonitorConfig.ini, Mpk) рядом с собой.
        let dir = self.exe.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        Command::new(&self.exe)
            .args(self.args(login))
            .current_dir(dir)
            .spawn()
            .with_context(|| format!("не удалось запустить {}", self.exe.display()))
    }

    fn pid(&self, proc: &Child) -> u32 {
        proc.id()
    }

    fn exited(&mut self, proc: &mut Child) -> Option<String> {
        match proc.try_wait() {
            Ok(Some(status)) => Some(status.code().map_or_else(|| status.to_string(), |c| format!("код {c}"))),
            Ok(None) => None,
            Err(e) => Some(format!("не удалось узнать состояние процесса: {e}")),
        }
    }

    async fn close(&mut self, mut proc: Child, timeout: Duration) -> Closed {
        if let Ok(Some(_)) = proc.try_wait() {
            return Closed::AlreadyExited;
        }
        let asked = ask_to_close(proc.id());
        if asked {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if let Ok(Some(_)) = proc.try_wait() {
                    return Closed::Gracefully;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            tracing::warn!("Monitor (PID {}) не закрылся за {} с, завершаю процесс", proc.id(), timeout.as_secs());
        }
        let _ = proc.kill();
        let _ = proc.wait();
        Closed::Killed
    }

    fn ready(&mut self, proc: &Child) -> bool {
        main_form_shown(proc.id())
    }

    fn sign_in(&mut self) -> anyhow::Result<()> {
        let (exe, config) = self.sign_in.as_ref().context("не задана программа окна входа")?;
        Command::new(exe)
            .arg("--sign-in")
            .arg("--config")
            .arg(config)
            .spawn()
            .with_context(|| format!("не удалось запустить {}", exe.display()))?;
        Ok(())
    }
}

/// Окна процесса: дескриптор и класс.
#[cfg(windows)]
fn windows_of(pid: u32) -> Vec<(windows_sys::Win32::Foundation::HWND, String)> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowThreadProcessId};

    struct Found {
        pid: u32,
        windows: Vec<(HWND, String)>,
    }

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> i32 {
        // SAFETY: lparam — указатель на `Found`, живой на время EnumWindows.
        let found = unsafe { &mut *(lparam as *mut Found) };
        let mut pid = 0u32;
        // SAFETY: hwnd пришёл из EnumWindows, pid — наша переменная.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == found.pid {
            let mut buf = [0u16; 128];
            // SAFETY: буфер на 128 символов, длину передаём.
            let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            let class = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
            found.windows.push((hwnd, class));
        }
        1
    }

    let mut found = Found { pid, windows: Vec::new() };
    // SAFETY: обратный вызов получает указатель на `found`, который живёт дольше вызова.
    unsafe { EnumWindows(Some(collect), &mut found as *mut Found as LPARAM) };
    found.windows
}

/// Видна ли главная форма Monitor (`TRunTimeForm`).
#[cfg(windows)]
fn main_form_shown(pid: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    // SAFETY: окно найдено только что; если оно уже закрылось, вызов вернёт 0.
    windows_of(pid).iter().any(|(h, c)| c == "TRunTimeForm" && unsafe { IsWindowVisible(*h) } != 0)
}

#[cfg(not(windows))]
fn main_form_shown(_pid: u32) -> bool {
    true
}

/// Попросить окна процесса закрыться. `false` — окна не нашлись.
#[cfg(windows)]
fn ask_to_close(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

    let windows = windows_of(pid);
    // Главная форма Monitor; если её нет — окно приложения Delphi, оно
    // передаёт WM_CLOSE главной форме; иначе — все окна процесса.
    let pick = |class: &str| -> Vec<HWND> { windows.iter().filter(|(_, c)| c == class).map(|(h, _)| *h).collect() };
    let mut targets = pick("TRunTimeForm");
    if targets.is_empty() {
        targets = pick("TApplication");
    }
    if targets.is_empty() {
        targets = windows.iter().map(|(h, _)| *h).collect();
    }
    for &hwnd in &targets {
        // SAFETY: окно найдено только что; если оно уже закрылось, вызов просто вернёт ошибку.
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
    !targets.is_empty()
}

/// Вне Windows Monitor не бывает: процесс просто завершаем.
#[cfg(not(windows))]
fn ask_to_close(_pid: u32) -> bool {
    false
}
