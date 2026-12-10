//! Окно на чистом Win32: поверх всех окон, крупная строка состояния,
//! отсчёт и кнопка «Отмена». Если хоть у кого-то в настройках задан пароль,
//! под строкой состояния — поля «Логин», «Пароль» и кнопка «Войти».
//! Раз в 100 мс окно спрашивает [`Session`].
//!
//! Окно появляется не сразу: если нужный пропуск уже лежит на считывателе
//! и всё решилось за [`SHOW_AFTER`], его не видно вовсе — действие
//! просто выполняется (или вход проходит). Иначе окно показывается.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use rfid_monitor::confirm::Tone;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, COLOR_BTNFACE, CreateFontW, DEFAULT_CHARSET, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, FW_BOLD, FW_NORMAL, FillRect, GetSysColorBrush, HFONT,
    InvalidateRect, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL,
    ES_PASSWORD, GetClientRect, GetDlgItem, GetMessageW, GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW,
    IDC_ARROW, IDCANCEL, IDOK, IsDialogMessageW, LoadCursorW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MSG,
    MessageBoxW, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOWNORMAL, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_STYLE, WM_CLOSE, WM_COMMAND,
    WM_DESTROY, WM_PAINT, WM_SETFONT, WM_TIMER, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_CLIENTEDGE, WS_EX_TOPMOST, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use crate::{Mode, Outcome, Session};

const WIDTH: i32 = 580;
const HEIGHT: i32 = 300;
/// Строка с полями логина и пароля.
const ROW: i32 = 56;
/// После «Подтверждено» окно ещё видно, чтобы человек понял, что прошло.
const SHOW_RESULT: Duration = Duration::from_millis(700);
/// Сколько ждать решения, прежде чем показать окно.
const SHOW_AFTER: Duration = Duration::from_millis(400);

const ID_LOGIN: i32 = 101;
const ID_PASSWORD: i32 = 102;

struct Fonts {
    title: HFONT,
    small: HFONT,
    status: HFONT,
}

struct App {
    session: Session,
    outcome: Option<Outcome>,
    close_at: Option<Instant>,
    /// Окно уже показано.
    shown: bool,
    started: Instant,
    fonts: Fonts,
    /// Что нарисовано: перерисовываем, только когда текст изменился.
    drawn: String,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

fn font(height: i32, weight: i32) -> HFONT {
    let face = wide("Segoe UI");
    unsafe { CreateFontW(-height, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, 0, 0, face.as_ptr()) }
}

pub fn error_box(text: &str) {
    let text = wide(&format!("{text}\n\nДействие в Monitor не выполнится."));
    let title = wide("Подтверждение пропуском");
    unsafe {
        MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR | MB_TOPMOST | MB_SETFOREGROUND);
    }
}

/// Дочернее окно: кнопка (`BUTTON`) или поле ввода (`EDIT`, в рамке).
unsafe fn child(
    parent: HWND,
    class: &str,
    text: &str,
    style: WINDOW_STYLE,
    id: i32,
    r: (i32, i32, i32, i32),
    font: HFONT,
) -> HWND {
    let (x, y, w, h) = r;
    let (ex, style) = if class == "EDIT" { (WS_EX_CLIENTEDGE, style | WS_BORDER) } else { (0, style) };
    unsafe {
        let hwnd = CreateWindowExW(
            ex,
            wide(class).as_ptr(),
            wide(text).as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | style,
            x,
            y,
            w,
            h,
            parent,
            id as usize as _,
            GetModuleHandleW(null()),
            null(),
        );
        SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
        hwnd
    }
}

