//! Подтверждение действия в Monitor пропуском (`rfid-confirm`).
//!
//! Monitor перед записью свойства выполняет его событие OnCanChange. Туда
//! `rfid-monitor --confirm-install` вписывает вызов этой программы с ожиданием:
//!
//! ```text
//! if (self.allocate='C')
//!   return(run('"'+AppFace.ExeDir+'..\rfid-valve-panel\rfid-confirm.exe" --prop A5HL1.ST … --login "'+self.login+'"', true, 1)=100);
//! end;
//! return(true);
//! ```
//!
//! Путь к программе записан от папки Monitor (`AppFace.ExeDir` — папка, откуда
//! запущен Monitor), поэтому общую папку с EasyServer и пускачом можно
//! переносить. Если они на разных дисках — полный путь ([`ExePath`]).
//!
//! `run(…, true)` ждёт, пока программа закроется, и возвращает её код.
//! Запись уходит на сервер, только если код равен [`CONFIRMED`]. Закрыть окно
//! крестиком, снять задачу, не успеть, сбой — любой другой код, записи нет.
//! Код успеха не 0: `run` без ожидания всегда возвращает 0.
//!
//! В EasyServer то же событие выполняется ещё раз (`allocate` там `'S'`),
//! и там оно ничего не спрашивает.
//!
//! Правила окна:
//! - пропуск, который уже лежит на считывателе, подтверждает сразу; с
//!   `retap = true` в `[confirm]` — не считается, его надо снять и приложить
//!   снова;
//! - пропуск должен быть того, под чьим логином открыт Monitor: другой
//!   пропуск пускач принял бы за смену человека и переоткрыл Monitor.
//!   Если Monitor открыт под общим логином (`[monitor] login`), подходит
//!   пропуск любого человека из настроек — человек меняется, Monitor нет;
//! - уровень пропуска не ниже нужного для этого свойства (`[confirm]`);
//! - вместо пропуска можно ввести логин и пароль (если пароль задан), по тем
//!   же правилам.
//!
//! Тот же автомат служит окну входа (`rfid-confirm --sign-in`): общий логин,
//! уровень «просмотр», лежащий пропуск считается.

use std::path::{Component, Path};
use std::time::{Duration, Instant};

use rfid_common::access::Level;
use rfid_common::service::ReaderView;

use crate::config::CardLogin;

/// Код выхода «подтверждено». Всё остальное — отказ.
pub const CONFIRMED: i32 = 100;
/// Закрыли окно, нажали «Отмена» или Esc.
pub const CANCELLED: i32 = 1;
/// Время вышло.
pub const TIMED_OUT: i32 = 2;
/// Ошибка: нет настроек, неверные ключи.
pub const FAILED: i32 = 3;

/// Первая строка скрипта: по ней `--install` и `--remove` узнают свой скрипт.
pub const SCRIPT_MARK: &str = "// rfid-confirm:";

/// Можно ли вписать скрипт свойству с таким именем. Monitor называет
/// функцию события `OnCanChange<имя свойства>`, и имя должно быть
/// идентификатором интерпретатора: латиница, `_`, кириллица А–я, цифры не
/// первыми (`Iner.pas`). У `NODEENABLED[ 2 ]` не выйдет: весь объект не
/// скомпилируется, и проект не загрузится.
pub fn scriptable_name(name: &str) -> bool {
    let letter = |c: char| c.is_ascii_alphabetic() || c == '_' || ('А'..='я').contains(&c);
    let mut chars = name.chars();
    chars.next().is_some_and(letter) && chars.all(|c| letter(c) || c.is_ascii_digit())
}

/// В строках интерпретатора нет экранирования: кавычки и переводы строк убираем.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '\'' | '"' | '\r' | '\n')).collect()
}

/// Где Monitor найдёт `rfid-confirm.exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExePath {
    /// Полный путь: `D:\RFID\rfid-valve-panel\rfid-confirm.exe`.
    Absolute(String),
    /// От папки Monitor: `..\rfid-valve-panel\rfid-confirm.exe`.
    FromMonitor(String),
}

