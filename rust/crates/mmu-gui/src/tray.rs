//! Значок в области уведомлений Windows (`ui/tray.py`): меню, подсказка с числом обновлений, всплывающие уведомления.
//!
//! Свой, а не `SystemTrayIcon` из Slint: тому не хватает уведомлений (`NIF_INFO`) и щелчка по ним.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use mmu_core::tr;

/// Что сделал пользователь со значком.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    /// Щелчок: открыть окно или, если оно уже впереди, убрать
    Toggle,
    /// Двойной щелчок или «Открыть» в меню
    Open,
    Check,
    Quit,
    /// Щелчок по уведомлению
    MessageClicked,
}

type Handler = Box<dyn Fn(TrayEvent)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
    static CHECKING: Cell<bool> = const { Cell::new(false) };
    static SKIP_UP: Cell<bool> = const { Cell::new(false) };
}

/// Событие — после выхода из оконной процедуры, чтобы не держать её во время работы программы.
fn emit(event: TrayEvent) {
    slint::Timer::single_shot(Duration::ZERO, move || {
        HANDLER.with(|h| {
            if let Some(handler) = h.borrow().as_ref() {
                handler(event);
            }
        });
    });
}

#[cfg(windows)]
pub use imp::{main_window_in_front, Tray};

#[cfg(not(windows))]
pub struct Tray;

#[cfg(not(windows))]
impl Tray {
    pub fn new(_handler: impl Fn(TrayEvent) + 'static) -> Option<Tray> {
        None
    }
    pub fn set_visible(&self, _visible: bool) {}
    pub fn set_status(&self, _text: &str) {}
    pub fn set_checking(&self, _checking: bool) {}
    pub fn notify(&self, _title: &str, _text: &str) {}
}

