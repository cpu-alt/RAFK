//! Notification-area (tray) icon with a small menu. Windows only.
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::app::App;
use crate::sys::{module, wide};
use crate::{config, dashboard, lock};

const WM_TRAY: u32 = WM_APP + 1;
const OPEN: usize = 1;
const PAUSE: usize = 2;
const NUDGE: usize = 3;
const SETTINGS: usize = 4;
const QUIT: usize = 5;

struct Tray {
    app: Arc<App>,
    port: u16,
    shown: Mutex<(bool, String)>,
}

// A window procedure takes no context, and there is only one icon.
static TRAY: OnceLock<Tray> = OnceLock::new();
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Shows the icon; a left click opens the dashboard.
pub fn start(app: &Arc<App>, port: u16) -> JoinHandle<()> {
    let _ = TRAY.set(Tray { app: app.clone(), port, shown: Mutex::default() });
    let (ready, is_ready) = mpsc::channel();
    let thread = std::thread::spawn(move || unsafe {
        let class = wide("RAFKTray");
        let mut description: WNDCLASSW = zeroed();
        description.lpfnWndProc = Some(on_message);
        description.hInstance = module();
        description.lpszClassName = class.as_ptr();
        RegisterClassW(&description);
        TASKBAR_CREATED.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()), Relaxed);
        // A plain hidden window, not message-only: TrackPopupMenu needs it to be able to take focus.
        let window = CreateWindowExW(0, class.as_ptr(), wide("RAFK").as_ptr(), 0, 0, 0, 0, 0, null_mut(), null_mut(), module(), null());
        WINDOW.store(window as isize, Relaxed);
        if !notify(window, NIM_ADD) {
            warning!("Icône de la zone de notification indisponible");
        }
        SetTimer(window, 1, 1000, None);
        let _ = ready.send(());
        let mut message: MSG = zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    });
    let _ = is_ready.recv_timeout(Duration::from_secs(2));
    thread
}

/// Removes the icon: Windows would leave a ghost of it otherwise.
pub fn stop(thread: JoinHandle<()>) {
    unsafe { PostMessageW(WINDOW.load(Relaxed) as HWND, WM_CLOSE, 0, 0) };
    let _ = thread.join();
}

fn state(app: &App) -> (bool, String) {
    let tip = match app.window_count() {
        _ if app.is_paused() => "RAFK is paused".into(),
        0 => "RAFK is waiting for Roblox".into(),
        1 => "RAFK is guarding 1 Roblox window".into(),
        n => format!("RAFK is guarding {n} Roblox windows"),
    };
    (app.is_paused(), tip)
}

fn notify(window: HWND, action: u32) -> bool {
    let Some(tray) = TRAY.get() else { return false };
    let now = state(&tray.app);
    unsafe {
        let mut data: NOTIFYICONDATAW = zeroed();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = window;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        // Resource 1 is RAFK's icon, 2 the one with closed eyes (see build.rs).
        let size = GetSystemMetrics(SM_CXSMICON);
        let resource = if now.0 { 2 } else { 1 } as *const u16;
        data.hIcon = LoadImageW(module(), resource, IMAGE_ICON, size, size, LR_SHARED);
        for (to, from) in data.szTip.iter_mut().zip(now.1.encode_utf16().take(127)) {
            *to = from;
        }
        *lock(&tray.shown) = now;
        Shell_NotifyIconW(action, &data) != 0
    }
}

unsafe fn menu(window: HWND, tray: &Tray) {
    unsafe {
        let menu = CreatePopupMenu();
        let add = |id, label: &str| AppendMenuW(menu, MF_STRING, id, wide(label).as_ptr());
        add(OPEN, "Open dashboard");
        add(NUDGE, "Act now");
        add(PAUSE, if tray.app.is_paused() { "Resume" } else { "Pause" });
        add(SETTINGS, "Settings");
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        add(QUIT, "Quit RAFK");
        SetMenuDefaultItem(menu, OPEN as u32, 0);
        let mut mouse = POINT { x: 0, y: 0 };
        GetCursorPos(&mut mouse);
        SetForegroundWindow(window); // else the menu never closes on an outside click
        let choice = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD, mouse.x, mouse.y, 0, window, null());
        PostMessageW(window, WM_NULL, 0, 0);
        DestroyMenu(menu);
        match choice as usize {
            OPEN => dashboard::open(tray.port),
            PAUSE => tray.app.toggle_pause(),
            NUDGE => tray.app.request_nudge(),
            SETTINGS => config::edit(&tray.app.cfg.path),
            QUIT => tray.app.stop(),
            _ => {}
        }
    }
}

unsafe extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(tray) = TRAY.get() else { return unsafe { DefWindowProcW(window, message, w, l) } };
    match message {
        WM_TRAY => match l as u32 & 0xFFFF {
            WM_LBUTTONUP => dashboard::open(tray.port),
            WM_RBUTTONUP => unsafe { menu(window, tray) },
            _ => {}
        },
        WM_TIMER => {
            let changed = state(&tray.app) != *lock(&tray.shown);
            if changed {
                notify(window, NIM_MODIFY);
            }
        }
        WM_DESTROY => {
            notify(window, NIM_DELETE);
            unsafe { PostQuitMessage(0) };
        }
        // Explorer restarted: the icon is gone.
        _ if message == TASKBAR_CREATED.load(Relaxed) => drop(notify(window, NIM_ADD)),
        _ => return unsafe { DefWindowProcW(window, message, w, l) },
    }
    0
}
