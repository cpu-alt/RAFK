"""Notification-area (tray) icon with a small menu, pure ctypes."""
import ctypes
import logging
import threading
from collections.abc import Callable
from ctypes import wintypes
from pathlib import Path

log = logging.getLogger(__name__)

user32 = ctypes.WinDLL("user32", use_last_error=True)
shell32 = ctypes.WinDLL("shell32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

LRESULT = wintypes.LPARAM
WNDPROC = ctypes.WINFUNCTYPE(LRESULT, wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM)


class WNDCLASSW(ctypes.Structure):
    _fields_ = [
        ("style", wintypes.UINT),
        ("lpfnWndProc", WNDPROC),
        ("cbClsExtra", ctypes.c_int),
        ("cbWndExtra", ctypes.c_int),
        ("hInstance", wintypes.HINSTANCE),
        ("hIcon", wintypes.HICON),
        ("hCursor", wintypes.HANDLE),
        ("hbrBackground", wintypes.HBRUSH),
        ("lpszMenuName", wintypes.LPCWSTR),
        ("lpszClassName", wintypes.LPCWSTR),
    ]


class NOTIFYICONDATAW(ctypes.Structure):
    _fields_ = [
        ("cbSize", wintypes.DWORD),
        ("hWnd", wintypes.HWND),
        ("uID", wintypes.UINT),
        ("uFlags", wintypes.UINT),
        ("uCallbackMessage", wintypes.UINT),
        ("hIcon", wintypes.HICON),
        ("szTip", wintypes.WCHAR * 128),
        ("dwState", wintypes.DWORD),
        ("dwStateMask", wintypes.DWORD),
        ("szInfo", wintypes.WCHAR * 256),
        ("uVersion", wintypes.UINT),
        ("szInfoTitle", wintypes.WCHAR * 64),
        ("dwInfoFlags", wintypes.DWORD),
        ("guidItem", ctypes.c_byte * 16),
        ("hBalloonIcon", wintypes.HICON),
    ]


user32.DefWindowProcW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.DefWindowProcW.restype = LRESULT
user32.CreateWindowExW.restype = wintypes.HWND
user32.CreateWindowExW.argtypes = [
    wintypes.DWORD, wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD, ctypes.c_int, ctypes.c_int,
    ctypes.c_int, ctypes.c_int, wintypes.HWND, wintypes.HMENU, wintypes.HINSTANCE, wintypes.LPVOID,
]
user32.LoadImageW.restype = wintypes.HANDLE
user32.LoadImageW.argtypes = [wintypes.HINSTANCE, wintypes.LPCWSTR, wintypes.UINT, ctypes.c_int, ctypes.c_int, wintypes.UINT]
user32.CreatePopupMenu.restype = wintypes.HMENU
user32.AppendMenuW.argtypes = [wintypes.HMENU, wintypes.UINT, ctypes.c_size_t, wintypes.LPCWSTR]
user32.TrackPopupMenu.argtypes = [wintypes.HMENU, wintypes.UINT, ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.HWND, wintypes.LPVOID]
user32.SetMenuDefaultItem.argtypes = [wintypes.HMENU, wintypes.UINT, wintypes.UINT]
user32.DestroyMenu.argtypes = [wintypes.HMENU]
user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
user32.SetTimer.argtypes = [wintypes.HWND, ctypes.c_size_t, wintypes.UINT, wintypes.LPVOID]
kernel32.GetModuleHandleW.restype = wintypes.HMODULE

WM_DESTROY, WM_CLOSE, WM_TIMER, WM_NULL = 0x0002, 0x0010, 0x0113, 0x0000
WM_LBUTTONUP, WM_RBUTTONUP = 0x0202, 0x0205
WM_TRAY = 0x8001  # WM_APP + 1
NIM_ADD, NIM_MODIFY, NIM_DELETE = 0, 1, 2
NIF_MESSAGE, NIF_ICON, NIF_TIP = 0x1, 0x2, 0x4
MF_STRING, MF_SEPARATOR = 0x0, 0x800
TPM_RIGHTBUTTON, TPM_RETURNCMD = 0x2, 0x100
IMAGE_ICON, LR_LOADFROMFILE = 1, 0x10
SM_CXSMICON = 49

CMD_OPEN, CMD_PAUSE, CMD_NUDGE, CMD_QUIT = 1, 2, 3, 4
ICONS = {False: Path(__file__).with_name("rafk.ico"), True: Path(__file__).with_name("rafk-paused.ico")}


def _load_icon(path: Path) -> int:
    size = user32.GetSystemMetrics(SM_CXSMICON)
    return user32.LoadImageW(None, str(path), IMAGE_ICON, size, size, LR_LOADFROMFILE) or 0


class Tray:
    """Tray icon for `app` (an AntiAfk); left click calls `on_open`."""

    def __init__(self, app, on_open: Callable[[], None]):
        self.app = app
        self.on_open = on_open
        self._hwnd = None
        self._shown: tuple | None = None
        self._icons: dict[bool, int] = {}
        self._wndproc = WNDPROC(self._proc)  # keep a reference: ctypes callbacks are GC'd otherwise
        self._taskbar_created = user32.RegisterWindowMessageW("TaskbarCreated")
        self._ready = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> None:
        self._thread.start()
        self._ready.wait(2)

    def stop(self) -> None:
        if self._hwnd:
            user32.PostMessageW(self._hwnd, WM_CLOSE, 0, 0)
            self._thread.join(2)

    # --- window thread --------------------------------------------------------

    def _run(self) -> None:
        hinst = kernel32.GetModuleHandleW(None)
        wc = WNDCLASSW(lpfnWndProc=self._wndproc, hInstance=hinst, lpszClassName="RAFKTray")
        user32.RegisterClassW(ctypes.byref(wc))
        # A plain hidden window, not message-only: TrackPopupMenu needs it to be able to take focus.
        self._hwnd = user32.CreateWindowExW(0, "RAFKTray", "RAFK", 0, 0, 0, 0, 0, None, None, hinst, None)
        self._icons = {paused: _load_icon(path) for paused, path in ICONS.items()}
        self._notify(NIM_ADD)
        user32.SetTimer(self._hwnd, 1, 1000, None)
        self._ready.set()
        msg = wintypes.MSG()
        while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
            user32.TranslateMessage(ctypes.byref(msg))
            user32.DispatchMessageW(ctypes.byref(msg))

    def _state(self) -> tuple[bool, str]:
        paused = self.app.paused.is_set()
        n = len(self.app.windows)
        if paused:
            tip = "RAFK en pause"
        elif n:
            tip = f"RAFK garde {n} fenêtre{'s' if n > 1 else ''} Roblox"
        else:
            tip = "RAFK attend Roblox"
        return paused, tip

    def _notify(self, action: int) -> None:
        paused, tip = self._shown = self._state()
        data = NOTIFYICONDATAW(cbSize=ctypes.sizeof(NOTIFYICONDATAW), hWnd=self._hwnd, uID=1)
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP
        data.uCallbackMessage = WM_TRAY
        data.hIcon = self._icons.get(paused, 0)
        data.szTip = tip
        if not shell32.Shell_NotifyIconW(action, ctypes.byref(data)) and action == NIM_ADD:
            log.warning("Icône de la zone de notification indisponible")

    def _menu(self) -> None:
        paused = self.app.paused.is_set()
        menu = user32.CreatePopupMenu()
        user32.AppendMenuW(menu, MF_STRING, CMD_OPEN, "Ouvrir le tableau de bord")
        user32.AppendMenuW(menu, MF_STRING, CMD_NUDGE, "Agir maintenant")
        user32.AppendMenuW(menu, MF_STRING, CMD_PAUSE, "Reprendre" if paused else "Mettre en pause")
        user32.AppendMenuW(menu, MF_SEPARATOR, 0, None)
        user32.AppendMenuW(menu, MF_STRING, CMD_QUIT, "Quitter RAFK")
        user32.SetMenuDefaultItem(menu, CMD_OPEN, 0)
        pt = wintypes.POINT()
        user32.GetCursorPos(ctypes.byref(pt))
        user32.SetForegroundWindow(self._hwnd)  # else the menu never closes on outside click
        cmd = user32.TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD, pt.x, pt.y, 0, self._hwnd, None)
        user32.PostMessageW(self._hwnd, WM_NULL, 0, 0)
        user32.DestroyMenu(menu)
        self._command(cmd)

    def _command(self, cmd: int) -> None:
        if cmd == CMD_OPEN:
            self.on_open()
        elif cmd == CMD_PAUSE:
            self.app.toggle_pause()
        elif cmd == CMD_NUDGE:
            self.app.request_nudge()
        elif cmd == CMD_QUIT:
            self.app.stopping.set()

    def _proc(self, hwnd, msg, wparam, lparam):
        try:
            if msg == WM_TRAY:
                event = lparam & 0xFFFF
                if event == WM_LBUTTONUP:
                    self.on_open()
                elif event == WM_RBUTTONUP:
                    self._menu()
                return 0
            if msg == WM_TIMER:
                if self._state() != self._shown:
                    self._notify(NIM_MODIFY)
                return 0
            if msg == self._taskbar_created:  # Explorer restarted: the icon is gone
                self._notify(NIM_ADD)
                return 0
            if msg == WM_DESTROY:
                self._notify(NIM_DELETE)
                user32.PostQuitMessage(0)
                return 0
        except Exception:
            log.exception("Erreur de l'icône de notification")
        return user32.DefWindowProcW(hwnd, msg, wparam, lparam)