#[cfg(not(windows))]
pub fn main_window_in_front() -> bool {
    true
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows::core::{w, BOOL, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_STATE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NIS_HIDDEN, NOTIFYICONDATAW, NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_MESSAGE, NOTIFY_ICON_STATE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
        DestroyWindow, EnumWindows, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        PostMessageW, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu, HICON, ICONINFO, MF_GRAYED,
        MF_SEPARATOR, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE,
        WM_APP, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_USER, WNDCLASSW,
    };

    const WM_TRAYICON: u32 = WM_APP + 7;
    const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;
    const TRAY_UID: u32 = 1;
    const CLASS_NAME: PCWSTR = w!("ModUpdaterTrayWindow");
    const CMD_OPEN: usize = 1;
    const CMD_CHECK: usize = 2;
    const CMD_QUIT: usize = 3;

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    struct State {
        hwnd: HWND,
        icon: HICON,
        tip: String,
        visible: bool,
    }

    pub struct Tray {
        hwnd: HWND,
    }

    fn wide<const N: usize>(text: &str) -> [u16; N] {
        let mut out = [0u16; N];
        for (slot, unit) in out.iter_mut().take(N - 1).zip(text.encode_utf16()) {
            *slot = unit;
        }
        out
    }

    fn taskbar_created() -> u32 {
        static ID: AtomicU32 = AtomicU32::new(0);
        let id = ID.load(Ordering::Relaxed);
        if id != 0 {
            return id;
        }
        let id = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        ID.store(id, Ordering::Relaxed);
        id
    }

    /// Сообщить оболочке всё состояние значка (после перезапуска Проводника — тоже).
    fn send(message: NOTIFY_ICON_MESSAGE, extra: Option<(&str, &str)>) -> bool {
        STATE.with(|s| {
            let state = s.borrow();
            let Some(state) = state.as_ref() else { return false };
            let mut flags: NOTIFY_ICON_DATA_FLAGS = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_STATE;
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: state.hwnd,
                uID: TRAY_UID,
                uCallbackMessage: WM_TRAYICON,
                hIcon: state.icon,
                szTip: wide(&state.tip),
                dwState: if state.visible { NOTIFY_ICON_STATE(0) } else { NIS_HIDDEN },
                dwStateMask: NIS_HIDDEN,
                ..Default::default()
            };
            if let Some((title, text)) = extra {
                flags |= NIF_INFO;
                data.szInfoTitle = wide(title);
                data.szInfo = wide(text);
                data.dwInfoFlags = NIIF_INFO;
            }
            data.uFlags = flags;
            unsafe { Shell_NotifyIconW(message, &data) }.as_bool()
        })
    }

    fn update(change: impl FnOnce(&mut State)) {
        STATE.with(|s| {
            if let Some(state) = s.borrow_mut().as_mut() {
                change(state);
            }
        });
        send(NIM_MODIFY, None);
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_TRAYICON && wparam.0 == TRAY_UID as usize {
            match (lparam.0 as u32) & 0xFFFF {
                WM_LBUTTONUP if SKIP_UP.with(|s| s.replace(false)) => {}
                WM_LBUTTONUP => emit(TrayEvent::Toggle),
                WM_LBUTTONDBLCLK => {
                    SKIP_UP.with(|s| s.set(true)); // Второе отпускание кнопки после двойного щелчка — не «убрать»
                    emit(TrayEvent::Open);
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                NIN_BALLOONUSERCLICK => emit(TrayEvent::MessageClicked),
                _ => {}
            }
            return LRESULT(0);
        }
        if msg == taskbar_created() && msg != 0 {
            if !send(NIM_ADD, None) {
                send(NIM_MODIFY, None);
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn show_menu(hwnd: HWND) {
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else { return };
        let open = to_wide(tr!("Открыть Mod Updater"));
        let checking = CHECKING.with(|c| c.get());
        let check = to_wide(if checking { tr!("Проверяем обновления…") } else { tr!("Проверить обновления модов сейчас") });
        let quit = to_wide(tr!("Выход"));
        unsafe {
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, PCWSTR(open.as_ptr()));
            let _ = AppendMenuW(menu, if checking { MF_STRING | MF_GRAYED } else { MF_STRING }, CMD_CHECK, PCWSTR(check.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, PCWSTR(quit.as_ptr()));
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            // Без этого меню не закрывается щелчком мимо (Q135788)
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            match cmd.0 as usize {
                CMD_OPEN => emit(TrayEvent::Open),
                CMD_CHECK => emit(TrayEvent::Check),
                CMD_QUIT => emit(TrayEvent::Quit),
                _ => {}
            }
        }
    }

    fn to_wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// Значок программы (ui/icons/app.png) — HICON из 32-битной картинки.
    fn app_icon() -> Option<HICON> {
        let image = image::load_from_memory(include_bytes!("../ui/icons/app.png")).ok()?;
        let image = image.resize_exact(32, 32, image::imageops::FilterType::Triangle).to_rgba8();
        let (width, height) = (image.width() as i32, image.height() as i32);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let hdc = GetDC(None);
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let color = CreateDIBSection(Some(hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0);
            ReleaseDC(None, hdc);
            let color = color.ok()?;
            if bits.is_null() {
                let _ = DeleteObject(color.into());
                return None;
            }
            let dest = std::slice::from_raw_parts_mut(bits as *mut u8, (width * height * 4) as usize);
            for (d, s) in dest.as_chunks_mut::<4>().0.iter_mut().zip(image.as_raw().as_chunks::<4>().0) {
                *d = [s[2], s[1], s[0], s[3]];
            }
            let mask = CreateBitmap(width, height, 1, 1, None);
            let icon = CreateIconIndirect(&ICONINFO { fIcon: BOOL(1), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color });
            let _ = DeleteObject(color.into());
            let _ = DeleteObject(mask.into());
            icon.ok()
        }
    }

    impl Tray {
        /// Значок создаётся скрытым. None — трея нет (или не вышло создать окно для сообщений).
        pub fn new(handler: impl Fn(TrayEvent) + 'static) -> Option<Tray> {
            let icon = app_icon()?;
            let hinstance = unsafe { GetModuleHandleW(None) }.ok()?;
            let class = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: hinstance.into(), lpszClassName: CLASS_NAME, ..Default::default() };
            unsafe { RegisterClassW(&class) };
            // Обычное (не message-only) невидимое окно: только такие получают TaskbarCreated
            let hwnd = unsafe {
                CreateWindowExW(WINDOW_EX_STYLE(0), CLASS_NAME, PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(hinstance.into()), None)
            }
            .ok()?;
            taskbar_created();
            HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(handler)));
            STATE.with(|s| *s.borrow_mut() = Some(State { hwnd, icon, tip: "Minecraft Mod Updater".into(), visible: false }));
            send(NIM_ADD, None);
            Some(Tray { hwnd })
        }

        pub fn set_visible(&self, visible: bool) {
            update(|s| s.visible = visible);
        }

        /// Подсказка значка: «Minecraft Mod Updater» и строка состояния.
        pub fn set_status(&self, text: &str) {
            let tip = if text.is_empty() { "Minecraft Mod Updater".to_string() } else { format!("Minecraft Mod Updater\n{text}") };
            update(|s| s.tip = tip);
        }

        pub fn set_checking(&self, checking: bool) {
            CHECKING.with(|c| c.set(checking));
        }

        /// Всплывающее уведомление Windows (значок показывается, если был скрыт).
        pub fn notify(&self, title: &str, text: &str) {
            update(|s| s.visible = true);
            send(NIM_MODIFY, Some((title, text)));
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            send(NIM_DELETE, None);
            STATE.with(|s| {
                if let Some(state) = s.borrow_mut().take() {
                    unsafe {
                        let _ = DestroyIcon(state.icon);
                    }
                }
            });
            HANDLER.with(|h| h.borrow_mut().take());
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    /// Главное окно программы сейчас впереди (активно) и не свёрнуто.
    pub fn main_window_in_front() -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_invalid() {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            let tray = STATE.with(|s| s.borrow().as_ref().map(|s| s.hwnd));
            pid == std::process::id() && Some(fg) != tray && IsWindowVisible(fg).as_bool() && !IsIconic(fg).as_bool()
        }
    }

    /// Вывести окно программы вперёд (после щелчка по значку Windows это разрешает).
    pub fn raise_main_window() {
        unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            let tray = STATE.with(|s| s.borrow().as_ref().map(|s| s.hwnd));
            if pid == std::process::id() && Some(hwnd) != tray && unsafe { IsWindowVisible(hwnd) }.as_bool() {
                unsafe { *(found.0 as *mut Option<HWND>) = Some(hwnd) };
                return BOOL(0);
            }
            BOOL(1)
        }
        let mut found: Option<HWND> = None;
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut Option<HWND> as isize));
            if let Some(hwnd) = found {
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

#[cfg(windows)]
pub use imp::raise_main_window;

#[cfg(not(windows))]
pub fn raise_main_window() {}
