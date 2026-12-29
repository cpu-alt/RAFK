//! Windows backend: the Win32 calls RAFK needs. A window id is its HWND.
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Sender;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, RECT};
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, SetConsoleCtrlHandler};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetTickCount};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetThreadDpiAwarenessContext};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE,
    LASTINPUTINFO, MOD_NOREPEAT, RegisterHotKey, SendInput, VK_F1, keybd_event,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::roblox::{GameWindow, is_named};
use crate::sleep;

pub const PROCESS_NAME: &str = "RobloxPlayerBeta.exe";
pub const HELPER_PROCESSES: bool = false;
const GAME_WINDOW_CLASS: &str = "WINDOWSCLIENT";

const EXTENDED: u16 = 0xE000;
/// Scan codes: Roblox reads those, not virtual keys. Same order as `actions::KEYS`.
pub const KEY_CODES: [u16; 9] = [0x39, 0x11, 0x1E, 0x1F, 0x20, 0x17, 0x18, EXTENDED | 0x4B, EXTENDED | 0x4D];
/// Unassigned virtual key: injecting it lifts the foreground lock, and no app reacts
/// to it (the usual Alt tap opens menus in Chrome, Office, Explorer…).
const VK_UNASSIGNED: u8 = 0x0E;

fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").unwrap_or_else(|| ".".into()).into()
}

pub fn data_dir() -> PathBuf {
    local_app_data().join("RAFK")
}

pub fn log_dir() -> PathBuf {
    local_app_data().join(r"Roblox\logs")
}

pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn hwnd(id: i64) -> HWND {
    id as isize as HWND
}

// --- Windows -------------------------------------------------------------------

fn top_level_windows() -> Vec<HWND> {
    unsafe extern "system" fn add(window: HWND, list: LPARAM) -> i32 {
        unsafe { (*(list as *mut Vec<HWND>)).push(window) };
        1
    }
    let mut windows: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(add), &raw mut windows as LPARAM) };
    windows
}