impl ExePath {
    /// От папки Monitor `monitor_dir`, если программа на том же диске, иначе
    /// полный путь. Оба пути — полные.
    pub fn new(monitor_dir: &Path, exe: &Path) -> Self {
        match relative(monitor_dir, exe) {
            Some(rel) => Self::FromMonitor(rel),
            None => Self::Absolute(exe.to_string_lossy().into_owned()),
        }
    }

    /// Для человека.
    pub fn describe(&self) -> String {
        match self {
            Self::Absolute(p) => p.clone(),
            Self::FromMonitor(p) => format!("<папка Monitor>\\{p}"),
        }
    }

    /// Начало командной строки в скрипте: строка интерпретатора с путём в
    /// двойных кавычках, без закрывающей одинарной.
    fn script_start(&self) -> String {
        match self {
            Self::Absolute(p) => format!("'\"{}\"", clean(p)),
            Self::FromMonitor(p) => format!("'\"'+AppFace.ExeDir+'{}\"", clean(p)),
        }
    }
}

/// Путь от папки `from` к `to` с `\` для Windows; `None`, если пути не
/// полные или на разных дисках. `..` в путях убираются, регистр не важен.
fn relative(from: &Path, to: &Path) -> Option<String> {
    // Диск и папки по порядку; `None` — путь не полный.
    fn parts(p: &Path) -> Option<(String, Vec<String>)> {
        let (mut prefix, mut rooted, mut dirs) = (String::new(), false, Vec::<String>::new());
        for c in p.components() {
            match c {
                Component::Prefix(x) => prefix = x.as_os_str().to_string_lossy().to_lowercase(),
                Component::RootDir => rooted = true,
                Component::CurDir => {}
                Component::ParentDir => {
                    dirs.pop();
                }
                Component::Normal(x) => dirs.push(x.to_string_lossy().into_owned()),
            }
        }
        rooted.then_some((prefix, dirs))
    }
    let ((from_disk, from), (to_disk, to)) = (parts(from)?, parts(to)?);
    if from_disk != to_disk {
        return None;
    }
    let common = from.iter().zip(&to).take_while(|(a, b)| a.to_lowercase() == b.to_lowercase()).count();
    let mut rel: Vec<&str> = vec![".."; from.len() - common];
    rel.extend(to[common..].iter().map(String::as_str));
    (!rel.is_empty()).then(|| rel.join("\\"))
}

/// Текст OnCanChange для свойства `prop` (`A5HL1.ST`).
pub fn script(exe: &ExePath, prop: &str, caption: &str) -> String {
    format!(
        "{SCRIPT_MARK} подтверждение пропуском, вписано rfid-monitor --confirm-install\r\n\
         if (self.allocate='C')\r\n\
         \x20 return(run({start} --prop {prop} --caption \"{caption}\" --login \"'+self.login+'\"', true, 1)={CONFIRMED});\r\n\
         end;\r\n\
         return(true);",
        start = exe.script_start(),
        prop = clean(prop),
        caption = clean(caption),
    )
}

/// Что спрашиваем.
#[derive(Debug, Clone)]
pub struct Request {
    /// `A5HL1.ST`.
    pub prop: String,
    /// Подпись свойства в проекте: «Состояние».
    pub caption: String,
    /// Логин, под которым открыт Monitor.
    pub login: String,
    /// Нужный уровень пропуска.
    pub level: Level,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Ждём действия человека.
    Wait,
    /// Что-то не так: чужой пропуск, мало прав, нет считывателя.
    Bad,
    Good,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub text: String,
    pub tone: Tone,
}

/// Чем человек подтвердил.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Card,
    Password,
}

impl Method {
    /// «Подтвердил …», «Вошёл …».
    pub fn word(self) -> &'static str {
        match self {
            Self::Card => "пропуском",
            Self::Password => "паролем",
        }
    }
}

