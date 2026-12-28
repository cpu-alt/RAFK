"""Linux backend. Roblox runs there through Sober (https://sober.vinegarhq.org).

Windows and focus: the compositor's own protocol where it exists (Sway, Hyprland, niri…),
X11 everywhere else, which on GNOME and KDE Wayland means Sober must run through XWayland.
"""
import fcntl
import functools
import logging
import os
import re
import shutil
import struct
import subprocess
import threading
import time
from collections.abc import Callable
from pathlib import Path

from . import unix, x11
from .unix import spawn
from .wayland import Wayland

log = logging.getLogger(__name__)

SOBER = "org.vinegarhq.Sober"
X11_ONLY = ["--nosocket=wayland", "--socket=x11"]
PROCESS_NAMES = ["sober"]
HELPER_PROCESSES = True  # several processes for one window: one without a window isn't a ghost
DATA_DIR = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "rafk"
LOG_DIR = Path.home() / ".var/app" / SOBER / "data/sober/sober_logs"

# Kernel key codes: physical positions, whatever the keyboard layout.
KEYS = {"space": 57, "w": 17, "a": 30, "s": 31, "d": 32, "i": 23, "o": 24, "left": 105, "right": 106}

# Stands for "a native Wayland window", which X11 can neither name nor focus.
WAYLAND_WINDOW = -1

UINPUT = "/dev/uinput"
UI_SET_EVBIT, UI_SET_KEYBIT, UI_DEV_CREATE = 0x40045564, 0x40045565, 0x5501
EV_SYN, EV_KEY, BUS_VIRTUAL = 0, 1, 6


def _try(factory: Callable):
    try:
        return factory()
    except OSError as exc:
        log.debug("%s : %s", factory.__name__, exc)
        return None


@functools.cache
def _wayland() -> Wayland | None:
    return _try(Wayland)


@functools.cache
def _x11() -> x11.X11 | None:
    return _try(x11.X11)


def _windows():
    """What lists and focuses windows here: Wayland, X11 or None."""
    wl = _wayland()
    return wl if wl and wl.has_windows else _x11()


def _through_xwayland() -> bool:
    return _wayland() is not None and _windows() is _x11() is not None


def _on_gnome() -> bool:
    return "GNOME" in os.environ.get("XDG_CURRENT_DESKTOP", "").upper()


# --- Windows -----------------------------------------------------------------


_window_pids: dict[int, int] = {}


def game_windows(names: list[str]) -> list[tuple[int, int, str]]:
    wanted = {n.lower() for n in names}
    found = []
    for window, wm_class, title, pid in _windows().windows() if _windows() else []:
        if not any(n in wm_class.lower() for n in wanted):
            continue
        # Flatpak apps can report their pid inside the sandbox, or none: find the real one, once.
        pid = _window_pids.get(window, pid)
        if process_name(pid).lower() not in wanted:
            pid = min((p for p, name in list_processes() if name.lower() in wanted), default=0)
        _window_pids[window] = pid
        found.append((window, pid, title or "Sober"))
    return found


_last_focused = 0


def foreground_window() -> int:
    windows = _windows()
    active = windows.active() if windows else 0
    if _through_xwayland() and not windows.exists(active):  # GNOME says 0, KDE a placeholder
        return WAYLAND_WINDOW
    return active


def is_window(window: int) -> bool:
    return window == WAYLAND_WINDOW or bool(window and _windows() and _windows().exists(window))


def is_minimized(window: int) -> bool:
    return bool(_windows()) and _windows().is_minimized(window)


def minimize_window(window: int) -> None:
    if _windows():
        _windows().minimize(window)


def focus_window(window: int) -> bool:
    global _last_focused
    if not _windows():
        return False
    if window == WAYLAND_WINDOW:
        # Can't be focused from X11, but minimizing Roblox makes the desktop go back to it.
        _windows().minimize(_last_focused)
        return True
    _last_focused = window
    return _windows().focus(window)


def is_hung(_window: int) -> bool:
    return False  # no reliable sign of it: a frozen Roblox ends up as a disconnect


def can_hide() -> bool:
    return _windows() is not None and _windows() is _x11()


def is_layered(window: int) -> bool:
    return can_hide() and _x11().is_transparent(window)


def set_invisible(window: int, invisible: bool) -> None:
    if can_hide():
        _x11().set_transparent(window, invisible)


# --- Processes ---------------------------------------------------------------


def list_processes() -> list[tuple[int, str]]:
    return [(int(pid), process_name(int(pid))) for pid in os.listdir("/proc") if pid.isdigit()]


def process_name(pid: int) -> str:
    """"" if the process is gone."""
    try:
        with open(f"/proc/{pid}/comm") as f:
            return f.read().strip()
    except OSError:
        return ""


def terminate_process(pid: int) -> bool:
    if pid > 0:
        return unix.terminate_process(pid)
    if not shutil.which("flatpak"):
        return False
    return subprocess.run(["flatpak", "kill", SOBER], capture_output=True).returncode == 0


def _sober_installed() -> bool:
    return bool(shutil.which("flatpak")) and subprocess.run(["flatpak", "info", SOBER], capture_output=True).returncode == 0


def launch(uri: str) -> None:
    if _sober_installed():
        spawn("flatpak", "run", *(X11_ONLY if _through_xwayland() else []), SOBER, "--", uri)
    else:
        spawn("xdg-open", uri)


# --- Input -------------------------------------------------------------------


