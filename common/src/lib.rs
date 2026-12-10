//! Общее для программ, которые пускают человека по пропуску:
//! пульта клапанов (`rfid-valve-panel`) и пускача Monitor (`rfid-monitor`).
//!
//! - [`cards`] — пропуска из настроек;
//! - [`access`] — автомат доступа: вход, отсчёт после снятия пропуска, смена;
//! - [`journal`] — журнал «кто что делал» в файле JSONL и выгрузка в CSV;
//! - [`service`] — связь с сервисом считывателя `rfid-service` по WebSocket;
//! - [`console`] — окно событий в консоли.

pub mod access;
pub mod cards;
pub mod console;
pub mod journal;
pub mod service;