pub fn run(session: Session) -> Outcome {
    let fonts =
        Fonts { title: font(22, FW_BOLD as i32), small: font(15, FW_NORMAL as i32), status: font(24, FW_BOLD as i32) };
    let small_font = fonts.small;
    let passwords = session.passwords();
    let prefill = session.prefill();
    let (title, cancel) = match session.mode() {
        Mode::Confirm => ("Подтверждение пропуском", "Отмена"),
        Mode::SignIn => ("Вход в Monitor", "Закрыть"),
    };
    APP.with(|app| {
        *app.borrow_mut() = Some(App {
            session,
            outcome: None,
            close_at: None,
            shown: false,
            started: Instant::now(),
            fonts,
            drawn: String::new(),
        })
    });

    unsafe {
        let instance = GetModuleHandleW(null());
        let class = wide("RfidConfirmWindow");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let title = wide(title);
        let height = HEIGHT + if passwords { ROW } else { 0 };
        let x = (GetSystemMetrics(SM_CXSCREEN) - WIDTH) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - height) / 3;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST,
            class.as_ptr(),
            title.as_ptr(),
            // Без WS_VISIBLE: покажем, когда понадобится (on_timer).
            WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            x,
            y,
            WIDTH,
            height,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            // Окна нет — подтверждать нечем.
            return finish_cancelled();
        }
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let (right, bottom) = (rc.right, rc.bottom);
        // Без паролей «Отмена» — единственная кнопка, на ней и фокус: случайный
        // Enter отменяет, а не подтверждает.
        let cancel_style = if passwords { BS_PUSHBUTTON } else { BS_DEFPUSHBUTTON };
        if passwords {
            // Строка над нижней: «Логин [   ] Пароль [   ] [Войти]».
            let y = bottom - 52 - ROW + 10;
            child(hwnd, "EDIT", &prefill, ES_AUTOHSCROLL as u32, ID_LOGIN, (82, y, 150, 30), small_font);
            let pw_width = right - 160 - 316;
            let pw_style = (ES_AUTOHSCROLL | ES_PASSWORD) as u32;
            child(hwnd, "EDIT", "", pw_style, ID_PASSWORD, (316, y, pw_width, 30), small_font);
            child(hwnd, "BUTTON", "Войти", BS_DEFPUSHBUTTON as u32, IDOK, (right - 140, y - 2, 120, 34), small_font);
        }
        child(hwnd, "BUTTON", cancel, cancel_style as u32, IDCANCEL, (right - 140, bottom - 52, 120, 36), small_font);
        SetTimer(hwnd, 1, 100, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            // Esc — WM_COMMAND с IDCANCEL; Enter в поле — с IDOK («Войти»),
            // на кнопке — с её номером; Tab — между полями и кнопками.
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    APP.with(|app| {
        let app = app.borrow_mut().take().expect("окно подтверждения");
        unsafe {
            DeleteObject(app.fonts.title as _);
            DeleteObject(app.fonts.small as _);
            DeleteObject(app.fonts.status as _);
        }
        let mut session = app.session;
        app.outcome.unwrap_or_else(|| session.cancel())
    })
}

fn finish_cancelled() -> Outcome {
    APP.with(|app| app.borrow_mut().take().map_or(Outcome::Cancelled, |mut a| a.session.cancel()))
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            on_timer(hwnd);
            0
        }
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_COMMAND if (wparam & 0xFFFF) as i32 == IDCANCEL => {
            unsafe { close(hwnd) };
            0
        }
        WM_COMMAND if (wparam & 0xFFFF) as i32 == IDOK => {
            unsafe { submit(hwnd) };
            0
        }
        WM_CLOSE => {
            unsafe { close(hwnd) };
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Отмена: решение «нет», если его ещё не было.
///
/// Общие данные окна берём ненадолго и отпускаем до вызовов Windows: внутри
/// них Windows может снова позвать окно (так делает Wine), и второй захват
/// уронил бы программу уже после того, как пропуск подтвердили.
unsafe fn close(hwnd: HWND) {
    APP.with(|app| {
        if let Ok(mut app) = app.try_borrow_mut()
            && let Some(app) = app.as_mut()
            && app.outcome.is_none()
        {
            app.outcome = Some(app.session.cancel());
        }
    });
    unsafe { DestroyWindow(hwnd) };
}

fn text_of(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&buf[..got.min(len)])
    }
}

/// «Войти» или Enter в поле: проверить логин и пароль.
unsafe fn submit(hwnd: HWND) {
    let (login_edit, password_edit) = unsafe { (GetDlgItem(hwnd, ID_LOGIN), GetDlgItem(hwnd, ID_PASSWORD)) };
    if login_edit.is_null() || password_edit.is_null() {
        // Полей нет (паролей в настройках нет): Enter на «Отмене» сюда не попадает.
        return;
    }
    let (login, password) = (text_of(login_edit), text_of(password_edit));
    let done = APP.with(|app| {
        let mut app = app.try_borrow_mut().ok()?;
        let app = app.as_mut()?;
        if app.outcome.is_some() {
            return None;
        }
        let outcome = app.session.submit(&login, &password);
        let done = outcome.is_some();
        if let Some(outcome) = outcome {
            app.close_at = Some(Instant::now() + SHOW_RESULT);
            app.outcome = Some(outcome);
        }
        Some(done)
    });
    unsafe {
        if done == Some(false) {
            // Не подошёл: пароль стереть, курсор туда же.
            SetWindowTextW(password_edit, wide("").as_ptr());
            SetFocus(if login.trim().is_empty() { login_edit } else { password_edit });
        }
        InvalidateRect(hwnd, null(), 0);
    }
}

