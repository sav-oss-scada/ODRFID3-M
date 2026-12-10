//! Доступ по пропуску: кто сейчас работает за пультом и с какими правами.
//!
//! Автомат получает раз в период опроса номер карты, которая лежит на
//! считывателе (или `None`), и сам решает, открыт ли доступ:
//!
//! ```text
//!   Закрыт ──известный пропуск──▶ Открыт ──пропуск убран──▶ Отсчёт
//!     ▲                             ▲                         │
//!     │                             └──пропуск вернули────────┤
//!     └──────────────────отсчёт истёк─────────────────────────┘
//! ```
//!
//! Во время отсчёта права сохраняются: доступ закрывается только когда
//! время вышло. Другой зарегистрированный пропуск сразу заменяет сеанс.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::cards::CardConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// 0 — только просмотр.
    View,
    /// 1 — открыть и закрыть клапаны.
    Operate,
    /// 2 — полный доступ: параметры, проекты, заблокированные клапаны.
    Engineer,
}

impl Level {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::View),
            1 => Some(Self::Operate),
            2 => Some(Self::Engineer),
            _ => None,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::View => "просмотр",
            Self::Operate => "управление",
            Self::Engineer => "полный доступ",
        }
    }
}

impl Serialize for Level {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u8(self.as_u8())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Card {
    pub id: String,
    pub name: String,
    pub level: Level,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Session {
    Locked,
    Active { card: Card },
    Grace { card: Card, deadline: Instant },
}

/// Что произошло за один шаг — для журнала.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessEvent {
    LoggedIn(Card),
    Removed(Card),
    Returned(Card),
    Switched { from: Card, to: Card },
    Expired(Card),
    ClosedByUser(Card),
    UnknownCard(String),
}

impl AccessEvent {
    /// Чей это сеанс и что записать в журнал. `grace` — длина отсчёта.
    pub fn describe(&self, grace: Duration) -> (Option<&Card>, String) {
        let grace = grace.as_secs();
        match self {
            Self::LoggedIn(c) => {
                (Some(c), format!("Вход по пропуску, уровень {} ({})", c.level.as_u8(), c.level.title()))
            }
            Self::Removed(c) => (Some(c), format!("Пропуск убран со считывателя, доступ закроется через {grace} с")),
            Self::Returned(c) => (Some(c), "Пропуск возвращён".into()),
            Self::Switched { from, to } => {
                let text = format!(
                    "Смена пропуска: {} → {}, уровень {} ({})",
                    from.name,
                    to.name,
                    to.level.as_u8(),
                    to.level.title()
                );
                (Some(to), text)
            }
            Self::Expired(c) => (Some(c), format!("Доступ закрыт: пропуск не вернули за {grace} с")),
            Self::ClosedByUser(c) => (Some(c), "Нажал «Закрыть доступ сейчас»".into()),
            Self::UnknownCard(id) => (None, format!("Незарегистрированный пропуск {id}")),
        }
    }
}

pub struct Access {
    cards: HashMap<String, Card>,
    grace: Duration,
    session: Session,
    /// Карта на считывателе при прошлом шаге — чтобы не писать в журнал
    /// про неизвестный пропуск каждую секунду.
    last_seen: Option<String>,
}

impl Access {
    pub fn new(cards: &[CardConfig], grace: Duration) -> Self {
        let cards = cards
            .iter()
            .map(|c| {
                let level = Level::from_u8(c.level).expect("уровень проверен при загрузке настроек");
                let card = Card { id: c.id.clone(), name: c.name.clone(), level };
                (c.id.clone(), card)
            })
            .collect();
        Self { cards, grace, session: Session::Locked, last_seen: None }
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn grace(&self) -> Duration {
        self.grace
    }

    /// Карта на считывателе, если её нет в списке пропусков.
    pub fn unknown_on_reader(&self) -> Option<&str> {
        self.last_seen.as_deref().filter(|id| !self.cards.contains_key(*id))
    }

    /// Текущий владелец сеанса (и во время отсчёта тоже).
    pub fn holder(&self) -> Option<&Card> {
        match &self.session {
            Session::Locked => None,
            Session::Active { card } | Session::Grace { card, .. } => Some(card),
        }
    }

    pub fn cards(&self) -> impl Iterator<Item = &Card> {
        self.cards.values()
    }

    /// Один шаг опроса: `seen` — номер карты на считывателе.
    pub fn observe(&mut self, seen: Option<&str>, now: Instant) -> Vec<AccessEvent> {
        let mut events = Vec::new();
        let seen = seen.map(crate::cards::normalize_card_id);

        if seen != self.last_seen
            && let Some(id) = &seen
            && !self.cards.contains_key(id)
        {
            events.push(AccessEvent::UnknownCard(id.clone()));
        }
        self.last_seen = seen.clone();
        let known = seen.as_ref().and_then(|id| self.cards.get(id)).cloned();

        let session = std::mem::replace(&mut self.session, Session::Locked);
        self.session = match (session, known) {
            (Session::Locked, None) => Session::Locked,
            (Session::Locked, Some(card)) => {
                events.push(AccessEvent::LoggedIn(card.clone()));
                Session::Active { card }
            }
            (Session::Active { card }, Some(on_reader)) => {
                if on_reader.id != card.id {
                    events.push(AccessEvent::Switched { from: card, to: on_reader.clone() });
                }
                Session::Active { card: on_reader }
            }
            (Session::Active { card }, None) => {
                events.push(AccessEvent::Removed(card.clone()));
                Session::Grace { card, deadline: now + self.grace }
            }
            (Session::Grace { card, .. }, Some(on_reader)) => {
                if on_reader.id == card.id {
                    events.push(AccessEvent::Returned(card));
                } else {
                    events.push(AccessEvent::Switched { from: card, to: on_reader.clone() });
                }
                Session::Active { card: on_reader }
            }
            (Session::Grace { card, deadline }, None) => {
                if now >= deadline {
                    events.push(AccessEvent::Expired(card));
                    Session::Locked
                } else {
                    Session::Grace { card, deadline }
                }
            }
        };
        events
    }

    /// Закрыть доступ, не дожидаясь конца отсчёта. Работает только во время
    /// отсчёта: если пропуск лежит на считывателе, сеанс тут же откроется снова.
    pub fn close_now(&mut self) -> Option<AccessEvent> {
        match std::mem::replace(&mut self.session, Session::Locked) {
            Session::Grace { card, .. } => Some(AccessEvent::ClosedByUser(card)),
            other => {
                self.session = other;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: &str = "0001234560";
    const OPERATE: &str = "0001234561";
    const ENGINEER: &str = "0001234562";

    fn access() -> Access {
        let cards = [(VIEW, 0), (OPERATE, 1), (ENGINEER, 2)].map(|(id, level)| CardConfig {
            id: id.into(),
            name: format!("L{level}"),
            level,
        });
        Access::new(&cards, Duration::from_secs(60))
    }

    fn level(a: &Access) -> Option<Level> {
        a.holder().map(|c| c.level)
    }

    #[test]
    fn known_card_opens_access() {
        let mut a = access();
        let t = Instant::now();
        assert_eq!(a.observe(None, t), vec![]);
        assert_eq!(level(&a), None);
        let ev = a.observe(Some(ENGINEER), t);
        assert!(matches!(&ev[..], [AccessEvent::LoggedIn(c)] if c.id == ENGINEER));
        assert_eq!(level(&a), Some(Level::Engineer));
        // Карта лежит — ничего не происходит.
        assert_eq!(a.observe(Some(ENGINEER), t + Duration::from_secs(1)), vec![]);
    }

    #[test]
    fn unknown_card_is_reported_once_and_keeps_lock() {
        let mut a = access();
        let t = Instant::now();
        let ev = a.observe(Some("0000000001"), t);
        assert_eq!(ev, vec![AccessEvent::UnknownCard("0000000001".into())]);
        assert_eq!(a.observe(Some("0000000001"), t), vec![]);
        assert_eq!(a.session(), &Session::Locked);
        assert_eq!(a.unknown_on_reader(), Some("0000000001"));
    }

    #[test]
    fn removal_starts_countdown_and_keeps_rights() {
        let mut a = access();
        let t = Instant::now();
        a.observe(Some(OPERATE), t);
        let ev = a.observe(None, t + Duration::from_secs(1));
        assert!(matches!(&ev[..], [AccessEvent::Removed(_)]));
        assert!(matches!(a.session(), Session::Grace { .. }));
        assert_eq!(level(&a), Some(Level::Operate));
        // За секунду до конца отсчёта доступ ещё открыт.
        a.observe(None, t + Duration::from_secs(60));
        assert_eq!(level(&a), Some(Level::Operate));
    }

    #[test]
    fn countdown_expires() {
        let mut a = access();
        let t = Instant::now();
        a.observe(Some(OPERATE), t);
        a.observe(None, t + Duration::from_secs(1));
        let ev = a.observe(None, t + Duration::from_secs(61));
        assert!(matches!(&ev[..], [AccessEvent::Expired(_)]));
        assert_eq!(a.session(), &Session::Locked);
    }

    #[test]
    fn returning_card_cancels_countdown() {
        let mut a = access();
        let t = Instant::now();
        a.observe(Some(VIEW), t);
        a.observe(None, t + Duration::from_secs(1));
        let ev = a.observe(Some(VIEW), t + Duration::from_secs(30));
        assert!(matches!(&ev[..], [AccessEvent::Returned(_)]));
        assert!(matches!(a.session(), Session::Active { .. }));
        // Новый отсчёт снова полный, а не остаток старого.
        a.observe(None, t + Duration::from_secs(31));
        a.observe(None, t + Duration::from_secs(90));
        assert!(matches!(a.session(), Session::Grace { .. }));
    }

    #[test]
    fn other_card_replaces_session() {
        let mut a = access();
        let t = Instant::now();
        a.observe(Some(VIEW), t);
        let ev = a.observe(Some(ENGINEER), t);
        assert!(matches!(&ev[..], [AccessEvent::Switched { from, to }]
            if from.id == VIEW && to.id == ENGINEER));
        assert_eq!(level(&a), Some(Level::Engineer));

        // И во время отсчёта тоже.
        a.observe(None, t + Duration::from_secs(1));
        a.observe(Some(OPERATE), t + Duration::from_secs(2));
        assert_eq!(level(&a), Some(Level::Operate));
    }

    #[test]
    fn unknown_card_instead_of_known_starts_countdown() {
        let mut a = access();
        let t = Instant::now();
        a.observe(Some(ENGINEER), t);
        let ev = a.observe(Some("DEADBEEF"), t + Duration::from_secs(1));
        assert!(ev.contains(&AccessEvent::UnknownCard("DEADBEEF".into())));
        assert!(matches!(a.session(), Session::Grace { .. }));
    }

    #[test]
    fn close_now_only_during_countdown() {
        let mut a = access();
        let t = Instant::now();
        a.observe(Some(ENGINEER), t);
        assert_eq!(a.close_now(), None);
        assert!(matches!(a.session(), Session::Active { .. }));
        a.observe(None, t);
        assert!(matches!(a.close_now(), Some(AccessEvent::ClosedByUser(_))));
        assert_eq!(a.session(), &Session::Locked);
    }

    #[test]
    fn card_id_is_normalized() {
        let mut a = access();
        a.observe(Some(" 0001234562\r"), Instant::now());
        assert_eq!(level(&a), Some(Level::Engineer));
    }
}
