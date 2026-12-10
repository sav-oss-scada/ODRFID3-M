//! Окно событий: консоль, в которую сервис пишет, что происходит.
//!
//! Строка выглядит так: `12:03:01  клиент подключился: 127.0.0.1:51234`.
//! Предупреждения и ошибки помечены словом в начале.

use std::fmt;

use tracing::{Event, Level, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

pub fn init(title: &str) {
    set_title(title);
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_ansi(false)
        .event_format(EventLine)
        .init();
}

struct EventLine;

impl<S, N> FormatEvent<S, N> for EventLine
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(&self, ctx: &FmtContext<'_, S, N>, mut w: Writer<'_>, event: &Event<'_>) -> fmt::Result {
        let mark = match *event.metadata().level() {
            Level::ERROR => "ОШИБКА: ",
            Level::WARN => "внимание: ",
            _ => "",
        };
        write!(w, "{}  {mark}", chrono::Local::now().format("%H:%M:%S"))?;
        ctx.field_format().format_fields(w.by_ref(), event)?;
        writeln!(w)
    }
}

#[cfg(windows)]
fn set_title(title: &str) {
    let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    // SAFETY: строка заканчивается нулём и живёт до конца вызова.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleTitleW(wide.as_ptr());
    }
}

#[cfg(not(windows))]
fn set_title(title: &str) {
    use std::io::{IsTerminal, Write};
    // В терминалах Linux заголовок окна задаётся escape-последовательностью.
    let mut out = std::io::stdout();
    if out.is_terminal() {
        let _ = write!(out, "\x1b]0;{title}\x07");
        let _ = out.flush();
    }
}

/// Windows закрывает окно сразу после выхода программы, и текст ошибки
/// пропадает, если сервис запустили двойным щелчком. Поэтому ждём Enter.
pub fn wait_before_close() {
    if cfg!(windows) {
        println!("Нажмите Enter, чтобы закрыть окно.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}
