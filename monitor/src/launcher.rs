//! Пускач: держит открытым Monitor под логином того, чей пропуск на считывателе.
//!
//! ```text
//!   пропуск приложили ─▶ Monitor -l=<логин владельца>
//!   пропуск сменили   ─▶ закрыть Monitor, открыть под новым логином
//!   пропуск убрали    ─▶ отсчёт; не вернули за grace_seconds ─▶ закрыть Monitor
//! ```
//!
//! Доступ решает тот же автомат, что у пульта клапанов
//! ([`rfid_common::access`]). Если Monitor закрыли вручную, пускач не
//! открывает его снова, пока пропуск не приложат заново.
//!
//! С общим логином (`[monitor] login`) всё проще и Monitor не перезапускается:
//!
//! ```text
//!   пускач запущен    ─▶ Monitor -l=<общий логин>, поверх — окно входа
//!   пропуск приложили ─▶ в журнале теперь работает он (Monitor тот же)
//!   пропуск убрали    ─▶ в журнале остаётся он же; действия — с пропуском
//!   Monitor закрыли   ─▶ пускач завершается
//! ```
//!
//! Кто работает, хранит файл [`crate::config::Config::person_file`]: его
//! пишут пускач (пропуск на считывателе) и `rfid-confirm` (вход паролем,
//! подтверждение действия), читают — пускач (подписать действия из журналов
//! EasyServer) и `rfid-confirm`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rfid_common::access::{Access, AccessEvent, Card, Level};
use rfid_common::journal::{Entry, Journal, Kind};
use rfid_common::service::ReaderView;

use crate::config::{CardLogin, write_person};
use crate::easylog::ServerEvent;
use crate::process::{Closed, MonitorControl};

struct Running<P> {
    proc: P,
    /// Чей пропуск открыл Monitor. С общим логином — ничей.
    card: Option<Card>,
    login: String,
}

/// Общий логин: Monitor открыт всё время, кто работает — по пропуску и паролю.
pub struct Shared {
    pub login: String,
    /// Файл «кто работает».
    pub person_file: PathBuf,
}

/// Окно входа ждёт главное окно Monitor, но не дольше.
const SIGN_IN_WAIT: Duration = Duration::from_secs(20);

struct SharedState {
    cfg: Shared,
    /// Пропуск на считывателе в прошлый такт.
    card: Option<String>,
    /// Когда открыли Monitor; `None` — окно входа уже открыто.
    sign_in_from: Option<Instant>,
    /// Monitor открыт хотя бы раз.
    started: bool,
    /// Monitor закрыт или не открылся: пускачу пора завершаться.
    finished: bool,
}

pub struct Launcher<M: MonitorControl> {
    access: Access,
    journal: Journal,
    control: M,
    /// Номер пропуска → логин EasyServer.
    logins: HashMap<String, String>,
    /// Логин → человек, чтобы подписать действия из журналов сервера.
    by_login: HashMap<String, Card>,
    /// Общий логин; `None` — Monitor под логином владельца пропуска.
    shared: Option<SharedState>,
    close_timeout: Duration,
    running: Option<Running<M::Proc>>,
    /// Пропуск, для которого Monitor не открываем: его закрыли вручную или
    /// он не запустился. Сбрасывается, когда пропуск прикладывают снова.
    paused_for: Option<String>,
    /// Прошлое состояние связи — чтобы писать в журнал только перемены.
    service_up: Option<bool>,
    reader_up: Option<bool>,
}

impl<M: MonitorControl> Launcher<M> {
    pub fn new(
        access: Access,
        journal: Journal,
        control: M,
        cards: &[CardLogin],
        close_timeout: Duration,
        shared: Option<Shared>,
    ) -> Self {
        let logins = cards.iter().filter(|c| !c.id.is_empty()).map(|c| (c.id.clone(), c.login.clone())).collect();
        let by_login = cards
            .iter()
            .map(|c| {
                let level = Level::from_u8(c.level).unwrap_or(Level::View);
                (c.login.clone(), Card { id: c.id.clone(), name: c.name.clone(), level })
            })
            .collect();
        let shared =
            shared.map(|cfg| SharedState { cfg, card: None, sign_in_from: None, started: false, finished: false });
        Self {
            access,
            journal,
            control,
            logins,
            by_login,
            shared,
            close_timeout,
            running: None,
            paused_for: None,
            service_up: None,
            reader_up: None,
        }
    }

