import argparse
import logging
import signal
import sys
import threading
from logging.handlers import RotatingFileHandler
from pathlib import Path

from . import __version__


FORMAT = "%(asctime)s %(levelname)-7s %(message)s"


def setup_logging() -> None:
    # Windows consoles default to cp1252; don't crash on accents/emoji.
    for stream in (sys.stdout, sys.stderr):
        if stream:  # None under pythonw (RAFK.pyw)
            stream.reconfigure(encoding="utf-8", errors="replace")
    handler = logging.StreamHandler() if sys.stderr else logging.NullHandler()
    logging.basicConfig(level=logging.INFO, format=FORMAT, datefmt="%H:%M:%S", handlers=[handler])
    # Errors in the tray/hotkey/dashboard threads would otherwise vanish without a console.
    threading.excepthook = lambda a: logging.error(
        "Erreur dans le fil %s", a.thread.name if a.thread else "?", exc_info=(a.exc_type, a.exc_value, a.exc_traceback)
    )


def default_log_file() -> Path:
    """Where RAFK logs when it has no console (RAFK.pyw) and no log_file is set."""
    from .system import api

    api.DATA_DIR.mkdir(parents=True, exist_ok=True)
    return api.DATA_DIR / "rafk.log"


def default_config() -> Path:
    """config.toml here, else in RAFK's own folder (when installed with uv or pipx)."""
    from .system import api

    here = Path("config.toml")
    return here if here.exists() else api.DATA_DIR / here


def add_file_logging(log_file: str) -> None:
    handler = RotatingFileHandler(log_file, maxBytes=1_000_000, backupCount=3, encoding="utf-8")
    handler.setFormatter(logging.Formatter(FORMAT, datefmt="%Y-%m-%d %H:%M:%S"))
    logging.getLogger().addHandler(handler)


def list_windows(cfg) -> int:
    from . import roblox
    from .system import api

    windows = roblox.find_game_windows(cfg.process_names)
    ghosts = roblox.windowless_pids(cfg.process_names)
    for w in windows:
        print(f"✔ fenêtre {w.hwnd}  pid {w.pid}  {w.title!r}")
    for pid in sorted(ghosts):
        print(f"✘ pid {pid} : Roblox tourne SANS fenêtre de jeu (lancement bloqué ?)")
    if not windows and not ghosts:
        print("Roblox n'est pas lancé.")
    for problem in api.problems():
        print(f"✘ {problem}")
    return 0 if windows else 1


def main() -> int:
    parser = argparse.ArgumentParser(prog="rafk", description="Anti-AFK Roblox pour Windows, macOS et Linux")
    parser.add_argument("-c", "--config", type=Path, help="fichier de config (défaut : config.toml)")
    parser.add_argument("--place", type=int, help="ID du jeu à lancer (et à relancer si déconnecté)")
    parser.add_argument("--once", action="store_true", help="envoie une seule action puis quitte")
    parser.add_argument("--list", action="store_true", help="affiche les fenêtres Roblox détectées")
    parser.add_argument("--open", action="store_true", help="ouvre le tableau de bord au démarrage")
    parser.add_argument("--pause", action="store_true", help="met en pause / reprend le RAFK qui tourne déjà")
    parser.add_argument("--version", action="version", version=f"rafk {__version__}")
    args = parser.parse_args()

    from . import roblox
    from .app import AntiAfk
    from .config import load_config
    from .dashboard import Dashboard, already_running, open_app_window, send_action
    from .hotkeys import HotkeyListener
    from .system import api

    setup_logging()
    config = args.config or default_config()
    try:
        cfg = load_config(config)
    except (ValueError, OSError) as exc:
        print(f"Config invalide ({config}) : {exc}", file=sys.stderr)
        return 2
    log_file = cfg.log_file or ("" if sys.stderr else str(default_log_file()))
    if log_file:
        add_file_logging(log_file)
    if args.place:
        cfg.place_id = args.place

    if args.list:
        return list_windows(cfg)
    if args.pause:
        if not send_action(cfg.dashboard_port, "pause"):
            print("RAFK ne tourne pas (ou son tableau de bord est désactivé).", file=sys.stderr)
            return 1
        return 0

    app = AntiAfk(cfg)
    if args.once:
        if not app.nudge_once():
            logging.warning("Aucune fenêtre Roblox trouvée (essaie --list)")
            return 1
        return 0

    hotkey = HotkeyListener(cfg.pause_hotkey, app.toggle_pause) if cfg.pause_hotkey else None
    dash = tray = None
    if cfg.dashboard:
        if already_running(cfg.dashboard_port):
            logging.info("RAFK tourne déjà : ouverture de son tableau de bord")
            open_app_window(f"http://127.0.0.1:{cfg.dashboard_port}/")
            return 0
        try:
            dash = Dashboard(app, cfg.dashboard_port)
        except OSError as exc:
            logging.warning("Tableau de bord indisponible (port %s : %s)", cfg.dashboard_port, exc)
            if not sys.stdout:  # pythonw: no console either, RAFK would be impossible to stop
                return 3
    # Closing the terminal or logging out: leave through the same clean exit as Ctrl+C.
    for name in ("SIGTERM", "SIGHUP"):
        if hasattr(signal, name):
            signal.signal(getattr(signal, name), lambda *_: app.stopping.set())
    api.problems(prompt=True)  # macOS asks for its permission; the main loop logs what's missing
    try:
        if dash:
            dash.start()
            if sys.platform == "win32":  # elsewhere the dashboard has its own Quit button
                from .tray import Tray

                tray = Tray(app, dash.open)
                tray.start()
            if args.open:
                dash.open()
        if cfg.prevent_sleep:
            api.prevent_sleep(True)
        if hotkey:
            hotkey.start()
        if cfg.place_id and not roblox.find_game_windows(cfg.process_names):
            roblox.launch_place(cfg.place_id)
            logging.info("Attente de la fenêtre Roblox (max %ss)…", cfg.launch_wait_seconds)
            if not roblox.wait_for_window(cfg.process_names, cfg.launch_wait_seconds):
                logging.warning("Roblox ne s'est pas ouvert, le watchdog va réessayer")
        app.run()
    except KeyboardInterrupt:
        pass
    finally:
        app.stop()
        if tray:
            tray.stop()
        if dash:
            dash.stop()
        if cfg.prevent_sleep:
            api.prevent_sleep(False)
    return 0


if __name__ == "__main__":
    sys.exit(main())
