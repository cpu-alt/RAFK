"""Live check, run by the CI on each OS: real windows, real focus, real keys.

    python tests/live.py          one "Roblox" and one "user" window, driven by RAFK
    LIVE_TERMINAL=foot …          native Wayland windows instead of Tk (X11) ones
    LIVE_USER_TERMINAL=foot …     only the user's window

It takes the focus for about 30 s: don't run it while you use the computer.
"""
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
# Terminal used for the windows instead of Tk: both, or only the user's.
TERMINALS = {"roblox": os.environ.get("LIVE_TERMINAL"), "user": os.environ.get("LIVE_USER_TERMINAL") or os.environ.get("LIVE_TERMINAL")}
KEYSYMS = {"left": "Left", "right": "Right"}


def fake_window(title: str, out: str, x: str) -> None:
    import tkinter as tk

    root = tk.Tk(className=title)
    root.title(title)
    root.geometry(f"420x320+{x}+60")

    def on_key(event) -> None:
        with open(out, "a") as f:
            f.write(event.keysym + "\n")

    root.bind("<Key>", on_key)
    root.mainloop()


def fake_terminal(out: str) -> None:
    import tty

    tty.setraw(0)
    names = {b" ": "space", b"\x1b[D": "Left", b"\x1b[C": "Right"}
    while data := os.read(0, 64):
        with open(out, "a") as f:
            f.write(names.get(data, data.decode(errors="replace")) + "\n")