    /// Один шаг: что на считывателе → доступ → открыть или закрыть Monitor.
    pub async fn tick(&mut self, view: &ReaderView, now: Instant) {
        self.log_reader(view);
        if self.shared.is_some() {
            self.tick_shared(view, now);
            return;
        }
        for event in self.access.observe(view.card.as_deref(), now) {
            if let AccessEvent::LoggedIn(c) | AccessEvent::Returned(c) | AccessEvent::Switched { to: c, .. } = &event
                && self.paused_for.as_ref() == Some(&c.id)
            {
                self.paused_for = None;
            }
            let (who, text) = event.describe(self.access.grace());
            let who = who.cloned();
            self.journal.add(Kind::Access, who.as_ref(), text);
        }

        // Monitor закрыли вручную (или он упал).
        if let Some(run) = &mut self.running
            && let Some(how) = self.control.exited(&mut run.proc)
        {
            let run = self.running.take().expect("проверено выше");
            self.journal.add(Kind::System, run.card.as_ref(), format!("Monitor закрыт не пускачом ({how})"));
            self.paused_for = run.card.map(|c| c.id);
        }

        let want = self.access.holder().cloned();
        let have = self.running.as_ref().and_then(|r| r.card.as_ref()).map(|c| c.id.clone());
        if want.as_ref().map(|c| &c.id) == have.as_ref() {
            return;
        }
        if let Some(run) = self.running.take() {
            let why = if want.is_some() { "смена пропуска" } else { "доступ закрыт" };
            self.close(run, why, self.close_timeout).await;
        }
        if let Some(card) = want
            && self.paused_for.as_ref() != Some(&card.id)
        {
            self.start(card);
        }
    }

    fn start(&mut self, card: Card) {
        let Some(login) = self.logins.get(&card.id).cloned() else {
            // Автомат знает только пропуска из настроек, а у них логин обязателен.
            return;
        };
        if !self.open(&login, Some(card.clone())) {
            self.paused_for = Some(card.id);
        }
    }

    /// Открыть Monitor под логином. `false` — не открылся.
    fn open(&mut self, login: &str, card: Option<Card>) -> bool {
        match self.control.start(login) {
            Ok(proc) => {
                let pid = self.control.pid(&proc);
                self.journal.add(
                    Kind::System,
                    card.as_ref(),
                    format!("Monitor открыт под логином {login} (PID {pid})"),
                );
                self.running = Some(Running { proc, card, login: login.to_string() });
                true
            }
            Err(e) => {
                self.journal.add(Kind::System, card.as_ref(), format!("Monitor не открылся: {e:#}"));
                false
            }
        }
    }

    /// Шаг с общим логином: Monitor не трогаем, только помним, кто работает.
    fn tick_shared(&mut self, view: &ReaderView, now: Instant) {
        let state = self.shared.as_mut().expect("вызывается только с общим логином");
        if state.finished {
            return;
        }
        if !state.started {
            state.started = true;
            // Новый запуск — пока никто не вошёл.
            write_person(&state.cfg.person_file, None);
            let login = state.cfg.login.clone();
            let opened = self.open(&login, None);
            let state = self.shared.as_mut().expect("то же");
            state.finished = !opened;
            state.sign_in_from = opened.then_some(now);
            return;
        }

        if let Some(run) = &mut self.running
            && let Some(how) = self.control.exited(&mut run.proc)
        {
            self.running = None;
            let who = self.current();
            self.journal.add(Kind::System, who.as_ref(), format!("Monitor закрыт ({how}), пускач завершает работу"));
            self.shared.as_mut().expect("то же").finished = true;
            return;
        }

        // Окно входа — когда покажется Monitor, чтобы оно было поверх него.
        let state = self.shared.as_mut().expect("то же");
        if let Some(from) = state.sign_in_from
            && let Some(run) = &self.running
            && (self.control.ready(&run.proc) || now >= from + SIGN_IN_WAIT)
        {
            state.sign_in_from = None;
            if let Err(e) = self.control.sign_in() {
                self.journal.add(Kind::System, None, format!("Окно входа не открылось: {e:#}"));
            }
        }

        // Пропуск: без связи со считывателем ничего не знаем — ничего и не меняем.
        if !(view.service && view.connected) {
            return;
        }
        let state = self.shared.as_mut().expect("то же");
        if view.card == state.card {
            return;
        }
        let before = std::mem::replace(&mut state.card, view.card.clone());
        let person_file = state.cfg.person_file.clone();
        match view.card.as_deref() {
            Some(id) => match self.access.cards().find(|c| c.id == id).cloned() {
                Some(card) => {
                    if let Some(login) = self.logins.get(id) {
                        write_person(&person_file, Some(login));
                    }
                    self.journal.add(Kind::Access, Some(&card), "Приложил пропуск: работает в Monitor");
                }
                None => self.journal.add(Kind::Denied, None, format!("Пропуск {id} не зарегистрирован")),
            },
            None => {
                if let Some(card) = before.and_then(|id| self.access.cards().find(|c| c.id == id).cloned()) {
                    let text = "Убрал пропуск: Monitor открыт, на действия он спросит пропуск";
                    self.journal.add(Kind::Access, Some(&card), text);
                }
            }
        }
    }