/// Чем кончилось.
#[derive(Debug, Clone, PartialEq)]
pub enum Done {
    Confirmed(CardLogin, Method),
    TimedOut,
}

/// Приложенный пропуск не подошёл — для журнала.
#[derive(Debug, Clone, PartialEq)]
pub struct Rejected {
    pub card: Option<CardLogin>,
    pub id: String,
    pub why: String,
}

#[derive(Debug, Default)]
pub struct Tick {
    pub done: Option<Done>,
    pub rejected: Option<Rejected>,
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    /// Ещё не знаем, что лежит на считывателе.
    Unknown,
    /// На считывателе пропуск, который был там до окна или не подошёл.
    WaitRemove {
        why: Option<String>,
    },
    WaitCard {
        why: Option<String>,
    },
    Done,
}

pub struct Confirm {
    request: Request,
    cards: Vec<CardLogin>,
    deadline: Instant,
    phase: Phase,
    /// Почему подтвердить нельзя вообще (Monitor открыт под логином без пропуска).
    impossible: Option<String>,
    /// Что показать про связь со считывателем.
    link: Option<String>,
    /// Лежащий пропуск не считается: снять и приложить снова.
    retap: bool,
    /// Monitor открыт под общим логином: подходит любой человек из настроек.
    shared: bool,
    /// Что не так с введённым паролем; держится до следующего события пропуска.
    note: Option<String>,
}

impl Confirm {
    pub fn new(request: Request, cards: Vec<CardLogin>, timeout: Duration, now: Instant) -> Self {
        let login = request.login.trim();
        let impossible = if login.is_empty() {
            Some("Monitor не сообщил, под каким логином он открыт".to_string())
        } else if !cards.iter().any(|c| c.login.eq_ignore_ascii_case(login)) {
            Some(format!("Monitor открыт под логином {login}, к нему не привязан ни один пропуск"))
        } else {
            None
        };
        Self {
            request,
            cards,
            deadline: now + timeout,
            phase: Phase::Unknown,
            impossible,
            link: None,
            retap: true,
            shared: false,
            note: None,
        }
    }

    /// Monitor открыт под общим логином: подтвердить может любой человек из
    /// настроек, уровень — его собственный.
    pub fn shared(mut self, shared: bool) -> Self {
        self.shared = shared;
        if shared {
            self.impossible =
                self.cards.is_empty().then(|| "В monitor.toml нет ни одного человека с пропуском".to_string());
        }
        self
    }

    /// `false` — пропуск, лежащий на считывателе, когда окно открылось,
    /// подтверждает сразу. По умолчанию `true`: надо снять и приложить снова.
    pub fn retap(mut self, retap: bool) -> Self {
        self.retap = retap;
        self
    }

    pub fn request(&self) -> &Request {
        &self.request
    }

    /// Пропуск того, под чьим логином открыт Monitor. С общим логином — нет.
    pub fn owner(&self) -> Option<&CardLogin> {
        if self.shared {
            return None;
        }
        let login = self.request.login.trim();
        self.cards.iter().find(|c| c.login.eq_ignore_ascii_case(login))
    }

    pub fn is_shared(&self) -> bool {
        self.shared
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }

