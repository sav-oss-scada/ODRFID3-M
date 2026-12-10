//! Пропуска из настроек: номер, владелец, уровень.

use std::collections::HashSet;

use anyhow::bail;
use serde::Deserialize;

use crate::access::Level;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardConfig {
    pub id: String,
    pub name: String,
    pub level: u8,
}

/// Номер пропуска в едином виде: без пробелов, заглавными буквами.
pub fn normalize_card_id(raw: &str) -> String {
    raw.trim().to_uppercase()
}

/// Привести номера к единому виду и проверить: владелец указан, уровень 0–2,
/// номер не повторяется.
pub fn validate(cards: &mut [CardConfig]) -> anyhow::Result<()> {
    let mut seen = HashSet::new();
    for card in cards {
        card.id = normalize_card_id(&card.id);
        card.name = card.name.trim().to_string();
        if card.name.is_empty() {
            bail!("пропуск {}: не указан владелец (name)", card.id);
        }
        if card.id.is_empty() {
            bail!("пустой номер пропуска у «{}»", card.name);
        }
        if Level::from_u8(card.level).is_none() {
            bail!("пропуск {}: level должен быть 0, 1 или 2", card.id);
        }
        if !seen.insert(card.id.clone()) {
            bail!("пропуск {} указан дважды", card.id);
        }
    }
    Ok(())
}