fn on_timer(hwnd: HWND) {
    // Занято (вызов изнутри другого обработчика) — пропускаем такт.
    let Some((redraw, show, destroy, focus)) = APP.with(|app| {
        let mut app = app.try_borrow_mut().ok()?;
        let app = app.as_mut()?;
        let now = Instant::now();
        if app.outcome.is_none()
            && let Some(outcome) = app.session.tick()
        {
            let delay = match outcome {
                // Окна не было видно — и показывать нечего.
                Outcome::Confirmed(_) if !app.shown => Duration::ZERO,
                Outcome::Confirmed(_) => SHOW_RESULT,
                _ => SHOW_RESULT * 2,
            };
            app.close_at = Some(now + delay);
            app.outcome = Some(outcome);
        }
        let destroy = app.close_at.is_some_and(|t| now >= t);
        let show = !app.shown && !destroy && (app.outcome.is_some() || now >= app.started + SHOW_AFTER);
        app.shown |= show;
        let v = app.session.view();
        let text = format!("{}|{}|{}", v.status.text, v.footer, v.subtitle);
        let redraw = text != app.drawn;
        app.drawn = text;
        // Куда поставить курсор: в пароль, если логин уже вписан.
        let focus = if !app.session.passwords() {
            IDCANCEL
        } else if app.session.prefill().is_empty() {
            ID_LOGIN
        } else {
            ID_PASSWORD
        };
        Some((redraw, show, destroy, focus))
    }) else {
        return;
    };
    unsafe {
        if destroy {
            DestroyWindow(hwnd);
            return;
        }
        if show {
            // Первый ShowWindow берёт режим из STARTUPINFO (третий параметр
            // run в скрипте); второй показывает окно в любом случае.
            ShowWindow(hwnd, SW_SHOWNORMAL);
            ShowWindow(hwnd, SW_SHOWNORMAL);
            SetForegroundWindow(hwnd);
            SetFocus(GetDlgItem(hwnd, focus));
        }
        if redraw || show {
            InvalidateRect(hwnd, null(), 0);
        }
    }
}

fn paint(hwnd: HWND) {
    // Снимок того, что рисовать; рисуем уже без захвата общих данных.
    let snapshot = APP.with(|app| {
        let app = app.try_borrow().ok()?;
        let app = app.as_ref()?;
        let fonts = (app.fonts.title, app.fonts.small, app.fonts.status);
        Some((app.session.view(), fonts, app.session.passwords()))
    });
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        if let Some((v, (title_font, small_font, status_font), passwords)) = snapshot {
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            // Фон целиком; кнопки и поля не задевает: у окна WS_CLIPCHILDREN.
            FillRect(hdc, &rc, GetSysColorBrush(COLOR_BTNFACE));
            SetBkMode(hdc, TRANSPARENT as i32);
            let text = |font: HFONT, color: u32, mut r: RECT, format: u32, text: &str| {
                let mut t: Vec<u16> = text.encode_utf16().collect();
                SelectObject(hdc, font as _);
                SetTextColor(hdc, color);
                DrawTextW(hdc, t.as_mut_ptr(), t.len() as i32, &mut r, format | DT_NOPREFIX);
            };
            let line = |font: HFONT, color: u32, top: i32, bottom: i32, s: &str| {
                text(font, color, RECT { left: 20, top, right: rc.right - 20, bottom }, DT_CENTER | DT_WORDBREAK, s)
            };
            let grey = rgb(0x55, 0x55, 0x55);
            let row = if passwords { ROW } else { 0 };
            line(title_font, rgb(0x20, 0x20, 0x20), 14, 46, &v.title);
            // Подзаголовок может занять две строки.
            line(small_font, grey, 48, 90, &v.subtitle);
            let color = match v.status.tone {
                Tone::Wait => rgb(0x1F, 0x4E, 0x8C),
                Tone::Bad => rgb(0xB0, 0x2A, 0x1E),
                Tone::Good => rgb(0x1E, 0x7A, 0x3C),
            };
            line(status_font, color, 96, rc.bottom - 60 - row, &v.status.text);
            if passwords {
                let y = rc.bottom - 52 - ROW + 10;
                let label = |left: i32, right: i32, s: &str| {
                    let r = RECT { left, top: y, right, bottom: y + 30 };
                    text(small_font, grey, r, DT_LEFT | DT_SINGLELINE | DT_VCENTER, s)
                };
                label(20, 80, "Логин");
                label(246, 314, "Пароль");
            }
            // Внизу слева, рядом с кнопкой «Отмена».
            let footer = RECT { left: 20, top: rc.bottom - 52, right: rc.right - 160, bottom: rc.bottom - 8 };
            text(small_font, grey, footer, DT_LEFT | DT_WORDBREAK, &v.footer);
        }
        EndPaint(hwnd, &ps);
    }
}
