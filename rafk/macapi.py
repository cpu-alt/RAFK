"""macOS backend, pure ctypes. A window id is the pid of its app: focus, hiding and
hangs are per-application on a Mac, and Roblox has one game window per process.

Sending keys and focusing need the Accessibility permission, granted to whatever
runs RAFK (usually Terminal).
"""
import ctypes
import functools
import os
import subprocess
import threading
import time
from collections.abc import Callable, Iterator
from ctypes import POINTER, byref, c_bool, c_double, c_float, c_int, c_int64, c_long, c_uint16, c_uint32, c_uint64, c_void_p
from pathlib import Path

from .unix import spawn, terminate_process  # noqa: F401 (terminate_process is part of the backend)

_FRAMEWORKS = "/System/Library/Frameworks/{0}.framework/{0}"
cf = ctypes.CDLL(_FRAMEWORKS.format("CoreFoundation"))
cg = ctypes.CDLL(_FRAMEWORKS.format("ApplicationServices"))  # CoreGraphics + Accessibility
libproc = ctypes.CDLL("/usr/lib/libproc.dylib")

PROCESS_NAMES = ["RobloxPlayer"]
HELPER_PROCESSES = False
DATA_DIR = Path.home() / "Library/Application Support/RAFK"
LOG_DIR = Path.home() / "Library/Logs/Roblox"

# Virtual key codes: physical positions, whatever the keyboard layout.
KEYS = {"space": 49, "w": 13, "a": 0, "s": 1, "d": 2, "i": 34, "o": 31, "left": 123, "right": 124}
F_KEYS = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90]

UTF8 = 0x08000100
CF_INT64 = 4
LIST_NO_DESKTOP = 16
ARROW_FLAGS = 0x200000 | 0x800000  # "numeric pad" and "fn", as a real keyboard marks its arrows
HID_EVENT_TAP = 0
HID_STATE = 1
ANY_INPUT = 0xFFFFFFFF
AX_CANNOT_COMPLETE = -25204
MIN_GAME_SIZE = 200


class CGRect(ctypes.Structure):
    _fields_ = [("x", c_double), ("y", c_double), ("w", c_double), ("h", c_double)]


def _declare(lib, name: str, restype, *argtypes) -> None:
    func = getattr(lib, name)
    func.restype, func.argtypes = restype, argtypes


_declare(cf, "CFStringCreateWithCString", c_void_p, c_void_p, ctypes.c_char_p, c_uint32)
_declare(cf, "CFArrayGetCount", c_long, c_void_p)
_declare(cf, "CFArrayGetValueAtIndex", c_void_p, c_void_p, c_long)
_declare(cf, "CFDictionaryGetValue", c_void_p, c_void_p, c_void_p)
_declare(cf, "CFDictionaryCreate", c_void_p, c_void_p, c_void_p, c_void_p, c_long, c_void_p, c_void_p)
_declare(cf, "CFNumberGetValue", c_bool, c_void_p, c_long, c_void_p)
_declare(cf, "CFBooleanGetValue", c_bool, c_void_p)
_declare(cf, "CFRelease", None, c_void_p)
_declare(cg, "CGWindowListCopyWindowInfo", c_void_p, c_uint32, c_uint32)
_declare(cg, "CGRectMakeWithDictionaryRepresentation", c_bool, c_void_p, POINTER(CGRect))
_declare(cg, "CGEventCreateKeyboardEvent", c_void_p, c_void_p, c_uint16, c_bool)
_declare(cg, "CGEventPost", None, c_uint32, c_void_p)
_declare(cg, "CGEventSetFlags", None, c_void_p, c_uint64)
_declare(cg, "CGEventSourceSecondsSinceLastEventType", c_double, c_int, c_uint32)
_declare(cg, "CGEventSourceKeyState", c_bool, c_int, c_uint16)
_declare(cg, "AXIsProcessTrustedWithOptions", c_bool, c_void_p)
_declare(cg, "AXUIElementCreateApplication", c_void_p, c_int)
_declare(cg, "AXUIElementSetMessagingTimeout", c_int, c_void_p, c_float)
_declare(cg, "AXUIElementCopyAttributeValue", c_int, c_void_p, c_void_p, POINTER(c_void_p))
_declare(cg, "AXUIElementSetAttributeValue", c_int, c_void_p, c_void_p, c_void_p)
# Deprecated for years but the only calls that tell and change the active app at once, from
# any program: the Accessibility way delivers the next keys late (measured, macOS 15).
_declare(cg, "GetFrontProcess", c_int, c_void_p)
_declare(cg, "SetFrontProcess", c_int, c_void_p)
_declare(cg, "GetProcessPID", c_int, c_void_p, POINTER(c_int))
_declare(cg, "GetProcessForPID", c_int, c_int, c_void_p)
_declare(cg, "TransformProcessType", c_int, c_void_p, c_uint32)
_declare(libproc, "proc_listallpids", c_int, c_void_p, c_int)
_declare(libproc, "proc_name", c_int, c_int, c_void_p, c_uint32)

