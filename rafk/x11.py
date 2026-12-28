"""X11 through ctypes: windows, keys (XTEST), idle time, global hotkey. Also drives
XWayland windows, which is how RAFK reaches Sober on GNOME and KDE."""
import ctypes
import functools
import threading
import time
from collections.abc import Callable
from ctypes import POINTER, byref, c_char_p, c_int, c_long, c_ubyte, c_uint, c_ulong, c_void_p

CLIENT_MESSAGE, KEY_PRESS = 33, 2
SUBSTRUCTURE_EVENTS = (1 << 19) | (1 << 20)
XA_CARDINAL = 6
SOURCE_PAGER = 2  # "the user asked": window managers don't refuse focus to it
XK_F1 = 0xFFBE
LOCKS = (0, 0x02, 0x10, 0x12)  # Caps Lock / Num Lock on or off
EVDEV_OFFSET = 8  # X keycode = kernel key code + 8


class ClientMessage(ctypes.Structure):
    _fields_ = [
        ("type", c_int),
        ("serial", c_ulong),
        ("send_event", c_int),
        ("display", c_void_p),
        ("window", c_ulong),
        ("message_type", c_ulong),
        ("format", c_int),
        ("data", c_long * 5),
    ]


class XEvent(ctypes.Union):
    _fields_ = [("type", c_int), ("client", ClientMessage), ("pad", c_long * 24)]


class ScreenSaverInfo(ctypes.Structure):
    _fields_ = [
        ("window", c_ulong),
        ("state", c_int),
        ("kind", c_int),
        ("til_or_since", c_ulong),
        ("idle", c_ulong),
        ("event_mask", c_ulong),
    ]


_errors = 0


@ctypes.CFUNCTYPE(c_int, c_void_p, c_void_p)
def _on_error(_display, _event) -> int:
    # Xlib's own handler exits the program, e.g. when a window closes under our feet.
    global _errors
    _errors += 1
    return 0


def _load(*names: str) -> ctypes.CDLL | None:
    for name in names:
        try:
            return ctypes.CDLL(name)
        except OSError:
            continue
    return None


@functools.cache
def _xlib() -> ctypes.CDLL | None:
    lib = _load("libX11.so.6", "libX11.so")
    if not lib:
        return None
    for name, restype, *argtypes in (
        ("XInitThreads", c_int),
        ("XSetErrorHandler", c_void_p, c_void_p),
        ("XOpenDisplay", c_void_p, c_char_p),
        ("XDefaultRootWindow", c_ulong, c_void_p),
        ("XInternAtom", c_ulong, c_void_p, c_char_p, c_int),
        ("XGetWindowProperty", c_int, c_void_p, c_ulong, c_ulong, c_long, c_long, c_int, c_ulong,
         POINTER(c_ulong), POINTER(c_int), POINTER(c_ulong), POINTER(c_ulong), POINTER(c_void_p)),
        ("XChangeProperty", c_int, c_void_p, c_ulong, c_ulong, c_ulong, c_int, c_int, c_void_p, c_int),
        ("XDeleteProperty", c_int, c_void_p, c_ulong, c_ulong),
        ("XFree", c_int, c_void_p),
        ("XSendEvent", c_int, c_void_p, c_ulong, c_int, c_long, c_void_p),
        ("XIconifyWindow", c_int, c_void_p, c_ulong, c_int),
        ("XDefaultScreen", c_int, c_void_p),
        ("XSync", c_int, c_void_p, c_int),
        ("XKeysymToKeycode", c_ubyte, c_void_p, c_ulong),
        ("XGrabKey", c_int, c_void_p, c_int, c_uint, c_ulong, c_int, c_int, c_int),
        ("XNextEvent", c_int, c_void_p, c_void_p),
    ):
        func = getattr(lib, name)
        func.restype, func.argtypes = restype, argtypes
    lib.XInitThreads()
    lib.XSetErrorHandler(_on_error)
    return lib


def _locked(func: Callable) -> Callable:
    @functools.wraps(func)
    def wrapper(self, *args):
        with self._lock:  # the dashboard thread asks too
            return func(self, *args)

    return wrapper