    /// Кто сейчас работает (с общим логином).
    fn current(&self) -> Option<Card> {
        let state = self.shared.as_ref()?;
        let login = std::fs::read_to_string(&state.cfg.person_file).ok()?;
        self.by_login.get(login.trim()).cloned()
    }

    /// С общим логином: Monitor закрыт, пускачу пора завершаться.
    pub fn finished(&self) -> bool {
        self.shared.as_ref().is_some_and(|s| s.finished)
    }

    async fn close(&mut self, run: Running<M::Proc>, why: &str, timeout: Duration) {
        let text = match self.control.close(run.proc, timeout).await {
            Closed::Gracefully | Closed::AlreadyExited => {
                format!("Monitor ({}) закрыт: {why}", run.login)
            }
            Closed::Killed => {
                format!("Monitor ({}) закрыт принудительно: {why}; выход из EasyServer мог не записаться", run.login)
            }
        };
        self.journal.add(Kind::System, run.card.as_ref(), text);
    }

    /// Пускач останавливается: Monitor без контроля пропуска не оставляем.
    pub async fn shutdown(&mut self, timeout: Duration) {
        if let Some(run) = self.running.take() {
            self.close(run, "пускач остановлен", timeout).await;
        }
        if let Some(state) = &self.shared {
            write_person(&state.cfg.person_file, None);
        }
        self.journal.add(Kind::System, None, "Пускач Monitor остановлен");
    }

    /// Записи из журнала подтверждений (`rfid-confirm`): кто подтвердил
    /// пропуском действие в Monitor и кому отказано.
    pub fn log_confirm(&mut self, entries: &[Entry]) {
        for e in entries {
            self.journal.add_from(e);
        }
    }

    /// Записать в журнал события EasyServer: вход, выход, записи в теги.
    pub fn log_server(&mut self, events: Vec<ServerEvent>) {
        for event in events {
            let (login, kind, text) = match event {
                ServerEvent::Connected { login, project, machine } => {
                    let text = format!("Вошёл в EasyServer: проект {}, компьютер {machine}", project_name(&project));
                    (Some(login), Kind::Access, text)
                }
                ServerEvent::Disconnected { login, project, machine } => {
                    let text = format!("Вышел из EasyServer: проект {}, компьютер {machine}", project_name(&project));
                    (Some(login), Kind::Access, text)
                }
                ServerEvent::TagWrite { login, client_id, project, unit, property, value } => {
                    let text = format!("{unit}.{property} = {value} (проект {project})");
                    let who = login.or_else(|| Some(format!("подключение {client_id}")));
                    (who, Kind::Action, text)
                }
            };
            // С общим логином действия подписываем тем, кто сейчас работает.
            let shared = self.shared.as_ref().map(|s| s.cfg.login.as_str());
            let by_login = |l: &str| match shared {
                Some(s) if s.eq_ignore_ascii_case(l) => self.current(),
                _ => self.by_login.get(l).cloned(),
            };
            match login.as_deref().map(|l| (l, by_login(l))) {
                Some((_, Some(card))) => self.journal.add(kind, Some(&card), text),
                Some((login, None)) => self.journal.add_unregistered(kind, login, text),
                None => self.journal.add(kind, None, text),
            }
        }
    }

