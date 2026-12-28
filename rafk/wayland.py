"""A tiny Wayland client: just the wire protocol and the four extensions RAFK needs.

- zwlr_foreign_toplevel_manager_v1: list and focus windows (Sway, Hyprland, niri, labwc…)
- zwp_virtual_keyboard_v1: press keys, no special permission
- ext_idle_notifier_v1: is the user at the computer (KDE has this one too)
GNOME offers none of them.
"""
import logging
import os
import socket
import struct
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass

log = logging.getLogger(__name__)

TOPLEVELS, KEYBOARDS, IDLE, SEAT = (
    "zwlr_foreign_toplevel_manager_v1", "zwp_virtual_keyboard_manager_v1", "ext_idle_notifier_v1", "wl_seat",
)
VERSIONS = {TOPLEVELS: 3, KEYBOARDS: 1, IDLE: 2, SEAT: 1}
STATE_MINIMIZED, STATE_ACTIVATED = 1, 2
IDLE_MS = 1000
# Nobody types for this long without a one-second pause: the compositor is holding the
# idle signal back, because an app (a game, a video) asked it to keep the screen on.
NEVER_IDLE_SECONDS = 300
KEYMAP = b"""xkb_keymap {
xkb_keycodes { include "evdev+aliases(qwerty)" };
xkb_types { include "complete" };
xkb_compat { include "complete" };
xkb_symbols { include "pc+us+inet(evdev)" };
};\0"""


@dataclass
class Toplevel:
    handle: int
    title: str = ""
    app_id: str = ""
    states: tuple[int, ...] = ()


def _string(text: str) -> bytes:
    raw = text.encode() + b"\0"
    return struct.pack("=I", len(raw)) + raw + b"\0" * (-len(raw) % 4)


def _read_string(body: bytes) -> str:
    size = struct.unpack_from("=I", body)[0]
    return body[4 : 4 + max(size - 1, 0)].decode(errors="replace")