    /// Очередной ответ сервиса считывателя.
    pub fn observe(&mut self, view: &ReaderView, now: Instant) -> Tick {
        let mut tick = Tick::default();
        if self.phase == Phase::Done {
            return tick;
        }
        if now >= self.deadline {
            self.phase = Phase::Done;
            tick.done = Some(Done::TimedOut);
            return tick;
        }
        // Без связи пропуск «пропадает»; когда связь вернётся, лежащий
        // пропуск нельзя принять за новое прикладывание — начинаем заново.
        self.link = if !view.service {
            Some("Нет связи с сервисом считывателя".into())
        } else if !view.connected {
            Some(view.error.clone().map_or("Считыватель не подключён".into(), |e| {
                format!("Считыватель не подключён: {e}")
            }))
        } else {
            None
        };
        if self.link.is_some() {
            self.phase = Phase::Unknown;
            return tick;
        }
        let card = view.card.as_deref();
        let before = self.phase.clone();
        self.phase = match (std::mem::replace(&mut self.phase, Phase::Unknown), card) {
            (Phase::Unknown, Some(id)) if !self.retap => self.decide(id, &mut tick),
            (Phase::Unknown, Some(_)) => Phase::WaitRemove { why: None },
            (Phase::Unknown, None) => Phase::WaitCard { why: None },
            (Phase::WaitRemove { why }, Some(_)) => Phase::WaitRemove { why },
            (Phase::WaitRemove { why }, None) | (Phase::WaitCard { why }, None) => Phase::WaitCard { why },
            (Phase::WaitCard { .. }, Some(id)) => self.decide(id, &mut tick),
            (Phase::Done, _) => Phase::Done,
        };
        if self.phase != before {
            self.note = None;
        }
        tick
    }

    /// Вместо пропуска ввели логин и пароль. Работает и без считывателя.
    pub fn password(&mut self, login: &str, password: &str) -> Tick {
        let mut tick = Tick::default();
        if self.phase == Phase::Done {
            return tick;
        }
        let login = login.trim();
        let person = self.cards.iter().find(|c| c.login.eq_ignore_ascii_case(login));
        let ok = person.is_some_and(|p| p.password.as_deref().is_some_and(|h| crate::password::verify(h, password)));
        let result = match person {
            Some(p) if ok => self.check_person(p, ""),
            // Чей логин и задан ли у него пароль — не подсказываем; и в журнал
            // не пишем от имени владельца логина: ввести мог кто угодно.
            _ => {
                let shown = if login.is_empty() { "логин не введён" } else { login };
                let why = format!("Неверный логин или пароль ({shown})");
                Err(Box::new(Rejected { card: None, id: String::new(), why }))
            }
        };
        match result {
            Ok(person) => {
                self.phase = Phase::Done;
                self.note = None;
                tick.done = Some(Done::Confirmed(person, Method::Password));
            }
            Err(rejected) => {
                self.note = Some(rejected.why.clone());
                tick.rejected = Some(*rejected);
            }
        }
        tick
    }

    /// Пропуск на считывателе засчитывается: подтверждение или отказ.
    fn decide(&self, id: &str, tick: &mut Tick) -> Phase {
        match self.check(id) {
            Ok(card) => {
                tick.done = Some(Done::Confirmed(card, Method::Card));
                Phase::Done
            }
            Err(rejected) => {
                let why = rejected.why.clone();
                tick.rejected = Some(*rejected);
                Phase::WaitRemove { why: Some(why) }
            }
        }
    }

    fn check(&self, id: &str) -> Result<CardLogin, Box<Rejected>> {
        let Some(card) = self.cards.iter().find(|c| c.id == id) else {
            let why = format!("Пропуск {id} не зарегистрирован");
            return Err(Box::new(Rejected { card: None, id: id.to_string(), why }));
        };
        self.check_person(card, id)
    }

    /// Подходит ли человек (по пропуску `id` или по паролю — `id` пустой).
    fn check_person(&self, card: &CardLogin, id: &str) -> Result<CardLogin, Box<Rejected>> {
        let reject =
            |card: Option<&CardLogin>, why: String| Box::new(Rejected { card: card.cloned(), id: id.to_string(), why });
        if let Some(why) = &self.impossible {
            return Err(reject(Some(card), why.clone()));
        }
        if !self.shared && !card.login.eq_ignore_ascii_case(self.request.login.trim()) {
            let why = format!("Это {}, а Monitor открыт под логином {}", card.name, self.request.login.trim());
            return Err(reject(Some(card), why));
        }
        let have = Level::from_u8(card.level).unwrap_or(Level::View);
        if have < self.request.level {
            let need = self.request.level;
            let why = format!(
                "{}: уровень {} ({}), а нужен {} ({})",
                card.name,
                have.as_u8(),
                have.title(),
                need.as_u8(),
                need.title()
            );
            return Err(reject(Some(card), why));
        }
        Ok(card.clone())
    }