def main() -> int:
    import logging

    from rafk import hotkeys
    from rafk import roblox as roblox_module
    from rafk.app import AntiAfk
    from rafk.config import from_dict
    from rafk.system import api

    logging.basicConfig(level=logging.INFO, format="      %(message)s")
    folder = Path(tempfile.mkdtemp())
    failures: list[str] = []
    processes: list[subprocess.Popen] = []

    def check(name: str, ok) -> None:
        print(f"{'ok  ' if ok else 'FAIL'}  {name}", flush=True)
        if not ok:
            failures.append(name)

    def wait(condition, timeout: float = 15):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if value := condition():
                return value
            time.sleep(0.1)
        return condition()

    def keys(name: str) -> list[str]:
        file = folder / name
        return file.read_text().split() if file.exists() else []

    def open_window(name: str, title: str, x: int) -> subprocess.Popen:
        me, out = str(Path(__file__).resolve()), str(folder / name)
        if TERMINALS[name]:
            cmd = [TERMINALS[name], "--app-id", title, sys.executable, me, "--terminal", out]
        else:
            cmd = [sys.executable, me, "--window", title, out, str(x)]
        processes.append(subprocess.Popen(cmd))
        return processes[-1]

    linux = sys.platform.startswith("linux")
    try:
        roblox = open_window("roblox", "sober" if linux else "Roblox", 40)
        if linux:  # found by window class; the pid comes from a process named "sober"
            shutil.copy(shutil.which("dash"), folder / "sober")
            processes.append(subprocess.Popen([str(folder / "sober"), "-c", "sleep 300; :"]))
            names = ["sober"]
            find = lambda: api.game_windows(names)  # noqa: E731
        else:
            time.sleep(3)  # on a Mac, Python restarts itself under another name first
            names = [api.process_name(roblox.pid)]
            find = lambda: [w for w in api.game_windows(names) if w[1] == roblox.pid]  # noqa: E731
        print("process name:", names, "| problems:", api.problems())
        game = wait(find)
        check("finds the game window", len(game) == 1)
        if not game:
            return 1
        window = game[0][0]
        check("knows its pid", game[0][1] in {p.pid for p in processes})

        user_window = open_window("user", "user", 520)
        if sys.platform == "darwin":  # programs started from a script don't come to the front there
            time.sleep(3)
            api.focus_window(user_window.pid)
        user = wait(lambda: api.foreground_window() not in (0, window) and api.foreground_window())
        time.sleep(2)
        user = api.foreground_window()
        check(f"sees the user's window in front ({user}, game {window})", user not in (0, window))
        check("no problem reported", not api.problems())

        if sys.platform == "darwin":
            kind = subprocess.run(["lsappinfo", "info", "-only", "ApplicationType", str(os.getpid())], capture_output=True, text=True).stdout
            check(f"no icon in the Dock ({kind.strip()})", "Foreground" not in kind)

        cfg = from_dict({"process_names": names, "actions": ["jump"], "interval_seconds": 4, "jitter_seconds": 0,
                         "user_idle_seconds": 2, "detect_disconnect": False, "pause_hotkey": "F8"})
        app = AntiAfk(cfg)
        # Only our fake window, whatever else has the same process name.
        roblox_module.find_game_windows = lambda _names: [roblox_module.GameWindow(*w) for w in find()]

        app.nudge_once()
        check("the game gets the key", wait(lambda: keys("roblox") == ["space"], 3))
        check("the user's window doesn't", keys("user") == [])
        check("focus goes back to the user", wait(lambda: api.foreground_window() == user, 3))
        check("the game is visible again", not api.is_layered(window))

        api.focus_window(window)
        time.sleep(0.5)
        start = len(keys("roblox"))
        for name in api.KEYS:
            api.press_key(name, 0.05)
            time.sleep(0.05)
        expected = [KEYSYMS.get(k, k) for k in api.KEYS]
        check("every key arrives as expected", wait(lambda: keys("roblox")[start:] == expected, 3))
        if keys("roblox")[start:] != expected:
            print("      got", keys("roblox")[start:])
            for name in ("left", "right", "d"):
                before = len(keys("roblox"))
                api.press_key(name, 0.1)
                time.sleep(1)
                print("      alone:", name, "->", keys("roblox")[before:], "front", api.foreground_window() == window)
        api.focus_window(user)

        api.minimize_window(window)
        if wait(lambda: api.is_minimized(window), 3):
            before = len(keys("roblox"))
            app.nudge_once()
            check("a minimized game gets the key", wait(lambda: len(keys("roblox")) > before, 3))
            check("and is minimized again", wait(lambda: api.is_minimized(window), 3))
        else:
            print("skip  this desktop has no minimized windows")

        time.sleep(3)
        idle = api.idle_seconds()
        check(f"idle time grows ({idle:.1f} s)", 1.5 < idle)
        api.press_key("d")
        if linux and api._through_xwayland():
            print("skip  a key sent to XWayland isn't user input for the desktop")
        else:
            check("idle time drops on input", wait(lambda: api.idle_seconds() < 1.5, 4))

        listener = hotkeys.HotkeyListener("F8", app.toggle_pause)
        listener.start()
        if listener.ready.is_set():
            if sys.platform == "win32":
                api._send_scan(0x42, False, up=False), time.sleep(0.1), api._send_scan(0x42, False, up=True)
            elif sys.platform == "darwin":
                api._post_key(100, True), time.sleep(0.1), api._post_key(100, False)
            else:
                api._keyboard().key(66, True), time.sleep(0.1), api._keyboard().key(66, False)
            check("F8 pauses", wait(app.paused.is_set, 3))
            app.paused.clear()
        else:
            check("no global hotkey: only expected on Wayland", os.environ.get("WAYLAND_DISPLAY"))

        before = app.stats.nudges
        api.prevent_sleep(True)
        threading.Thread(target=app.run, daemon=True).start()
        check("the real loop acts by itself", wait(lambda: app.stats.nudges > before, 20))
        app.stopping.set()
        api.prevent_sleep(False)
    finally:
        for process in processes:
            process.kill()
    print("FAILED: " + ", ".join(failures) if failures else "All good.")
    return 1 if failures else 0


if __name__ == "__main__":
    if sys.argv[1:2] == ["--window"]:
        fake_window(*sys.argv[2:])
    elif sys.argv[1:2] == ["--terminal"]:
        fake_terminal(sys.argv[2])
    else:
        sys.exit(main())
