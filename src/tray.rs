//! Tray icon (Windows): closing hides the window in the tray, one click on the icon shows or
//! hides it again, and its menu opens or ends the app. Launching a second copy brings the open
//! window forward instead.

use eframe::egui;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_HIDE,
    SW_RESTORE, SW_SHOW, SW_SHOWMINNOACTIVE, SetForegroundWindow, ShowWindow,
};

const TITLE: &str = "AgentUsage";

static HWND_: AtomicIsize = AtomicIsize::new(0);
/// Set once the user opens the window, so the sign-in watcher never hides it again.
static OPENED: AtomicBool = AtomicBool::new(false);
static CTX: OnceLock<egui::Context> = OnceLock::new();

// Keeps the icon alive; taken (and so removed from the tray) just before the app ends.
thread_local! {
    static ICON: std::cell::RefCell<Option<TrayIcon>> = const { std::cell::RefCell::new(None) };
}

/// The tray menu's items, relabelled when the app's language changes.
pub struct TrayMenu {
    open: MenuItem,
    end: MenuItem,
}

impl TrayMenu {
    pub fn relabel(&self, lang: crate::i18n::Lang) {
        self.open.set_text(lang.t("Abrir", "Open"));
        self.end.set_text(lang.t("Sair", "Exit"));
    }
}

/// Create the tray icon for the window behind `cc`. Runs on the main thread.
pub fn install(cc: &eframe::CreationContext<'_>, lang: crate::i18n::Lang) -> Option<TrayMenu> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(h) = cc.window_handle().ok()?.as_raw() else {
        return None;
    };
    HWND_.store(h.hwnd.get(), Ordering::Relaxed);
    let _ = CTX.set(cc.egui_ctx.clone());

    let items = TrayMenu {
        open: MenuItem::new("", true, None),
        end: MenuItem::new("", true, None),
    };
    items.relabel(lang);
    let menu = Menu::new();
    menu.append(&items.open).ok()?;
    menu.append(&items.end).ok()?;
    let rgba = image::load_from_memory(crate::icons::APP_ICON)
        .ok()?
        .resize(32, 32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let icon = tray_icon::Icon::from_rgba(rgba.into_raw(), 32, 32).ok()?;
    let tray = TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip(TITLE)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .ok()?;
    ICON.with(|i| *i.borrow_mut() = Some(tray));

    TrayIconEvent::set_event_handler(Some(|e: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = e
        {
            toggle();
        }
    }));
    let (open_id, end_id) = (items.open.id().clone(), items.end.id().clone());
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        if e.id == open_id
            && let Some(h) = hwnd()
        {
            show(h);
        } else if e.id == end_id {
            quit();
        }
    }));
    Some(items)
}

fn hwnd() -> Option<HWND> {
    let h = HWND_.load(Ordering::Relaxed);
    (h != 0).then_some(h as HWND)
}

/// Hide the window in the tray.
pub fn hide() {
    if let Some(h) = hwnd() {
        unsafe { ShowWindow(h, SW_HIDE) };
    }
}

/// Whether the main window is currently shown on screen (not hidden in the tray or minimized).
pub fn is_visible() -> bool {
    let Some(h) = hwnd() else { return true };
    unsafe { IsWindowVisible(h) != 0 && IsIconic(h) == 0 }
}

/// Keep a start at sign-in in the tray. eframe shows the window after its first frame whatever
/// the viewport says, so the window is minimised first (nothing appears on screen) and hidden as
/// soon as eframe has shown it.
pub fn start_hidden() {
    let Some(h) = hwnd() else { return };
    unsafe { ShowWindow(h, SW_SHOWMINNOACTIVE) };
    let h = h as isize;
    std::thread::spawn(move || {
        for _ in 0..500 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            if OPENED.load(Ordering::Relaxed) {
                return;
            }
            if unsafe { IsWindowVisible(h as HWND) } != 0 {
                unsafe { ShowWindow(h as HWND, SW_HIDE) };
                return;
            }
        }
    });
}

fn show(h: HWND) {
    OPENED.store(true, Ordering::Relaxed);
    unsafe {
        ShowWindow(h, SW_SHOW);
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        SetForegroundWindow(h);
    }
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

fn toggle() {
    let Some(h) = hwnd() else { return };
    let shown = unsafe { IsWindowVisible(h) != 0 && IsIconic(h) == 0 };
    if shown {
        hide();
    } else {
        show(h)
    }
}

/// End the app: remove the tray icon first, so no ghost icon stays behind.
pub fn quit() -> ! {
    ICON.with(|i| i.borrow_mut().take());
    std::process::exit(0)
}

/// If another copy of the app already has its window, bring it forward (unless `quiet`) and
/// return true.
pub fn focus_running(quiet: bool) -> bool {
    unsafe extern "system" fn each(h: HWND, found: LPARAM) -> i32 {
        let mut buf = [0u16; 64];
        let n = unsafe { GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32) };
        if !is_app_title(&String::from_utf16_lossy(&buf[..n.max(0) as usize])) {
            return 1;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, &mut pid) };
        if pid == std::process::id() || !is_this_app(pid) {
            return 1;
        }
        unsafe { *(found as *mut HWND) = h };
        0
    }
    let mut found: HWND = std::ptr::null_mut();
    unsafe { EnumWindows(Some(each), &mut found as *mut HWND as LPARAM) };
    if found.is_null() {
        return false;
    }
    if !quiet {
        show(found);
    }
    true
}

/// Whether a window title is the app's: the name alone (0.1.5 and older) or with any version.
fn is_app_title(title: &str) -> bool {
    title
        .strip_prefix(TITLE)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(" · "))
}

/// Whether process `pid` runs an executable with this app's file name (a folder window named
/// AgentUsage in Explorer must not count).
fn is_this_app(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let Some(mine) = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_owned()))
    else {
        return false;
    };
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            return false;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(p);
        ok != 0
            && std::path::Path::new(&String::from_utf16_lossy(&buf[..len as usize]))
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(&mine))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_copy_finds_the_window_whatever_its_version() {
        assert!(is_app_title(crate::chrome::WINDOW_TITLE));
        assert!(is_app_title("AgentUsage"));
        assert!(is_app_title("AgentUsage · 9.9.9"));
        assert!(!is_app_title("AgentUsage - notes"));
        assert!(!is_app_title("AgentUsageMobile"));
    }
}