    /// Главная строка окна.
    pub fn status(&self) -> Status {
        let wait = |text: &str| Status { text: text.into(), tone: Tone::Wait };
        let bad = |text: &str| Status { text: text.into(), tone: Tone::Bad };
        if let Some(why) = &self.impossible {
            return bad(why);
        }
        if let Some(note) = &self.note {
            return bad(note);
        }
        if let Some(link) = &self.link {
            return bad(link);
        }
        match &self.phase {
            Phase::Unknown => wait("Связь со считывателем…"),
            Phase::WaitRemove { why: Some(why) } => bad(&format!("{why}. Снимите пропуск")),
            Phase::WaitRemove { why: None } => wait("Снимите пропуск со считывателя и приложите снова"),
            Phase::WaitCard { why: Some(why) } => bad(&format!("{why}. Приложите нужный пропуск")),
            Phase::WaitCard { why: None } => wait("Приложите пропуск"),
            Phase::Done => Status { text: "Готово".into(), tone: Tone::Good },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cards() -> Vec<CardLogin> {
        let card = |id: &str, name: &str, level, login: &str| CardLogin {
            id: id.into(),
            name: name.into(),
            level,
            login: login.into(),
            password: None,
        };
        vec![card("111", "Оператор", 1, "OPER"), card("222", "Инженер", 2, "ENG"), card("333", "Гость", 0, "GUEST")]
    }

    fn request(login: &str, level: Level) -> Request {
        Request { prop: "A5HL1.ST".into(), caption: "Состояние".into(), login: login.into(), level }
    }

    fn view(card: Option<&str>) -> ReaderView {
        ReaderView { service: true, connected: true, card: card.map(Into::into), ..Default::default() }
    }

    const T: Duration = Duration::from_secs(20);

    #[test]
    fn fresh_tap_of_own_card_confirms() {
        let t0 = Instant::now();
        let mut c = Confirm::new(request("oper", Level::Operate), cards(), T, t0);
        assert_eq!(c.status().text, "Связь со считывателем…");
        assert!(c.observe(&view(None), t0).done.is_none());
        assert_eq!(c.status().text, "Приложите пропуск");
        let tick = c.observe(&view(Some("111")), t0);
        assert!(matches!(tick.done, Some(Done::Confirmed(ref card, Method::Card)) if card.name == "Оператор"));
        // После решения окно ничего не меняет.
        assert!(c.observe(&view(None), t0 + T).done.is_none());
    }

    #[test]
    fn card_left_on_reader_does_not_count() {
        let t0 = Instant::now();
        let mut c = Confirm::new(request("OPER", Level::Operate), cards(), T, t0);
        assert!(c.observe(&view(Some("111")), t0).done.is_none());
        assert!(c.observe(&view(Some("111")), t0).done.is_none());
        assert!(c.status().text.starts_with("Снимите пропуск"));
        assert!(c.observe(&view(None), t0).done.is_none());
        assert!(matches!(c.observe(&view(Some("111")), t0).done, Some(Done::Confirmed(..))));
    }

    #[test]
    fn card_on_reader_confirms_without_retap() {
        let t0 = Instant::now();
        let mut c = Confirm::new(request("OPER", Level::Operate), cards(), T, t0).retap(false);
        assert!(
            matches!(c.observe(&view(Some("111")), t0).done, Some(Done::Confirmed(ref card, _)) if card.login == "OPER")
        );
        // Лежит свой, но уровня мало: отказ, дальше — как обычно, снять и приложить.
        let mut c = Confirm::new(request("OPER", Level::Engineer), cards(), T, t0).retap(false);
        assert!(c.observe(&view(Some("111")), t0).rejected.is_some());
        assert!(c.observe(&view(Some("111")), t0).rejected.is_none());
        assert_eq!(c.status().tone, Tone::Bad);
        // Пропуска нет — ждём, как обычно.
        let mut c = Confirm::new(request("OPER", Level::Operate), cards(), T, t0).retap(false);
        assert!(c.observe(&view(None), t0).done.is_none());
        assert_eq!(c.status().text, "Приложите пропуск");
        assert!(matches!(c.observe(&view(Some("111")), t0).done, Some(Done::Confirmed(..))));
    }

    #[test]
    fn reconnect_does_not_look_like_a_tap() {
        let t0 = Instant::now();
        let mut c = Confirm::new(request("OPER", Level::Operate), cards(), T, t0);
        c.observe(&view(None), t0);
        // Связь пропала (пропуск «исчез»), вернулась с лежащим пропуском.
        c.observe(&ReaderView::default(), t0);
        assert_eq!(c.status().tone, Tone::Bad);
        assert!(c.observe(&view(Some("111")), t0).done.is_none());
        assert!(c.status().text.starts_with("Снимите пропуск"));
    }

    #[test]
    fn wrong_cards_are_rejected_and_logged() {
        let t0 = Instant::now();
        let mut c = Confirm::new(request("OPER", Level::Engineer), cards(), T, t0);
        c.observe(&view(None), t0);
        // Свой пропуск, но уровень 1 при нужном 2.
        let r = c.observe(&view(Some("111")), t0).rejected.unwrap();
        assert!(r.why.contains("нужен 2"), "{}", r.why);
        assert_eq!(c.status().tone, Tone::Bad);
        // Пока не сняли, второй раз не проверяем.
        assert!(c.observe(&view(Some("111")), t0).rejected.is_none());
        c.observe(&view(None), t0);
        // Чужой пропуск с нужным уровнем тоже не подходит.
        let r = c.observe(&view(Some("222")), t0).rejected.unwrap();
        assert!(r.why.contains("открыт под логином OPER"), "{}", r.why);
        c.observe(&view(None), t0);
        let r = c.observe(&view(Some("999")), t0).rejected.unwrap();
        assert!(r.card.is_none() && r.why.contains("не зарегистрирован"));
        assert!(c.observe(&view(None), t0 + T).done == Some(Done::TimedOut));
    }

    #[test]
    fn shared_login_takes_anyone_with_enough_level() {
        let t0 = Instant::now();
        let mut c = Confirm::new(request("USER", Level::Operate), cards(), T, t0).shared(true).retap(false);
        assert!(c.owner().is_none());
        // Лежит пропуск инженера — он и подтверждает, Monitor под USER.
        assert!(
            matches!(c.observe(&view(Some("222")), t0).done, Some(Done::Confirmed(ref p, Method::Card)) if p.name == "Инженер")
        );
        // Гостю (уровень 0) управление не положено.
        let mut c = Confirm::new(request("USER", Level::Operate), cards(), T, t0).shared(true).retap(false);
        let r = c.observe(&view(Some("333")), t0).rejected.unwrap();
        assert!(r.why.contains("нужен 1"), "{}", r.why);
        // Без общего логина USER — логин без пропуска.
        let c = Confirm::new(request("USER", Level::Operate), cards(), T, t0);
        assert!(c.status().text.contains("не привязан"));
    }

    #[test]
    fn password_instead_of_card() {
        let t0 = Instant::now();
        let mut people = cards();
        people[0].password = Some(crate::password::hash_for_tests("1"));
        let mut c = Confirm::new(request("USER", Level::Operate), people.clone(), T, t0).shared(true);
        c.observe(&view(None), t0);
        let r = c.password("oper", "2").rejected.unwrap();
        assert!(r.why.starts_with("Неверный логин или пароль"), "{}", r.why);
        assert_eq!(c.status().tone, Tone::Bad);
        // У ENG пароля нет — так же «неверный», без подсказок.
        assert!(c.password("ENG", "").rejected.is_some());
        assert!(
            matches!(c.password(" Oper ", "1").done, Some(Done::Confirmed(ref p, Method::Password)) if p.login == "OPER")
        );
        // После решения пароль ничего не меняет.
        assert!(c.password("oper", "1").done.is_none());

        // Monitor под логином ENG: пароль OPER не подходит, как и его пропуск.
        let mut c = Confirm::new(request("ENG", Level::Operate), people.clone(), T, t0);
        assert!(c.password("oper", "1").rejected.unwrap().why.contains("открыт под логином ENG"));
        // Без связи со считывателем пароль всё равно работает.
        let mut c = Confirm::new(request("OPER", Level::Operate), people, T, t0);
        c.observe(&ReaderView::default(), t0);
        assert!(c.password("OPER", "1").done.is_some());
    }

    #[test]
    fn login_without_card_cannot_confirm() {
        let t0 = Instant::now();
        let mut c = Confirm::new(request("USER", Level::View), cards(), T, t0);
        assert!(c.status().text.contains("USER"));
        c.observe(&view(None), t0);
        let r = c.observe(&view(Some("111")), t0).rejected.unwrap();
        assert!(r.why.contains("USER"));
        let empty = Confirm::new(request(" ", Level::View), cards(), T, t0);
        assert!(empty.status().text.contains("не сообщил"));
    }

    #[test]
    fn script_names() {
        for ok in ["ST", "M", "М", "P_MAX_V", "_x1", "Состояние"] {
            assert!(scriptable_name(ok), "{ok}");
        }
        for bad in ["NODEENABLED[ 2 ]", "1ST", "", "A B", "Ёлка", "A-B"] {
            assert!(!scriptable_name(bad), "{bad}");
        }
    }

    #[test]
    fn script_calls_confirm_and_checks_code() {
        let abs = ExePath::Absolute(r"D:\RFID\rfid-confirm.exe".into());
        let s = script(&abs, "A5HL1.ST", "Сост'ояние \"лампы\"");
        assert!(s.starts_with(SCRIPT_MARK));
        assert!(s.contains(r#"run('"D:\RFID\rfid-confirm.exe" --prop A5HL1.ST --caption "Состояние лампы" --login "'+self.login+'"', true, 1)=100"#), "{s}");
        assert!(s.contains("if (self.allocate='C')"));
        assert!(s.ends_with("return(true);"));

        let rel = ExePath::FromMonitor(r"..\rfid-valve-panel\rfid-confirm.exe".into());
        let s = script(&rel, "A5HL1.ST", "Состояние");
        assert!(s.contains(r#"run('"'+AppFace.ExeDir+'..\rfid-valve-panel\rfid-confirm.exe" --prop A5HL1.ST --caption "Состояние" --login "'+self.login+'"', true, 1)=100"#), "{s}");
    }

    #[test]
    fn path_from_monitor() {
        let rel = |a: &str, b: &str| relative(Path::new(a), Path::new(b));
        assert_eq!(
            rel("/d/RFID/EasyServer", "/d/RFID/rfid-valve-panel/rfid-confirm.exe").as_deref(),
            Some(r"..\rfid-valve-panel\rfid-confirm.exe")
        );
        assert_eq!(
            rel("/d/RFID/rfid-valve-panel/../EasyServer", "/d/RFID/rfid-valve-panel/rfid-confirm.exe").as_deref(),
            Some(r"..\rfid-valve-panel\rfid-confirm.exe")
        );
        assert_eq!(
            rel("/d/RFID/EasyServer", "/d/RFID/EasyServer/rfid-confirm.exe").as_deref(),
            Some("rfid-confirm.exe")
        );
        assert_eq!(rel("/d/rfid/easyserver", "/D/RFID/x.exe").as_deref(), Some(r"..\x.exe"));
        assert_eq!(rel("EasyServer", "/d/x.exe"), None);
        assert_eq!(
            ExePath::new(Path::new("/a/E"), Path::new("/a/r/c.exe")),
            ExePath::FromMonitor(r"..\r\c.exe".into())
        );
    }
}