class X11:
    """One connection to the X server. Raises OSError if there is none."""

    def __init__(self):
        self.x = _xlib()
        self.display = self.x and self.x.XOpenDisplay(None)
        if not self.display:
            raise OSError("no X server")
        self.root = self.x.XDefaultRootWindow(self.display)
        self._lock = threading.RLock()
        self._atoms: dict[str, int] = {}
        self._xtst = _load("libXtst.so.6", "libXtst.so")
        if self._xtst:
            self._xtst.XTestFakeKeyEvent.argtypes = [c_void_p, c_uint, c_int, c_ulong]
        self._xss = _load("libXss.so.1", "libXss.so")
        if self._xss:
            self._xss.XScreenSaverQueryInfo.argtypes = [c_void_p, c_ulong, POINTER(ScreenSaverInfo)]
            self._xss.XScreenSaverSuspend.argtypes = [c_void_p, c_int]

    def _atom(self, name: str) -> int:
        if name not in self._atoms:
            self._atoms[name] = self.x.XInternAtom(self.display, name.encode(), 0)
        return self._atoms[name]

    def _property(self, window: int, name: str) -> list[int] | bytes:
        """A window property: numbers, or raw bytes for text; empty if missing."""
        kind, fmt, count, left, data = c_ulong(), c_int(), c_ulong(), c_ulong(), c_void_p()
        failed = self.x.XGetWindowProperty(
            self.display, window, self._atom(name), 0, 4096, 0, 0,
            byref(kind), byref(fmt), byref(count), byref(left), byref(data),
        )
        if failed or not data.value:
            return []
        try:
            if fmt.value == 32:  # Xlib stores 32-bit items as C longs
                return list(ctypes.cast(data, POINTER(c_ulong))[: count.value])
            return ctypes.string_at(data, count.value)
        finally:
            self.x.XFree(data)

    def _first(self, window: int, name: str) -> int:
        values = self._property(window, name)
        return values[0] if values and isinstance(values, list) else 0

    def _text(self, window: int, name: str) -> str:
        return bytes(self._property(window, name) or b"").replace(b"\0", b" ").decode(errors="replace").strip()

    @_locked
    def windows(self) -> list[tuple[int, str, str, int]]:
        """(window, class, title, pid) of the windows the window manager handles."""
        return [
            (w, self._text(w, "WM_CLASS"), self._text(w, "_NET_WM_NAME") or self._text(w, "WM_NAME"), self._first(w, "_NET_WM_PID"))
            for w in list(self._property(self.root, "_NET_CLIENT_LIST"))
        ]

    @_locked
    def active(self) -> int:
        return self._first(self.root, "_NET_ACTIVE_WINDOW")

    @_locked
    def exists(self, window: int) -> bool:
        return window in self._property(self.root, "_NET_CLIENT_LIST")

    @_locked
    def is_minimized(self, window: int) -> bool:
        return self._atom("_NET_WM_STATE_HIDDEN") in self._property(window, "_NET_WM_STATE")

    @_locked
    def minimize(self, window: int) -> None:
        self.x.XIconifyWindow(self.display, window, self.x.XDefaultScreen(self.display))
        self.x.XSync(self.display, 0)

    @_locked
    def _activate(self, window: int) -> None:
        event = XEvent()
        event.client = ClientMessage(
            type=CLIENT_MESSAGE, window=window, message_type=self._atom("_NET_ACTIVE_WINDOW"), format=32,
            data=(c_long * 5)(SOURCE_PAGER, 0, 0, 0, 0),
        )
        self.x.XSendEvent(self.display, self.root, 0, SUBSTRUCTURE_EVENTS, byref(event))
        self.x.XSync(self.display, 0)

    def focus(self, window: int) -> bool:
        for attempt in range(20):
            if self.active() == window:
                return True
            if attempt % 5 == 0:
                self._activate(window)
            time.sleep(0.05)
        return self.active() == window

    # Compositors honour this property; without one, the window just stays visible.
    @_locked
    def is_transparent(self, window: int) -> bool:
        return self._property(window, "_NET_WM_WINDOW_OPACITY") == [0]

    @_locked
    def set_transparent(self, window: int, on: bool) -> None:
        opacity = self._atom("_NET_WM_WINDOW_OPACITY")
        if on:
            self.x.XChangeProperty(self.display, window, opacity, XA_CARDINAL, 32, 0, byref(c_ulong(0)), 1)
        else:
            self.x.XDeleteProperty(self.display, window, opacity)
        self.x.XSync(self.display, 0)

    @property
    def can_type(self) -> bool:
        return self._xtst is not None

    @_locked
    def key(self, code: int, down: bool) -> None:
        self._xtst.XTestFakeKeyEvent(self.display, code + EVDEV_OFFSET, down, 0)
        self.x.XSync(self.display, 0)

    @_locked
    def idle_seconds(self) -> float | None:
        info = ScreenSaverInfo()
        if not self._xss or not self._xss.XScreenSaverQueryInfo(self.display, self.root, byref(info)):
            return None
        return info.idle / 1000

    @_locked
    def suspend_screensaver(self, on: bool) -> None:
        if self._xss:
            self._xss.XScreenSaverSuspend(self.display, on)
            self.x.XSync(self.display, 0)


def hotkey_loop(number: int, on_press: Callable[[], None], ready: threading.Event) -> bool:
    """Blocks, calling on_press at each press of F<number>; False if another app owns it."""
    conn = X11()  # its own connection: XNextEvent blocks
    code = conn.x.XKeysymToKeycode(conn.display, XK_F1 + number - 1)
    before = _errors
    for locks in LOCKS:
        conn.x.XGrabKey(conn.display, code, locks, conn.root, 0, 1, 1)
    conn.x.XSync(conn.display, 0)
    if not code or _errors != before:
        return False
    ready.set()
    event = XEvent()
    while True:
        conn.x.XNextEvent(conn.display, byref(event))
        if event.type == KEY_PRESS:
            on_press()