class Wayland:
    """One connection to the compositor. Raises OSError if there is none."""

    def __init__(self):
        name = os.environ.get("WAYLAND_DISPLAY")
        if not name:
            raise OSError("no Wayland compositor")
        self._sock = socket.socket(socket.AF_UNIX)
        self._sock.settimeout(5)
        self._sock.connect(os.path.join(os.environ.get("XDG_RUNTIME_DIR", ""), name))
        self._sock.settimeout(None)
        self._lock = threading.RLock()
        self._last_id = 1
        self._handlers: dict[int, Callable[[int, bytes], None]] = {1: self._on_display}
        self._globals: dict[str, tuple[int, int]] = {}
        self._bound: dict[str, int] = {}
        self._keyboard = 0
        self._last_window = 0
        self.toplevels: dict[int, Toplevel] = {}
        self._idle_since: float | None = None
        self._active_since = time.monotonic()
        threading.Thread(target=self._read, daemon=True).start()

        self._registry = self._new(self._on_registry)
        self._send(1, 1, struct.pack("=I", self._registry))
        self._roundtrip()
        self._bind(SEAT)
        if SEAT in self._bound:
            self._setup_idle()
            self._bind(KEYBOARDS)
            self._bind(TOPLEVELS, self._on_toplevel_manager)
        self._roundtrip()  # the windows…
        self._roundtrip()  # …then their details

    # --- wire ---------------------------------------------------------------

    def _new(self, handler: Callable[[int, bytes], None] = lambda op, body: None) -> int:
        with self._lock:
            self._last_id += 1
            self._handlers[self._last_id] = handler
            return self._last_id

    def _send(self, target: int, opcode: int, body: bytes = b"", fds: tuple[int, ...] = ()) -> None:
        message = struct.pack("=II", target, (8 + len(body)) << 16 | opcode) + body
        with self._lock:
            if fds:
                socket.send_fds(self._sock, [message], fds)
            else:
                self._sock.sendall(message)

    def _read(self) -> None:
        buffer = b""
        try:
            while chunk := self._sock.recv(65536):
                buffer += chunk
                while len(buffer) >= 8:
                    target, word = struct.unpack_from("=II", buffer)
                    size = word >> 16
                    if len(buffer) < size:
                        break
                    if handler := self._handlers.get(target):
                        handler(word & 0xFFFF, buffer[8:size])
                    buffer = buffer[size:]
        except OSError:
            pass
        log.warning("Connexion à Wayland perdue")

    def _roundtrip(self) -> None:
        done = threading.Event()
        callback = self._new(lambda op, body: done.set())
        self._send(1, 0, struct.pack("=I", callback))
        if not done.wait(5):
            raise OSError("the Wayland compositor does not answer")

    def _on_display(self, opcode: int, body: bytes) -> None:
        if opcode == 0:
            log.error("Erreur Wayland : %s", _read_string(body[8:]))
        elif opcode == 1:  # an id we may forget
            self._handlers.pop(struct.unpack("=I", body)[0], None)

    def _on_registry(self, opcode: int, body: bytes) -> None:
        if opcode == 0:
            name = struct.unpack_from("=I", body)[0]
            self._globals.setdefault(_read_string(body[4:]), (name, struct.unpack("=I", body[-4:])[0]))

    def _bind(self, interface: str, handler: Callable[[int, bytes], None] = lambda op, body: None) -> int:
        """Version bound, 0 if the compositor doesn't offer this interface."""
        if interface not in self._globals:
            return 0
        name, offered = self._globals[interface]
        version = min(offered, VERSIONS[interface])
        self._bound[interface] = new = self._new(handler)
        self._send(self._registry, 0, struct.pack("=I", name) + _string(interface) + struct.pack("=II", version, new))
        return version

    # --- windows ------------------------------------------------------------

    @property
    def has_windows(self) -> bool:
        return TOPLEVELS in self._bound

    def _on_toplevel_manager(self, opcode: int, body: bytes) -> None:
        if opcode != 0:
            return
        handle = struct.unpack("=I", body)[0]
        self._last_window += 1  # our own numbering: the compositor recycles handles
        number, top = self._last_window, Toplevel(handle)

        def on_event(op: int, data: bytes) -> None:
            if op == 0:
                top.title = _read_string(data)
            elif op == 1:
                top.app_id = _read_string(data)
            elif op == 4:
                top.states = struct.unpack(f"={len(data) // 4}I", data)[1:]
            elif op == 6:
                self.toplevels.pop(number, None)
                self._handlers.pop(handle, None)
                self._send(handle, 7)

        self._handlers[handle] = on_event
        self.toplevels[number] = top

    def windows(self) -> list[tuple[int, str, str, int]]:
        """(window, class, title, 0): this protocol doesn't tell the pid."""
        return [(n, t.app_id, t.title, 0) for n, t in list(self.toplevels.items())]

    def active(self) -> int:
        return next((n for n, t in list(self.toplevels.items()) if STATE_ACTIVATED in t.states), 0)

    def exists(self, window: int) -> bool:
        return window in self.toplevels

    def is_minimized(self, window: int) -> bool:
        top = self.toplevels.get(window)
        return bool(top) and STATE_MINIMIZED in top.states

    def minimize(self, window: int) -> None:
        if top := self.toplevels.get(window):
            self._send(top.handle, 2)

    def focus(self, window: int) -> bool:
        top = self.toplevels.get(window)
        if not top:
            return False
        if self.is_minimized(window):
            self._send(top.handle, 3)
        self._send(top.handle, 4, struct.pack("=I", self._bound[SEAT]))
        for _ in range(20):
            if self.active() == window:
                return True
            time.sleep(0.05)
        return False

    # --- keyboard -----------------------------------------------------------

    @property
    def can_type(self) -> bool:
        return KEYBOARDS in self._bound

    def key(self, code: int, down: bool) -> None:
        if not self._keyboard:
            self._keyboard = self._new()
            self._send(self._bound[KEYBOARDS], 0, struct.pack("=II", self._bound[SEAT], self._keyboard))
            fd = os.memfd_create("rafk-keymap")
            try:
                os.write(fd, KEYMAP)
                self._send(self._keyboard, 0, struct.pack("=II", 1, len(KEYMAP)), (fd,))
            finally:
                os.close(fd)
            self._roundtrip()
        now = time.monotonic_ns() // 1_000_000 & 0xFFFFFFFF
        self._send(self._keyboard, 1, struct.pack("=III", now, code, int(down)))

    # --- idle ---------------------------------------------------------------

    def _setup_idle(self) -> None:
        version = self._bind(IDLE)
        if version:
            # Version 2 can ignore apps that keep the screen on: only real input counts.
            opcode = 2 if version >= 2 else 1
            args = struct.pack("=III", self._new(self._on_idle), IDLE_MS, self._bound[SEAT])
            self._send(self._bound[IDLE], opcode, args)

    def _on_idle(self, opcode: int, _body: bytes) -> None:
        now = time.monotonic()
        if opcode == 0:
            self._idle_since = now - IDLE_MS / 1000
        else:
            self._idle_since, self._active_since = None, now

    def idle_seconds(self) -> float | None:
        """None when the compositor can't tell."""
        now, since = time.monotonic(), self._idle_since
        if since is not None:
            return now - since
        if IDLE not in self._bound or now - self._active_since > NEVER_IDLE_SECONDS:
            return None
        return 0.0