    fn log_reader(&mut self, view: &ReaderView) {
        if self.service_up != Some(view.service) {
            // Первый шаг без связи не пишем: сервис мог ещё не ответить.
            if self.service_up.is_some() || view.service {
                let text = if view.service {
                    "Связь с сервисом считывателя есть".to_string()
                } else {
                    format!("Нет связи с сервисом считывателя: {}", view.error.as_deref().unwrap_or("нет ответа"))
                };
                self.journal.add(Kind::System, None, text);
            }
            self.service_up = Some(view.service);
            self.reader_up = None;
        }
        if view.service && self.reader_up != Some(view.connected) {
            let text = if view.connected {
                format!("Считыватель на связи: {}", view.info)
            } else {
                format!("Считыватель не на связи: {}", view.error.as_deref().unwrap_or("причина неизвестна"))
            };
            self.journal.add(Kind::System, None, text);
            self.reader_up = Some(view.connected);
        }
    }
}

/// «T1_PLCNext_Demo.mpr» → «T1_PLCNext_Demo»: в журнале записей проект без расширения.
fn project_name(p: &str) -> &str {
    p.strip_suffix(".mpr").or_else(|| p.strip_suffix(".MPR")).unwrap_or(p)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use rfid_common::journal::read_all;

    use super::*;
    use crate::config::CardLogin;

    const VIEW: &str = "0001234560";
    const ENGINEER: &str = "0001234562";

    /// Monitor понарошку: запоминает, что с ним делали.
    #[derive(Default)]
    struct Fake {
        log: Rc<RefCell<Vec<String>>>,
        next_pid: u32,
        /// Процессы, которые «закрыли вручную».
        exited: Rc<RefCell<Vec<u32>>>,
        fail_start: bool,
        /// Главное окно Monitor уже видно.
        ready: bool,
    }

    impl MonitorControl for Fake {
        type Proc = u32;
        fn start(&mut self, login: &str) -> anyhow::Result<u32> {
            if self.fail_start {
                anyhow::bail!("нет файла");
            }
            self.next_pid += 1;
            self.log.borrow_mut().push(format!("start {login} {}", self.next_pid));
            Ok(self.next_pid)
        }
        fn pid(&self, proc: &u32) -> u32 {
            *proc
        }
        fn exited(&mut self, proc: &mut u32) -> Option<String> {
            self.exited.borrow().contains(proc).then(|| "код 0".into())
        }
        async fn close(&mut self, proc: u32, _timeout: Duration) -> Closed {
            self.log.borrow_mut().push(format!("close {proc}"));
            Closed::Gracefully
        }
        fn ready(&mut self, _proc: &u32) -> bool {
            self.ready
        }
        fn sign_in(&mut self) -> anyhow::Result<()> {
            self.log.borrow_mut().push("sign-in".into());
            Ok(())
        }
    }

    struct Bench {
        launcher: Launcher<Fake>,
        log: Rc<RefCell<Vec<String>>>,
        exited: Rc<RefCell<Vec<u32>>>,
        dir: std::path::PathBuf,
        t: Instant,
    }

    impl Bench {
        fn new(name: &str) -> Self {
            Self::with(name, Fake::default())
        }

        fn with(name: &str, fake: Fake) -> Self {
            Self::build(name, fake, false)
        }

        /// С общим логином USER; у «Инженера» есть пароль.
        fn shared(name: &str, fake: Fake) -> Self {
            Self::build(name, fake, true)
        }

        fn person(&self) -> String {
            std::fs::read_to_string(self.dir.join("person.txt")).unwrap_or_default()
        }

        fn build(name: &str, fake: Fake, shared: bool) -> Self {
            let dir = std::env::temp_dir().join(format!("rfid-monitor-launcher-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let cards = vec![
                CardLogin {
                    id: VIEW.into(),
                    name: "Смотритель".into(),
                    level: 0,
                    login: "VIEWER".into(),
                    password: None,
                },
                CardLogin {
                    id: ENGINEER.into(),
                    name: "Инженер".into(),
                    level: 2,
                    login: "ENGINEER".into(),
                    password: None,
                },
                CardLogin {
                    id: String::new(),
                    name: "Без пропуска".into(),
                    level: 1,
                    login: "NOCARD".into(),
                    password: None,
                },
            ];
            let configs: Vec<_> = cards
                .iter()
                .filter(|c| !c.id.is_empty())
                .map(|c| rfid_common::cards::CardConfig { id: c.id.clone(), name: c.name.clone(), level: c.level })
                .collect();
            let access = Access::new(&configs, Duration::from_secs(60));
            let journal = Journal::open(&dir.join("j.jsonl")).unwrap();
            let log = fake.log.clone();
            let exited = fake.exited.clone();
            let shared = shared.then(|| Shared { login: "USER".into(), person_file: dir.join("person.txt") });
            let launcher = Launcher::new(access, journal, fake, &cards, Duration::from_secs(1), shared);
            Self { launcher, log, exited, dir, t: Instant::now() }
        }

        async fn step(&mut self, card: Option<&str>, after_secs: u64) {
            self.t += Duration::from_secs(after_secs);
            let view = ReaderView {
                kind: "sim".into(),
                service: true,
                connected: true,
                card: card.map(Into::into),
                ..Default::default()
            };
            self.launcher.tick(&view, self.t).await;
        }

        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut *self.log.borrow_mut())
        }

        fn journal(&self) -> Vec<Entry> {
            read_all(&self.dir.join("j.jsonl")).unwrap()
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn card_opens_and_countdown_closes_monitor() {
        let mut b = Bench::new("open-close");
        b.step(None, 0).await;
        assert!(b.calls().is_empty());
        b.step(Some(ENGINEER), 1).await;
        assert_eq!(b.calls(), ["start ENGINEER 1"]);
        b.step(Some(ENGINEER), 1).await;
        assert!(b.calls().is_empty());

        // Убрали пропуск: Monitor работает, пока идёт отсчёт.
        b.step(None, 1).await;
        b.step(None, 59).await;
        assert!(b.calls().is_empty());
        b.step(None, 2).await;
        assert_eq!(b.calls(), ["close 1"]);

        let texts: Vec<String> = b.journal().into_iter().map(|e| e.text).collect();
        assert!(texts.iter().any(|t| t == "Monitor открыт под логином ENGINEER (PID 1)"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Monitor (ENGINEER) закрыт: доступ закрыт"), "{texts:?}");
    }

    #[tokio::test]
    async fn returning_card_keeps_monitor() {
        let mut b = Bench::new("return");
        b.step(Some(VIEW), 0).await;
        b.step(None, 1).await;
        b.step(Some(VIEW), 30).await;
        assert_eq!(b.calls(), ["start VIEWER 1"]);
    }

    #[tokio::test]
    async fn switching_card_reopens_under_new_login() {
        let mut b = Bench::new("switch");
        b.step(Some(VIEW), 0).await;
        b.step(Some(ENGINEER), 1).await;
        assert_eq!(b.calls(), ["start VIEWER 1", "close 1", "start ENGINEER 2"]);
        let last = b.journal().pop().unwrap();
        assert_eq!(last.who.as_deref(), Some("Инженер"));
        assert_eq!(last.level, Some(2));
    }

    #[tokio::test]
    async fn closed_by_hand_waits_for_card_again() {
        let mut b = Bench::new("by-hand");
        b.step(Some(ENGINEER), 0).await;
        b.exited.borrow_mut().push(1);
        b.step(Some(ENGINEER), 1).await;
        b.step(Some(ENGINEER), 1).await;
        assert_eq!(b.calls(), ["start ENGINEER 1"]);
        assert!(b.journal().iter().any(|e| e.text == "Monitor закрыт не пускачом (код 0)"));

        // Приложили пропуск заново — Monitor снова открыт.
        b.step(None, 1).await;
        b.step(Some(ENGINEER), 1).await;
        assert_eq!(b.calls(), ["start ENGINEER 2"]);
    }

    #[tokio::test]
    async fn failed_start_is_logged_once() {
        let mut b = Bench::with("fail", Fake { fail_start: true, ..Default::default() });
        b.step(Some(ENGINEER), 0).await;
        b.step(Some(ENGINEER), 1).await;
        let failures = b.journal().iter().filter(|e| e.text.starts_with("Monitor не открылся")).count();
        assert_eq!(failures, 1);
    }

    #[tokio::test]
    async fn shared_login_opens_at_once_and_never_restarts() {
        let mut b = Bench::shared("shared", Fake::default());
        b.step(None, 0).await;
        assert_eq!(b.calls(), ["start USER 1"]);
        // Главного окна ещё нет — окно входа ждёт его, но не дольше 20 с.
        b.step(None, 1).await;
        assert!(b.calls().is_empty());
        b.step(None, 20).await;
        assert_eq!(b.calls(), ["sign-in"]);

        b.step(Some(VIEW), 1).await;
        assert_eq!(b.person(), "VIEWER");
        b.step(Some(ENGINEER), 1).await;
        assert_eq!(b.person(), "ENGINEER");
        // Убрали пропуск и ждём сколько угодно — Monitor тот же, человек тот же.
        b.step(None, 1).await;
        b.step(None, 3600).await;
        assert_eq!(b.person(), "ENGINEER");
        b.step(Some("999"), 1).await;
        assert!(b.calls().is_empty());
        assert_eq!(b.person(), "ENGINEER");
        assert!(!b.launcher.finished());

        let texts: Vec<_> = b.journal().into_iter().map(|e| (e.who.unwrap_or_default(), e.text)).collect();
        let has = |who: &str, text: &str| texts.iter().any(|(w, t)| w == who && t.starts_with(text));
        assert!(has("", "Monitor открыт под логином USER (PID 1)"), "{texts:?}");
        assert!(has("Смотритель", "Приложил пропуск"), "{texts:?}");
        assert!(has("Инженер", "Убрал пропуск"), "{texts:?}");
        assert!(has("", "Пропуск 999 не зарегистрирован"), "{texts:?}");
    }

    #[tokio::test]
    async fn shared_login_waits_for_monitor_window_and_ends_with_it() {
        let mut b = Bench::shared("shared-end", Fake { ready: true, ..Default::default() });
        std::fs::create_dir_all(&b.dir).unwrap();
        std::fs::write(b.dir.join("person.txt"), "ENGINEER").unwrap();
        b.step(Some(ENGINEER), 0).await;
        // Прошлый запуск не в счёт: пока никто не вошёл.
        assert_eq!(b.person(), "");
        b.step(Some(ENGINEER), 1).await;
        assert_eq!(b.calls(), ["start USER 1", "sign-in"]);
        assert_eq!(b.person(), "ENGINEER");

        // Вошли паролем (пишет rfid-confirm): действия USER — от его имени.
        std::fs::write(b.dir.join("person.txt"), "NOCARD").unwrap();
        b.launcher.log_server(vec![ServerEvent::TagWrite {
            login: Some("USER".into()),
            client_id: 5,
            project: "T1".into(),
            unit: "V1".into(),
            property: "CMD".into(),
            value: "1".into(),
        }]);
        let last = b.journal().pop().unwrap();
        assert_eq!((last.who.as_deref(), last.card.as_deref(), last.level), (Some("Без пропуска"), None, Some(1)));

        b.exited.borrow_mut().push(1);
        b.step(Some(ENGINEER), 1).await;
        assert!(b.launcher.finished());
        b.step(None, 1).await;
        assert!(b.calls().is_empty());
        b.launcher.shutdown(Duration::from_secs(1)).await;
        assert_eq!(b.person(), "");
        assert!(b.journal().iter().any(|e| {
            e.text.starts_with("Monitor закрыт (код 0), пускач завершает работу")
        }));
    }

    #[tokio::test]
    async fn server_events_are_signed_by_card_owner() {
        let mut b = Bench::new("server");
        b.launcher.log_server(vec![
            ServerEvent::Connected { login: "ENGINEER".into(), project: "T1.mpr".into(), machine: "PC".into() },
            ServerEvent::TagWrite {
                login: Some("ENGINEER".into()),
                client_id: 5,
                project: "T1".into(),
                unit: "V1".into(),
                property: "CMD".into(),
                value: "1".into(),
            },
            ServerEvent::TagWrite {
                login: Some("USER".into()),
                client_id: 6,
                project: "T1".into(),
                unit: "V2".into(),
                property: "CMD".into(),
                value: "0".into(),
            },
            ServerEvent::TagWrite {
                login: None,
                client_id: 7,
                project: "T1".into(),
                unit: "V3".into(),
                property: "CMD".into(),
                value: "0".into(),
            },
        ]);
        let j = b.journal();
        assert_eq!(j[0].text, "Вошёл в EasyServer: проект T1, компьютер PC");
        assert_eq!(
            (j[1].who.as_deref(), j[1].card.as_deref(), j[1].kind),
            (Some("Инженер"), Some(ENGINEER), Kind::Action)
        );
        assert_eq!(j[1].text, "V1.CMD = 1 (проект T1)");
        assert_eq!((j[2].who.as_deref(), j[2].card.as_deref()), (Some("USER"), None));
        assert_eq!(j[3].who.as_deref(), Some("подключение 7"));
    }
}