fn text_of(window: HWND, read: unsafe extern "system" fn(HWND, *mut u16, i32) -> i32) -> String {
    let mut buffer = [0; 256];
    let length = unsafe { read(window, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

/// Visible game windows (tray and IME windows excluded).
pub fn game_windows(names: &[String]) -> Vec<GameWindow> {
    let mut found = Vec::new();
    for window in top_level_windows() {
        if unsafe { IsWindowVisible(window) } == 0 {
            continue;
        }
        let title = text_of(window, GetWindowTextW);
        if text_of(window, GetClassNameW) != GAME_WINDOW_CLASS && !title.to_lowercase().contains("roblox") {
            continue;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
        // Last: a browser tab can be titled Roblox too.
        if is_named(&process_name(pid), names) {
            found.push(GameWindow { id: window as i64, pid, title });
        }
    }
    found
}

pub fn is_minimized(id: i64) -> bool {
    unsafe { IsIconic(hwnd(id)) != 0 }
}

pub fn is_hung(id: i64) -> bool {
    unsafe { IsHungAppWindow(hwnd(id)) != 0 }
}

pub fn is_window(id: i64) -> bool {
    unsafe { IsWindow(hwnd(id)) != 0 }
}

pub fn foreground_window() -> i64 {
    unsafe { GetForegroundWindow() as i64 }
}

pub fn focus_window(id: i64) -> bool {
    let window = hwnd(id);
    if is_minimized(id) {
        unsafe { ShowWindow(window, SW_RESTORE) };
    }
    for attempt in 0..5 {
        if foreground_window() == id {
            return true;
        }
        // Windows only lets the foreground thread change focus: borrow its input state.
        // That is enough in practice; if not, a harmless keystroke lifts the lock.
        unsafe {
            if attempt > 0 {
                keybd_event(VK_UNASSIGNED, 0, 0, 0);
                keybd_event(VK_UNASSIGNED, 0, KEYEVENTF_KEYUP, 0);
            }
            let (own, front) = (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), null_mut()));
            let attached = front != 0 && front != own && AttachThreadInput(own, front, 1) != 0;
            BringWindowToTop(window);
            SetForegroundWindow(window);
            if attached {
                AttachThreadInput(own, front, 0);
            }
        }
        for _ in 0..50 {
            if foreground_window() == id {
                return true;
            }
            sleep(0.002);
        }
    }
    false
}

/// Returns once the window has handled what was sent to it so far (the focus, a key).
pub fn settle(id: i64) {
    unsafe { SendMessageTimeoutW(hwnd(id), WM_NULL, 0, 0, SMTO_ABORTIFHUNG, 500, null_mut()) };
}

pub fn minimize_window(id: i64) {
    unsafe { ShowWindow(hwnd(id), SW_MINIMIZE) };
}

pub fn can_hide() -> bool {
    true
}

pub fn is_layered(id: i64) -> bool {
    unsafe { GetWindowLongW(hwnd(id), GWL_EXSTYLE) as u32 & WS_EX_LAYERED != 0 }
}

/// Fully transparent but still focusable and still receiving input.
pub fn set_invisible(id: i64, invisible: bool) {
    unsafe {
        let style = GetWindowLongW(hwnd(id), GWL_EXSTYLE);
        if invisible {
            SetWindowLongW(hwnd(id), GWL_EXSTYLE, style | WS_EX_LAYERED as i32);
            SetLayeredWindowAttributes(hwnd(id), 0, 0, LWA_ALPHA);
        } else {
            SetWindowLongW(hwnd(id), GWL_EXSTYLE, style & !(WS_EX_LAYERED as i32));
        }
    }
}

// --- The dashboard's window ------------------------------------------------------

/// Edge comes with Windows, and has an app mode.
pub fn app_browser() -> Option<(PathBuf, Vec<String>)> {
    let folders = ["ProgramFiles(x86)", "ProgramFiles"].into_iter().filter_map(std::env::var_os);
    let edges = folders.map(|f| PathBuf::from(f).join(r"Microsoft\Edge\Application\msedge.exe"));
    edges.into_iter().find(|p| p.exists()).map(|p| (p, Vec::new()))
}

pub fn dashboard_window() -> Option<i64> {
    // App-mode windows are titled with the bare page <title>, tabs get " - Microsoft Edge".
    let ours = |w: &HWND| text_of(*w, GetWindowTextW) == "RAFK" && text_of(*w, GetClassNameW).starts_with("Chrome_WidgetWin");
    top_level_windows().into_iter().find(ours).map(|w| w as i64)
}

/// Takes away the borders to drag. The next move of the window applies it.
pub fn fix_size(id: i64) {
    unsafe {
        let style = GetWindowLongW(hwnd(id), GWL_STYLE) as u32;
        SetWindowLongW(hwnd(id), GWL_STYLE, (style & !(WS_THICKFRAME | WS_MAXIMIZEBOX)) as i32);
    }
}

/// Edge draws its maximize button whatever the style says.
pub fn unmaximize(id: i64) {
    unsafe {
        if IsZoomed(hwnd(id)) != 0 {
            ShowWindow(hwnd(id), SW_RESTORE);
        }
    }
}

/// Size a window (logical pixels) and put it above the notification area.
pub fn dock_bottom_right(id: i64, width: i32, height: i32) {
    unsafe {
        // For this thread only, so that sizes and the work area are real pixels.
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let dpi = match GetDpiForWindow(hwnd(id)) {
            0 => 96,
            dpi => dpi as i32,
        };
        let mut area: RECT = zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0);
        let (w, h, margin) = (width * dpi / 96, height * dpi / 96, 12 * dpi / 96);
        SetWindowPos(hwnd(id), null_mut(), area.right - w - margin, area.bottom - h - margin, w, h, SWP_NOZORDER | SWP_FRAMECHANGED);
    }
}

// --- Processes -------------------------------------------------------------------

/// Closes a handle when done with it.
struct Handle(HANDLE);

impl Handle {
    fn new(handle: HANDLE) -> Option<Self> {
        (!handle.is_null() && handle != INVALID_HANDLE_VALUE).then_some(Self(handle))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// (pid, exe name) of every running process.
pub fn list_processes() -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let Some(snapshot) = Handle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return found };
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    while more != 0 {
        let name = entry.szExeFile.split(|c| *c == 0).next().unwrap_or_default();
        found.push((entry.th32ProcessID, String::from_utf16_lossy(name)));
        more = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    found
}

/// Exe name, "" if the process is gone or off limits.
pub fn process_name(pid: u32) -> String {
    let Some(process) = Handle::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) }) else {
        return String::new();
    };
    let mut path = [0; 1024];
    let mut length = path.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process.0, 0, path.as_mut_ptr(), &mut length) } == 0 {
        return String::new();
    }
    let path = String::from_utf16_lossy(&path[..length as usize]);
    path.rsplit('\\').next().unwrap_or_default().to_owned()
}

pub fn terminate_process(pid: u32) -> bool {
    let process = Handle::new(unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) });
    process.is_some_and(|p| unsafe { TerminateProcess(p.0, 1) != 0 })
}

