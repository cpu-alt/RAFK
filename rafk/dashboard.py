"""Local dashboard: a small web page served on 127.0.0.1, opened as an app window."""
import collections
import json
import logging
import os
import shutil
import socketserver
import subprocess
import sys
import threading
import time
import urllib.request
import webbrowser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from . import __version__
from .system import api

log = logging.getLogger(__name__)

HERE = Path(__file__).parent
FILES = {"/": ("dashboard.html", "text/html; charset=utf-8"), "/icon.ico": ("rafk.ico", "image/x-icon")}
# Header the page sends on every POST: a foreign website can't add it without a CORS
# preflight, which this server never answers, so it can't pause or quit RAFK.
CSRF_HEADER = "X-RAFK"


class LogBuffer(logging.Handler):
    """Keeps the last log lines for the dashboard's journal."""

    def __init__(self, size: int = 30):
        super().__init__(logging.INFO)
        self.lines: collections.deque[dict] = collections.deque(maxlen=size)
        self._seq = 0

    def emit(self, record: logging.LogRecord) -> None:
        self._seq += 1
        self.lines.append({"id": self._seq, "t": record.created, "level": record.levelname, "msg": record.getMessage()})


class _Server(ThreadingHTTPServer):
    def server_bind(self) -> None:
        # HTTPServer's own version looks up the machine's name, which can hang for 30 s on a Mac.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


class Dashboard:
    def __init__(self, app, port: int):
        self.app = app
        self.server = _Server(("127.0.0.1", port), _make_handler(self))  # OSError if port taken
        self.port = self.server.server_port
        self.url = f"http://127.0.0.1:{self.port}/"
        self.logs = LogBuffer()
        logging.getLogger().addHandler(self.logs)

    def start(self) -> None:
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        log.info("Tableau de bord : %s", self.url)

    def stop(self) -> None:
        logging.getLogger().removeHandler(self.logs)
        self.server.shutdown()
        self.server.server_close()

    def open(self) -> None:
        open_app_window(self.url)

    def state(self) -> dict:
        return {"version": __version__, "platform": sys.platform, **self.app.snapshot(), "log": list(self.logs.lines)}

    def act(self, action: str) -> bool:
        if action == "pause":
            self.app.toggle_pause()
        elif action == "nudge":
            self.app.request_nudge()
        elif action == "stealth":
            self.app.cfg.stealth = not self.app.cfg.stealth
            log.info("Mode invisible %s", "activé" if self.app.cfg.stealth else "désactivé")
        elif action == "quit":
            self.app.stopping.set()
        else:
            return False
        return True


def _make_handler(dash: Dashboard):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args) -> None:  # silence per-request logging
            pass

        def _host_ok(self) -> bool:
            # Blocks DNS-rebinding: a foreign site resolving its name to 127.0.0.1.
            return self.headers.get("Host") in {f"127.0.0.1:{dash.port}", f"localhost:{dash.port}"}

        def _send(self, code: int, body: bytes, ctype: str) -> None:
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def _json(self, data: dict) -> None:
            self._send(200, json.dumps(data).encode(), "application/json")

        def do_GET(self) -> None:
            if not self._host_ok():
                return self._send(403, b"", "text/plain")
            if self.path == "/api/state":
                return self._json(dash.state())
            path = self.path.split("?")[0]  # ?v=N only busts the browser's favicon cache
            if path in FILES:
                name, ctype = FILES[path]
                return self._send(200, (HERE / name).read_bytes(), ctype)
            self._send(404, b"", "text/plain")

        def do_POST(self) -> None:
            if not self._host_ok() or self.headers.get(CSRF_HEADER) != "1":
                return self._send(403, b"", "text/plain")
            if not (self.path.startswith("/api/") and dash.act(self.path[5:])):
                return self._send(404, b"", "text/plain")
            self._json(dash.state())

    return Handler


def already_running(port: int) -> bool:
    """True if a RAFK dashboard already answers on this port."""
    req = urllib.request.Request(f"http://127.0.0.1:{port}/api/state")
    try:
        with urllib.request.urlopen(req, timeout=1) as resp:
            return "version" in json.load(resp)
    except (OSError, ValueError):
        return False


def send_action(port: int, action: str) -> bool:
    """Ask the RAFK already running on this port to do something."""
    req = urllib.request.Request(f"http://127.0.0.1:{port}/api/{action}", method="POST", headers={CSRF_HEADER: "1"})
    try:
        with urllib.request.urlopen(req, timeout=5):
            return True
    except OSError:
        return False


# Outer size of the dashboard window, in logical pixels: just fits the compact page.
WINDOW_SIZE = (316, 232)


def _dashboard_window() -> int:
    for hwnd in api.enum_windows():
        # App-mode windows are titled with the bare page <title>, tabs get " - Microsoft Edge".
        if api.window_title(hwnd) == "RAFK" and api.window_class(hwnd).startswith("Chrome_WidgetWin"):
            return hwnd
    return 0


def _dock_when_open(timeout: float = 10) -> None:
    # Edge ignores --window-size when it already runs: size and place the window ourselves.
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        hwnd = _dashboard_window()
        if hwnd:
            api.dock_bottom_right(hwnd, *WINDOW_SIZE)
            api.focus_window(hwnd)  # Edge opens it behind other windows when RAFK isn't foreground
            return
        time.sleep(0.1)


# Browsers with an app mode, which shows the page as a small window of its own.
MAC_BROWSERS = ("Google Chrome", "Microsoft Edge", "Brave Browser", "Chromium")
LINUX_BROWSERS = ("google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge", "brave-browser", "brave")


def _app_mode_command(url: str) -> list[str]:
    args = [f"--app={url}", "--window-size={},{}".format(*WINDOW_SIZE)]
    if sys.platform == "darwin":
        for name in MAC_BROWSERS:
            if Path("/Applications", f"{name}.app").exists():
                return ["open", "-na", name, "--args", *args]
        return []
    browser = next(filter(None, map(shutil.which, LINUX_BROWSERS)), None)
    return [browser, *args] if browser else []


def open_app_window(url: str) -> None:
    """A small panel of its own if a browser with an app mode is installed, else a tab."""
    if sys.platform == "win32":
        return _open_edge(url)
    command = _app_mode_command(url)
    if command:
        subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    else:
        webbrowser.open(url)


def _open_edge(url: str) -> None:
    """Edge in app mode, docked above the clock. An already open dashboard window is
    brought back instead of opening another."""
    hwnd = _dashboard_window()
    if hwnd:
        api.focus_window(hwnd)
        return
    for base in (os.environ.get("ProgramFiles(x86)"), os.environ.get("ProgramFiles")):
        edge = Path(base or "", "Microsoft", "Edge", "Application", "msedge.exe")
        if base and edge.exists():
            subprocess.Popen([str(edge), f"--app={url}"])
            threading.Thread(target=_dock_when_open, daemon=True).start()
            return
    webbrowser.open(url)