CF_TRUE = c_void_p.in_dll(cf, "kCFBooleanTrue")
CF_FALSE = c_void_p.in_dll(cf, "kCFBooleanFalse")
KEY_CALLBACKS = byref(c_void_p.in_dll(cf, "kCFTypeDictionaryKeyCallBacks"))


@functools.cache
def _str(text: str) -> int:
    """A CFString, kept for the life of the process."""
    return cf.CFStringCreateWithCString(None, text.encode(), UTF8)


# --- Windows -----------------------------------------------------------------


ProcessSerial = c_uint32 * 2
CURRENT_PROCESS, BACKGROUND_APP = ProcessSerial(0, 2), 4
# The calls below make macOS see RAFK as an app: without this, its icon bounces in the Dock.
cg.TransformProcessType(CURRENT_PROCESS, BACKGROUND_APP)


def _windows() -> Iterator[tuple[int, CGRect]]:
    """(owner pid, bounds) of normal app windows, hidden ones included."""
    info = cg.CGWindowListCopyWindowInfo(LIST_NO_DESKTOP, 0)
    if not info:
        return
    try:
        for i in range(cf.CFArrayGetCount(info)):
            window = cf.CFArrayGetValueAtIndex(info, i)
            pid, layer, rect = c_int64(), c_int64(), CGRect()
            cf.CFNumberGetValue(cf.CFDictionaryGetValue(window, _str("kCGWindowOwnerPID")), CF_INT64, byref(pid))
            cf.CFNumberGetValue(cf.CFDictionaryGetValue(window, _str("kCGWindowLayer")), CF_INT64, byref(layer))
            cg.CGRectMakeWithDictionaryRepresentation(cf.CFDictionaryGetValue(window, _str("kCGWindowBounds")), byref(rect))
            if layer.value == 0:  # menus, the Dock and overlays live on other layers
                yield pid.value, rect
    finally:
        cf.CFRelease(info)


def game_windows(names: list[str]) -> list[tuple[int, int, str]]:
    wanted = {n.lower() for n in names}
    owners = {pid for pid, r in _windows() if min(r.w, r.h) >= MIN_GAME_SIZE}
    return [(pid, pid, "Roblox") for pid in sorted(owners) if process_name(pid).lower() in wanted]


def foreground_window() -> int:
    # Not the topmost window: it can belong to an inactive app. Not NSWorkspace either: its
    # answer goes stale in a program without an AppKit run loop.
    serial, pid = ProcessSerial(), c_int()
    if cg.GetFrontProcess(serial) or cg.GetProcessPID(serial, byref(pid)):
        return 0
    return pid.value