class Uinput:
    """A virtual keyboard in the kernel: works on every desktop, but needs write
    access to /dev/uinput. Raises OSError without it."""

    def __init__(self):
        self._fd = os.open(UINPUT, os.O_WRONLY | os.O_NONBLOCK)
        fcntl.ioctl(self._fd, UI_SET_EVBIT, EV_KEY)
        for code in range(1, 128):  # a full set, or the desktop doesn't see a keyboard
            fcntl.ioctl(self._fd, UI_SET_KEYBIT, code)
        os.write(self._fd, struct.pack("80sHHHHI256i", b"RAFK keyboard", BUS_VIRTUAL, 1, 1, 1, 0, *[0] * 256))
        fcntl.ioctl(self._fd, UI_DEV_CREATE)
        time.sleep(1)  # time for the desktop to plug it in

    def key(self, code: int, down: bool) -> None:
        os.write(self._fd, struct.pack("@llHHi", 0, 0, EV_KEY, code, down) + struct.pack("@llHHi", 0, 0, EV_SYN, 0, 0))


@functools.cache
def _keyboard():
    """The best way to press keys here, None if there is none."""
    wl, x = _wayland(), _x11()
    if _windows() is wl and wl and wl.can_type:
        return wl
    if wl and (device := _try(Uinput)):  # XTEST under Wayland can pop up a permission dialog
        return device
    if x and x.can_type:
        return x
    return _try(Uinput)


def press_key(name: str, hold: float = 0.1) -> None:
    keyboard, code = _keyboard(), KEYS[name.lower()]
    if not keyboard:
        raise RuntimeError("aucun moyen d'envoyer des touches (voir rafk --list)")
    keyboard.key(code, True)
    try:
        time.sleep(hold)
    finally:
        keyboard.key(code, False)


_gnome_input_at = 0.0
_gnome_checked = float("-inf")


def _gnome_idle() -> float | None:
    """GNOME only tells through D-Bus; asked every 3 s at most, it costs a process."""
    global _gnome_input_at, _gnome_checked
    now = time.monotonic()
    if now - _gnome_checked > 3:
        monitor = "org.gnome.Mutter.IdleMonitor"
        try:
            out = subprocess.run(
                ["gdbus", "call", "--session", "--dest", monitor, "--object-path", "/org/gnome/Mutter/IdleMonitor/Core",
                 "--method", f"{monitor}.GetIdletime"],
                capture_output=True, text=True, timeout=5,
            ).stdout
        except (OSError, subprocess.TimeoutExpired):
            return None
        match = re.search(r"uint64 (\d+)", out)
        if not match:
            return None
        _gnome_checked, _gnome_input_at = now, now - int(match[1]) / 1000
    return now - _gnome_input_at


def idle_seconds() -> float:
    wl, x = _wayland(), _x11()
    if wl:
        idle = wl.idle_seconds()
        if idle is None and _on_gnome():
            idle = _gnome_idle()
    else:
        idle = x.idle_seconds() if x else None
    # Unknown counts as away: acting on time matters more than never disturbing.
    return float("inf") if idle is None else idle


def hotkey_loop(number: int, on_press: Callable[[], None], ready: threading.Event) -> bool:
    if _wayland() or not _x11():  # Wayland lets no app listen to the whole keyboard
        return False
    return x11.hotkey_loop(number, on_press, ready)


# --- Power & diagnostics -----------------------------------------------------

_awake: list[subprocess.Popen] = []


def prevent_sleep(enabled: bool) -> None:
    """Also keeps the screen from locking: a locked session doesn't deliver keys to Roblox."""
    if not _wayland() and _x11():
        _x11().suspend_screensaver(enabled)
    if not enabled:
        while _awake:
            _awake.pop().terminate()
        return
    # These tools hold the lock while their command runs: ours ends with RAFK, whatever happens.
    until_we_exit = ["sh", "-c", f"while kill -0 {os.getpid()} 2>/dev/null; do sleep 5; done"]
    for tool in (
        ["systemd-inhibit", "--what=idle:sleep", "--who=RAFK", "--why=Keeping Roblox alive"],
        ["gnome-session-inhibit", "--inhibit", "idle:suspend", "--reason", "Keeping Roblox alive"] if _on_gnome() else [],
        ["kde-inhibit", "--power", "--screenSaver"] if "KDE" in os.environ.get("XDG_CURRENT_DESKTOP", "") else [],
    ):
        if tool and shutil.which(tool[0]) and (process := spawn(*tool, *until_we_exit)):
            _awake.append(process)


def problems(prompt: bool = False) -> list[str]:
    """What stops RAFK from working here."""
    if not _windows():
        return ["Aucune session graphique trouvée (ni WAYLAND_DISPLAY, ni DISPLAY utilisable)"]
    found = []
    if _through_xwayland() and any(name in PROCESS_NAMES for _, name in list_processes()) and not game_windows(PROCESS_NAMES):
        found.append(
            "Sober tourne, mais sa fenêtre est invisible pour RAFK : soit il démarre, soit il est en Wayland natif, "
            "que ce bureau cache aux autres applications. Dans ce cas, une seule fois : "
            f"flatpak override --user {' '.join(X11_ONLY)} {SOBER}, puis relance Sober"
        )
    if not _keyboard():
        found.append(
            "Aucun moyen d'envoyer des touches : installe libXtst, ou donne accès à /dev/uinput (voir le README)"
        )
    return found
