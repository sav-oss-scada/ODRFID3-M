//! Пароли для входа без пропуска (окно входа и окно подтверждения).
//!
//! В `monitor.toml` хранится не пароль, а строка
//! `pbkdf2-sha256$<повторов>$<соль hex>$<хеш hex>`: PBKDF2 на HMAC-SHA256.
//! Сделать её: `rfid-monitor --password` (password.bat).

use hmac::{Hmac, Mac};
use sha2::Sha256;

const SCHEME: &str = "pbkdf2-sha256";
/// Около 0,05 с на проверку: не заметно человеку, долго для перебора.
const ROUNDS: u32 = 100_000;

/// Строка для `monitor.toml`.
pub fn hash(password: &str) -> anyhow::Result<String> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| anyhow::anyhow!("не удалось получить случайную соль: {e}"))?;
    Ok(hash_with(password, &salt, ROUNDS))
}

/// Быстрая строка для тестов других модулей: 10 повторов вместо 100 000.
#[cfg(test)]
pub(crate) fn hash_for_tests(password: &str) -> String {
    hash_with(password, b"salt-for-tests!!", 10)
}

fn hash_with(password: &str, salt: &[u8], rounds: u32) -> String {
    let key = pbkdf2(password.as_bytes(), salt, rounds);
    format!("{SCHEME}${rounds}${}${}", hex(salt), hex(&key))
}

/// Похожа ли строка на результат [`hash`] — для проверки настроек.
pub fn is_valid(stored: &str) -> bool {
    parse(stored).is_some()
}

/// Подходит ли пароль к строке из настроек.
pub fn verify(stored: &str, password: &str) -> bool {
    let Some((rounds, salt, key)) = parse(stored) else {
        return false;
    };
    let got = pbkdf2(password.as_bytes(), &salt, rounds);
    // Сравнение без раннего выхода.
    key.len() == got.len() && key.iter().zip(got).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

fn parse(stored: &str) -> Option<(u32, Vec<u8>, Vec<u8>)> {
    let mut parts = stored.trim().split('$');
    if parts.next()? != SCHEME {
        return None;
    }
    let rounds: u32 = parts.next()?.parse().ok().filter(|r| *r > 0)?;
    let salt = unhex(parts.next()?)?;
    let key = unhex(parts.next()?)?;
    (parts.next().is_none() && !salt.is_empty() && key.len() == 32).then_some((rounds, salt, key))
}

/// PBKDF2-HMAC-SHA256, один блок: ключ длиной в SHA-256.
fn pbkdf2(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let prf = Hmac::<Sha256>::new_from_slice(password).expect("HMAC принимает ключ любой длины");
    let mut mac = prf.clone();
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u: [u8; 32] = mac.finalize().into_bytes().into();
    let mut out = u;
    for _ in 1..rounds {
        let mut mac = prf.clone();
        mac.update(&u);
        u = mac.finalize().into_bytes().into();
        out.iter_mut().zip(u).for_each(|(o, x)| *o ^= x);
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        // RFC 7914, раздел 11, и общеизвестные значения для «password»/«salt».
        assert_eq!(
            hex(&pbkdf2(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            hex(&pbkdf2(b"password", b"salt", 2)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        assert_eq!(
            hex(&pbkdf2(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
    }

    #[test]
    fn hash_and_verify() {
        let stored = hash_with("Секрет 1", b"0123456789abcdef", 10);
        assert!(stored.starts_with("pbkdf2-sha256$10$"));
        assert!(is_valid(&stored));
        assert!(verify(&stored, "Секрет 1"));
        assert!(!verify(&stored, "секрет 1"));
        assert!(!verify(&stored, ""));
        for bad in ["", "1234", "pbkdf2-sha256$10$zz$00", "pbkdf2-sha256$0$00$00", "md5$1$00$00"] {
            assert!(!is_valid(bad), "{bad}");
            assert!(!verify(bad, "1234"));
        }
        // Соль случайная: один пароль — разные строки.
        let (a, b) = (hash("1").unwrap(), hash("1").unwrap());
        assert_ne!(a, b);
        assert!(verify(&a, "1") && verify(&b, "1"));
    }
}
