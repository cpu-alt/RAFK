"""Windows backend: thin ctypes wrappers around the Win32 calls RAFK needs (no external deps)."""
import ctypes
import os
import threading
import time
from collections.abc import Callable
from ctypes import wintypes
from pathlib import Path

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

PROCESS_NAMES = ["RobloxPlayerBeta.exe"]
HELPER_PROCESSES = False
GAME_WINDOW_CLASS = "WINDOWSCLIENT"
_LOCAL = Path(os.environ.get("LOCALAPPDATA", "."))
DATA_DIR = _LOCAL / "RAFK"
LOG_DIR = _LOCAL / "Roblox" / "logs"

PROCESS_TERMINATE = 0x0001
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
TH32CS_SNAPPROCESS = 0x00000002
INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value

INPUT_KEYBOARD = 1
KEYEVENTF_EXTENDEDKEY = 0x0001
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_SCANCODE = 0x0008
# Unassigned virtual key: injecting it lifts the foreground lock, and no app reacts
# to it (the usual Alt tap opens menus in Chrome, Office, Explorer…).
VK_UNASSIGNED = 0x0E

SPI_GETWORKAREA = 0x0030
SWP_NOZORDER = 0x0004
DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4

GWL_EXSTYLE = -20
WS_EX_LAYERED = 0x00080000
LWA_ALPHA = 0x2

SW_MINIMIZE = 6
SW_RESTORE = 9

MOD_NOREPEAT = 0x4000
WM_HOTKEY = 0x0312

ES_CONTINUOUS = 0x80000000
ES_SYSTEM_REQUIRED = 0x00000001

# Scan codes (set 1) — Roblox reads scan codes, not virtual keys.
# Value is (scan code, extended flag).
KEYS: dict[str, tuple[int, bool]] = {
    "space": (0x39, False),
    "w": (0x11, False),
    "a": (0x1E, False),
    "s": (0x1F, False),
    "d": (0x20, False),
    "i": (0x17, False),
    "o": (0x18, False),
    "left": (0x4B, True),
    "right": (0x4D, True),
}

ULONG_PTR = ctypes.c_size_t


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wintypes.WORD),
        ("wScan", wintypes.WORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", wintypes.LONG),
        ("dy", wintypes.LONG),
        ("mouseData", wintypes.DWORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class _INPUTUNION(ctypes.Union):
    _fields_ = [("ki", KEYBDINPUT), ("mi", MOUSEINPUT)]


class INPUT(ctypes.Structure):
    _fields_ = [("type", wintypes.DWORD), ("u", _INPUTUNION)]


class LASTINPUTINFO(ctypes.Structure):
    _fields_ = [("cbSize", wintypes.UINT), ("dwTime", wintypes.DWORD)]


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ULONG_PTR),
        ("th32ModuleID", wintypes.DWORD),
        ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD),
        ("pcPriClassBase", wintypes.LONG),
        ("dwFlags", wintypes.DWORD),
        ("szExeFile", wintypes.WCHAR * 260),
    ]


WNDENUMPROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

user32.GetForegroundWindow.restype = wintypes.HWND
kernel32.GetCurrentThreadId.restype = wintypes.DWORD
kernel32.GetTickCount.restype = wintypes.DWORD
kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
kernel32.OpenProcess.restype = wintypes.HANDLE
kernel32.QueryFullProcessImageNameW.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)]
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]


# --- Windows -----------------------------------------------------------------


def enum_windows() -> list[int]:
    handles: list[int] = []

    def callback(hwnd, _lparam):
        handles.append(hwnd)
        return True

    user32.EnumWindows(WNDENUMPROC(callback), 0)
    return handles


def window_pid(hwnd: int) -> int:
    pid = wintypes.DWORD()
    user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    return pid.value


def window_title(hwnd: int) -> str:
    buf = ctypes.create_unicode_buffer(256)
    user32.GetWindowTextW(hwnd, buf, len(buf))
    return buf.value


def window_class(hwnd: int) -> str:
    buf = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(hwnd, buf, len(buf))
    return buf.value


def game_windows(names: list[str]) -> list[tuple[int, int, str]]:
    """(window, pid, title) of visible game windows (tray/IME windows excluded)."""
    wanted = {n.lower() for n in names}
    windows = []
    for hwnd in enum_windows():
        if not is_visible(hwnd):
            continue
        title = window_title(hwnd)
        if window_class(hwnd) == GAME_WINDOW_CLASS or "roblox" in title.lower():
            pid = window_pid(hwnd)
            if process_name(pid).lower() in wanted:  # last: a browser tab can be titled Roblox too
                windows.append((hwnd, pid, title))
    return windows


def is_visible(hwnd: int) -> bool:
    return bool(user32.IsWindowVisible(hwnd))


def is_minimized(hwnd: int) -> bool:
    return bool(user32.IsIconic(hwnd))


def is_hung(hwnd: int) -> bool:
    return bool(user32.IsHungAppWindow(hwnd))


def is_window(hwnd: int) -> bool:
    return bool(user32.IsWindow(hwnd))


def foreground_window() -> int:
    return user32.GetForegroundWindow() or 0