def is_window(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except PermissionError:
        return True
    except OSError:
        return False
    return pid > 0


def _ax_get(element: int, attribute: str) -> tuple[int, int | None]:
    """(error code, value to release)."""
    value = c_void_p()
    error = cg.AXUIElementCopyAttributeValue(element, _str(attribute), byref(value))
    return error, value.value


def _ax_flag(element: int, attribute: str) -> bool:
    _, value = _ax_get(element, attribute)
    if not value:
        return False
    try:
        return cf.CFBooleanGetValue(value)
    finally:
        cf.CFRelease(value)


def _with_app(func: Callable) -> Callable:
    """Calls func(accessibility element of the pid, …) and frees the element."""

    @functools.wraps(func)
    def wrapper(pid: int, *args):
        app = cg.AXUIElementCreateApplication(pid)
        if not app:
            return False
        try:
            cg.AXUIElementSetMessagingTimeout(app, 1.0)
            return func(app, pid, *args)
        finally:
            cf.CFRelease(app)

    return wrapper


def _docked(app: int, restore: bool = False) -> bool:
    """True if every window of the app is minimized in the Dock; `restore` brings them back."""
    _, windows = _ax_get(app, "AXWindows")
    if not windows:
        return False
    try:
        refs = [cf.CFArrayGetValueAtIndex(windows, i) for i in range(cf.CFArrayGetCount(windows))]
        docked = bool(refs) and all(_ax_flag(w, "AXMinimized") for w in refs)
        if docked and restore:
            for w in refs:
                cg.AXUIElementSetAttributeValue(w, _str("AXMinimized"), CF_FALSE)
        return docked
    finally:
        cf.CFRelease(windows)


@_with_app
def is_minimized(app: int, _pid: int) -> bool:
    return _ax_flag(app, "AXHidden") or _docked(app)


@_with_app
def minimize_window(app: int, _pid: int) -> None:
    # Hiding (⌘H) rather than minimizing: no animation, and the previous app comes back.
    cg.AXUIElementSetAttributeValue(app, _str("AXHidden"), CF_TRUE)


@_with_app
def focus_window(app: int, pid: int) -> bool:
    if _ax_flag(app, "AXHidden"):
        cg.AXUIElementSetAttributeValue(app, _str("AXHidden"), CF_FALSE)
    _docked(app, restore=True)
    serial = ProcessSerial()
    known = cg.GetProcessForPID(pid, serial) == 0
    for attempt in range(20):  # a full-screen Roblox lives on its own Space: sliding there takes a while
        if foreground_window() == pid:
            return True
        if known and attempt % 5 < 4:
            cg.SetFrontProcess(serial)
        else:
            cg.AXUIElementSetAttributeValue(app, _str("AXFrontmost"), CF_TRUE)
        time.sleep(0.1)
    return foreground_window() == pid


_answered: set[int] = set()  # pids that replied to Accessibility at least once


@_with_app
def is_hung(app: int, pid: int) -> bool:
    error, value = _ax_get(app, "AXHidden")
    if value:
        cf.CFRelease(value)
    if error != AX_CANNOT_COMPLETE:
        _answered.add(pid)
        return False
    return pid in _answered  # an app that never replies isn't proof of a hang


def can_hide() -> bool:
    return False  # macOS has no way to make another app's window transparent


def is_layered(_pid: int) -> bool:
    return False


def set_invisible(_pid: int, _invisible: bool) -> None:
    pass


# --- Processes ---------------------------------------------------------------


def list_processes() -> list[tuple[int, str]]:
    pids = (c_int * 8192)()
    count = libproc.proc_listallpids(pids, ctypes.sizeof(pids))
    return [(pid, process_name(pid)) for pid in pids[: max(count, 0)]]


def process_name(pid: int) -> str:
    """"" if the process is gone."""
    name = ctypes.create_string_buffer(256)
    libproc.proc_name(pid, name, len(name))
    return name.value.decode(errors="replace")


def launch(uri: str) -> None:
    subprocess.run(["open", uri], check=True, capture_output=True)


# --- Input -------------------------------------------------------------------


def _post_key(code: int, down: bool) -> None:
    event = cg.CGEventCreateKeyboardEvent(None, code, down)
    if code in (KEYS["left"], KEYS["right"]):
        cg.CGEventSetFlags(event, ARROW_FLAGS)
    cg.CGEventPost(HID_EVENT_TAP, event)
    cf.CFRelease(event)


def press_key(name: str, hold: float = 0.1) -> None:
    code = KEYS[name.lower()]
    _post_key(code, True)
    try:
        time.sleep(hold)
    finally:
        _post_key(code, False)


def idle_seconds() -> float:
    return cg.CGEventSourceSecondsSinceLastEventType(HID_STATE, ANY_INPUT)


def hotkey_loop(number: int, on_press: Callable[[], None], ready: threading.Event) -> bool:
    """Calls on_press at each press of F<number>; returns False if unavailable."""
    if number > len(F_KEYS):
        return False
    ready.set()
    # shortcut: polled 20×/s, a tap shorter than 50 ms can be missed; a real listener needs an AppKit main loop
    was_down = False
    while True:
        down = cg.CGEventSourceKeyState(HID_STATE, F_KEYS[number - 1])
        if down and not was_down:
            on_press()
        was_down = down
        time.sleep(0.05)


# --- Power & diagnostics -----------------------------------------------------

_awake: subprocess.Popen | None = None


def prevent_sleep(enabled: bool) -> None:
    global _awake
    if enabled and not _awake:
        # Display too: a locked Mac doesn't deliver keys to Roblox. -w: ends with us, whatever happens.
        _awake = spawn("caffeinate", "-di", "-w", str(os.getpid()))
    elif not enabled and _awake:
        _awake.terminate()
        _awake = None


def problems(prompt: bool = False) -> list[str]:
    """What stops RAFK from working here; `prompt` lets macOS show its permission dialog."""
    keys, values = (c_void_p * 1)(_str("AXTrustedCheckOptionPrompt")), (c_void_p * 1)(CF_TRUE.value if prompt else CF_FALSE.value)
    options = cf.CFDictionaryCreate(None, keys, values, 1, KEY_CALLBACKS, None)
    try:
        trusted = cg.AXIsProcessTrustedWithOptions(options)
    finally:
        cf.CFRelease(options)
    if trusted:
        return []
    return [
        "RAFK n'a pas le droit d'envoyer des touches : Réglages Système > Confidentialité et sécurité > "
        "Accessibilité, active l'application qui lance RAFK (Terminal), puis relance RAFK"
    ]