/// Opens a link (roblox://, http://) with the program registered for it.
pub fn launch(uri: &str) -> Result<(), String> {
    let result = unsafe { ShellExecuteW(null_mut(), null(), wide(uri).as_ptr(), null(), null(), SW_SHOWNORMAL) } as isize;
    if result > 32 { Ok(()) } else { Err(format!("ShellExecute {result}")) }
}

/// A program that comes with Windows, by its full path: Windows would otherwise look
/// for it next to RAFK.exe first.
pub(crate) fn system32(program: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join("System32").join(program)
}

/// Opens a text file. Not `launch`: no program is registered for .toml files.
pub fn edit(path: &Path) -> Result<(), String> {
    std::process::Command::new(system32("notepad.exe")).arg(path).spawn().map(drop).map_err(|e| e.to_string())
}

// --- Input -----------------------------------------------------------------------

fn send_scan(code: u16, flags: u32) -> bool {
    let extended = if code & EXTENDED == EXTENDED { KEYEVENTF_EXTENDEDKEY } else { 0 };
    let key = KEYBDINPUT { wVk: 0, wScan: code & 0xFF, dwFlags: KEYEVENTF_SCANCODE | extended | flags, time: 0, dwExtraInfo: 0 };
    let input = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } };
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) == 1 }
}

/// Presses a key, by its code.
pub fn tap(code: u16, hold: f64) -> Result<(), String> {
    let sent = send_scan(code, 0);
    sleep(hold);
    if send_scan(code, KEYEVENTF_KEYUP) && sent { Ok(()) } else { Err("Windows a refusé la touche".into()) }
}

/// Time since the last keyboard or mouse input, ours included.
pub fn idle_seconds() -> f64 {
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        GetLastInputInfo(&mut info);
        GetTickCount().wrapping_sub(info.dwTime) as f64 / 1000.0 // 32-bit ticks wrap around
    }
}

/// Blocks, calling `on_press` at each press of F<number>; false if another app owns it.
pub fn hotkey_loop(number: u32, on_press: &dyn Fn(), wanted: &dyn Fn() -> bool, ready: Sender<()>) -> bool {
    unsafe {
        // Bound to this thread's message queue; Windows frees it when the thread ends.
        if RegisterHotKey(null_mut(), 1, MOD_NOREPEAT, VK_F1 as u32 + number - 1) == 0 {
            return false;
        }
        let _ = ready.send(());
        let mut message: MSG = zeroed();
        SetTimer(null_mut(), 0, 500, None); // wakes the loop up to look at `wanted`
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 && wanted() {
            if message.message == WM_HOTKEY {
                on_press();
            }
        }
    }
    true
}

// --- The rest ----------------------------------------------------------------------

/// Lasts as long as the calling thread.
pub fn prevent_sleep(enabled: bool) {
    unsafe { SetThreadExecutionState(if enabled { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS }) };
}

/// What stops RAFK from working here.
pub fn problems(_prompt: bool) -> Vec<String> {
    Vec::new()
}

/// ("2026-12-29", "03:14:15")
pub fn local_time() -> (String, String) {
    let t = unsafe {
        let mut t = zeroed();
        GetLocalTime(&mut t);
        t
    };
    (format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay), format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond))
}

fn has_stderr() -> bool {
    let handle = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    !handle.is_null() && handle != INVALID_HANDLE_VALUE
}

/// RAFK.exe has no console of its own: for the commands that answer, write in the terminal
/// they were typed in (unless the output already goes to a file or a pipe).
pub fn use_terminal() {
    if !has_stderr() {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

/// Tells why RAFK can't start: on stderr, or in a message box after a double-click.
pub fn fatal(message: &str) {
    if has_stderr() {
        eprintln!("{message}");
    } else {
        unsafe { MessageBoxW(null_mut(), wide(message).as_ptr(), wide("RAFK").as_ptr(), MB_ICONERROR) };
    }
}

/// Ctrl+C and closing the terminal lead to the same clean exit as "Quit".
pub fn catch_signals() {
    unsafe extern "system" fn on_event(_kind: u32) -> i32 {
        crate::app::INTERRUPTED.store(true, Relaxed);
        1
    }
    unsafe { SetConsoleCtrlHandler(Some(on_event), 1) };
}

pub(crate) fn module() -> *mut c_void {
    unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null()) }
}

/// For the live check: whether `idle_seconds` can't see the keys sent by `tap`.
pub fn idle_misses_own_keys() -> bool {
    false
}