def focus_window(hwnd: int, attempts: int = 5) -> bool:
    if is_minimized(hwnd):
        user32.ShowWindow(hwnd, SW_RESTORE)
    for attempt in range(attempts):
        if foreground_window() == hwnd:
            return True
        # Windows only lets the foreground thread change focus: borrow its input state.
        # That is enough in practice; if not, a harmless keystroke lifts the lock.
        if attempt:
            user32.keybd_event(VK_UNASSIGNED, 0, 0, 0)
            user32.keybd_event(VK_UNASSIGNED, 0, KEYEVENTF_KEYUP, 0)
        fg_thread = user32.GetWindowThreadProcessId(foreground_window(), None)
        own_thread = kernel32.GetCurrentThreadId()
        attached = fg_thread and fg_thread != own_thread and user32.AttachThreadInput(own_thread, fg_thread, True)
        try:
            user32.BringWindowToTop(hwnd)
            user32.SetForegroundWindow(hwnd)
        finally:
            if attached:
                user32.AttachThreadInput(own_thread, fg_thread, False)
        time.sleep(0.1)
    return foreground_window() == hwnd


def minimize_window(hwnd: int) -> None:
    user32.ShowWindow(hwnd, SW_MINIMIZE)


def dock_bottom_right(hwnd: int, width: int, height: int, margin: int = 12) -> None:
    """Size a window (logical px) and put it above the notification area."""
    # Per-monitor DPI aware for this thread only, so sizes and the work area are real pixels.
    user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2))
    scale = (user32.GetDpiForWindow(hwnd) or 96) / 96
    area = wintypes.RECT()
    user32.SystemParametersInfoW(SPI_GETWORKAREA, 0, ctypes.byref(area), 0)
    w, h, m = round(width * scale), round(height * scale), round(margin * scale)
    user32.SetWindowPos(hwnd, None, area.right - w - m, area.bottom - h - m, w, h, SWP_NOZORDER)


def can_hide() -> bool:
    return True


def is_layered(hwnd: int) -> bool:
    return bool(user32.GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_LAYERED)


def set_invisible(hwnd: int, invisible: bool) -> None:
    """Fully transparent but still focusable and still receiving input."""
    style = user32.GetWindowLongW(hwnd, GWL_EXSTYLE)
    if invisible:
        user32.SetWindowLongW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED)
        user32.SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA)
    else:
        user32.SetWindowLongW(hwnd, GWL_EXSTYLE, style & ~WS_EX_LAYERED)


# --- Processes ---------------------------------------------------------------


def list_processes() -> list[tuple[int, str]]:
    """Return (pid, exe name) for every running process."""
    snap = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if not snap or snap == INVALID_HANDLE_VALUE:
        return []
    result: list[tuple[int, str]] = []
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        ok = kernel32.Process32FirstW(snap, ctypes.byref(entry))
        while ok:
            result.append((entry.th32ProcessID, entry.szExeFile))
            ok = kernel32.Process32NextW(snap, ctypes.byref(entry))
    finally:
        kernel32.CloseHandle(snap)
    return result


def process_name(pid: int) -> str:
    """Exe name, "" if the process is gone or off limits."""
    handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if not handle:
        return ""
    try:
        path = ctypes.create_unicode_buffer(1024)
        size = wintypes.DWORD(len(path))
        ok = kernel32.QueryFullProcessImageNameW(handle, 0, path, ctypes.byref(size))
        return os.path.basename(path.value) if ok else ""
    finally:
        kernel32.CloseHandle(handle)


def terminate_process(pid: int) -> bool:
    handle = kernel32.OpenProcess(PROCESS_TERMINATE, False, pid)
    if not handle:
        return False
    try:
        return bool(kernel32.TerminateProcess(handle, 1))
    finally:
        kernel32.CloseHandle(handle)


def launch(uri: str) -> None:
    """Open a roblox:// link through its registered protocol handler."""
    os.startfile(uri)


# --- Input -------------------------------------------------------------------


def _send_scan(scan: int, extended: bool, up: bool) -> None:
    flags = KEYEVENTF_SCANCODE
    if extended:
        flags |= KEYEVENTF_EXTENDEDKEY
    if up:
        flags |= KEYEVENTF_KEYUP
    inp = INPUT(type=INPUT_KEYBOARD, u=_INPUTUNION(ki=KEYBDINPUT(0, scan, flags, 0, 0)))
    user32.SendInput(1, ctypes.byref(inp), ctypes.sizeof(INPUT))


def press_key(name: str, hold: float = 0.1) -> None:
    scan, extended = KEYS[name.lower()]
    _send_scan(scan, extended, up=False)
    try:
        time.sleep(hold)
    finally:
        _send_scan(scan, extended, up=True)


def idle_seconds() -> float:
    """Time since the last keyboard/mouse input, ours included."""
    info = LASTINPUTINFO(cbSize=ctypes.sizeof(LASTINPUTINFO))
    user32.GetLastInputInfo(ctypes.byref(info))
    return ((kernel32.GetTickCount() - info.dwTime) & 0xFFFFFFFF) / 1000  # 32-bit ticks wrap around


# --- Power -------------------------------------------------------------------


def prevent_sleep(enabled: bool) -> None:
    flags = ES_CONTINUOUS | (ES_SYSTEM_REQUIRED if enabled else 0)
    kernel32.SetThreadExecutionState(flags)


# --- Hotkeys -----------------------------------------------------------------


def hotkey_loop(number: int, on_press: Callable[[], None], ready: threading.Event) -> bool:
    """Blocks, calling on_press at each press of F<number>; False if another app owns it."""
    # Bound to this thread's message queue; Windows frees it when the thread ends.
    if not user32.RegisterHotKey(None, 1, MOD_NOREPEAT, 0x70 + number - 1):
        return False
    ready.set()
    msg = wintypes.MSG()
    while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
        if msg.message == WM_HOTKEY:
            on_press()
    return True


# --- Diagnostics -------------------------------------------------------------


def problems(prompt: bool = False) -> list[str]:
    return []
