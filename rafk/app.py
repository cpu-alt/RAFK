"""Main anti-AFK loop: nudges, idle detection, watchdog and auto-rejoin."""
import logging
import random
import threading
import time
from dataclasses import dataclass, field

from . import actions, roblox
from .logwatch import LogWatcher
from .config import ROBLOX_KICK_SECONDS, Config
from .notify import Notifier
from .scheduler import Decision, backoff, decide
from .system import api

log = logging.getLogger(__name__)

TICK_SECONDS = 1.0
# Line Roblox writes once connected to a game server, also after "Reconnect" in
# the same window: it ends a detected disconnect.
JOINED_PATTERN = "Connection accepted from"
# The OS stamps injected input slightly after we sent it.
OWN_INPUT_GRACE = 1.0
# Roblox couldn't be focused: wait before trying again.
RETRY_SECONDS = 15
SETUP_CHECK_SECONDS = 60


@dataclass
class WindowState:
    last_activity: float
    interval: float
    pid: int = 0
    title: str = ""
    hung_since: float | None = None
    hung_reported: bool = False
    postponed_logged: bool = False


@dataclass
class Stats:
    started: float = field(default_factory=time.monotonic)
    nudges: int = 0
    relaunches: int = 0

    def summary(self) -> str:
        minutes = int((time.monotonic() - self.started) // 60)
        return f"{minutes // 60}h{minutes % 60:02d} actif, {self.nudges} actions, {self.relaunches} relances"


class AntiAfk:
    def __init__(self, cfg: Config):
        self.cfg = cfg
        self.notifier = Notifier(cfg.discord_webhook)
        self.stats = Stats()
        self.paused = threading.Event()
        self.stopping = threading.Event()
        self._nudge_requested = threading.Event()
        self.windows: dict[int, WindowState] = {}
        # Time of the last input we believe came from the user, not from us.
        self._user_input_at = time.monotonic() - api.idle_seconds()
        self._own_input_until = self._user_input_at
        self.logwatch = LogWatcher([*cfg.disconnect_patterns, JOINED_PATTERN]) if cfg.detect_disconnect else None
        self._killed: set[int] = set()
        self._no_window_since: float | None = None
        self._next_launch_at = 0.0
        self._launch_attempts = 0
        # Set when Roblox's log shows a disconnect: the window stays open on the
        # "Disconnected" dialog, so nudging it is pointless until a new one appears.
        self.disconnected = False
        self._last_error = ""
        self.setup_problems: list[str] = []  # a missing permission, a hidden window…
        self._next_setup_check = 0.0

    # --- public -------------------------------------------------------------

    def toggle_pause(self) -> None:
        if self.paused.is_set():
            self.paused.clear()
            log.info("▶ Reprise")
        else:
            self.paused.set()
            log.info("⏸ Pause (appuie encore sur %s pour reprendre)", self.cfg.pause_hotkey)

    def run(self) -> None:
        log.info(
            "Anti-AFK actif : action toutes les ~%ss (%s). Ctrl+C pour arrêter%s.",
            self.cfg.interval_seconds,
            ", ".join(self.cfg.actions),
            f", {self.cfg.pause_hotkey} pour pause" if self.cfg.pause_hotkey else "",
        )
        self.notifier.send("🟢 RAFK démarré")
        while not self.stopping.wait(TICK_SECONDS):
            try:
                if self._nudge_requested.is_set():
                    self._nudge_requested.clear()
                    if not self.nudge_once():
                        log.warning("Aucune fenêtre Roblox à réveiller")
                elif not self.paused.is_set():
                    self.tick()
                else:  # paused: no actions, but keep the disconnect status true
                    self._check_disconnect(roblox.find_game_windows(self.cfg.process_names))
                self._last_error = ""
            except Exception as exc:  # RAFK runs unattended for hours: one bad tick must not end it
                if repr(exc) != self._last_error:  # once per distinct error, not every second
                    log.exception("Erreur inattendue, RAFK continue")
                    self._last_error = repr(exc)

    def stop(self) -> None:
        self.stopping.set()
        log.info("Arrêt — %s", self.stats.summary())
        self.notifier.send(f"🔴 RAFK arrêté — {self.stats.summary()}")

    def request_nudge(self) -> None:
        """Thread-safe: the main loop runs the action on its next tick."""
        self._nudge_requested.set()

    def snapshot(self) -> dict:
        """State for the dashboard (read from another thread)."""
        now = time.monotonic()
        foreground = api.foreground_window()
        return {
            "paused": self.paused.is_set(),
            "stealth": self.cfg.stealth and api.can_hide(),
            "can_hide": api.can_hide(),
            "hotkey": self.cfg.pause_hotkey,
            "uptime": now - self.stats.started,
            "nudges": self.stats.nudges,
            "relaunches": self.stats.relaunches,
            "kick": ROBLOX_KICK_SECONDS,
            "force_after": self.cfg.force_after_seconds,
            "place_id": self.cfg.place_id,
            "disconnected": self.disconnected,
            "needs_setup": bool(self.setup_problems),
            "windows": [
                {
                    "hwnd": hwnd,
                    "pid": s.pid,
                    "title": s.title,
                    "elapsed": now - s.last_activity,
                    "interval": s.interval,
                    "postponed": s.postponed_logged,
                    "hung": s.hung_since is not None,
                    "focused": hwnd == foreground,
                }
                for hwnd, s in list(self.windows.items())
            ],
        }

    def nudge_once(self) -> int:
        windows = roblox.find_game_windows(self.cfg.process_names)
        self._nudge([w.hwnd for w in windows])
        return len(windows)

    # --- loop ---------------------------------------------------------------

    def tick(self) -> None:
        now = time.monotonic()
        if now >= self._next_setup_check:
            self._check_setup(now)
        found = roblox.find_game_windows(self.cfg.process_names)
        self._sync_windows(found, now)
        self._check_disconnect(found)
        self._watchdog(found, now)

        user_idle = self._user_idle_seconds()
        foreground = api.foreground_window()
        due: list[int] = []
        for hwnd, state in ({} if self.disconnected else self.windows).items():
            decision = decide(
                elapsed=now - state.last_activity,
                interval=state.interval,
                user_idle=user_idle,
                roblox_foreground=hwnd == foreground,
                required_idle=self.cfg.user_idle_seconds,
                force_after=self.cfg.force_after_seconds,
            )
            if decision is Decision.PLAYING:
                state.last_activity = now
            elif decision is Decision.POSTPONE and not state.postponed_logged:
                log.info("Tu utilises le PC, action reportée (forcée avant le kick)")
                state.postponed_logged = True
            elif decision is Decision.FORCE:
                log.info("Action forcée pour éviter le kick")
                due.append(hwnd)
            elif decision is Decision.NUDGE:
                due.append(hwnd)
        if due:
            self._nudge(due)

    def _check_setup(self, now: float) -> None:
        self._next_setup_check = now + SETUP_CHECK_SECONDS
        problems = api.problems()
        for problem in problems:
            if problem not in self.setup_problems:
                log.warning(problem)
        self.setup_problems = problems

    def _sync_windows(self, found: list[roblox.GameWindow], now: float) -> None:
        current = {w.hwnd for w in found}
        for hwnd in list(self.windows):
            if hwnd not in current:
                log.warning("Fenêtre Roblox %s fermée", hwnd)
                del self.windows[hwnd]
        for w in found:
            if w.hwnd not in self.windows:
                log.info("Fenêtre Roblox détectée : %r (pid %s)", w.title, w.pid)
                if api.is_layered(w.hwnd):
                    # Left invisible by a RAFK killed mid-action (Roblox itself never is layered).
                    api.set_invisible(w.hwnd, False)
                self.windows[w.hwnd] = WindowState(last_activity=now, interval=self._interval(), pid=w.pid, title=w.title)
                self._killed.discard(w.pid)  # the OS reuses pids
                self._launch_attempts = 0
                self.disconnected = False

    def _interval(self) -> float:
        j = self.cfg.jitter_seconds
        return self.cfg.interval_seconds + random.uniform(-j, j)

    def _user_idle_seconds(self) -> float:
        now = time.monotonic()
        last = now - api.idle_seconds()
        # Input stamped at or just after the end of our nudge is ours: ignore it.
        if last > self._own_input_until + OWN_INPUT_GRACE:
            self._user_input_at = last
        return now - self._user_input_at

    # --- nudging ------------------------------------------------------------

    def _nudge(self, hwnds: list[int]) -> None:
        previous = api.foreground_window()
        if not (self.cfg.restore_focus and previous not in hwnds and api.is_window(previous)):
            previous = 0
        now = time.monotonic()
        try:
            for hwnd in hwnds:
                spec = self._nudge_window(hwnd, previous)
                if spec is None:
                    if hwnd in self.windows:
                        self.windows[hwnd].interval = now - self.windows[hwnd].last_activity + RETRY_SECONDS
                    continue
                self.stats.nudges += 1
                log.info("Action « %s » envoyée (fenêtre %s)", spec, hwnd)
                if hwnd in self.windows:
                    state = self.windows[hwnd]
                    state.last_activity = now
                    state.interval = self._interval()
                    state.postponed_logged = False
        finally:
            self._own_input_until = time.monotonic()

    def _nudge_window(self, hwnd: int, previous: int) -> str | None:
        """Focus Roblox, act, give focus back. In stealth mode Roblox stays
        fully transparent meanwhile: Roblox only reads input while focused."""
        was_minimized = api.is_minimized(hwnd)
        if self.cfg.stealth:
            api.set_invisible(hwnd, True)
        try:
            if not api.focus_window(hwnd):
                log.warning("Impossible de mettre Roblox au premier plan (%s)", hwnd)
                return None
            time.sleep(0.15)
            spec = random.choice(self.cfg.actions)
            actions.resolve(spec)()
            if was_minimized and self.cfg.restore_minimized:
                api.minimize_window(hwnd)
            if previous:
                api.focus_window(previous)
            return spec
        finally:
            if self.cfg.stealth:
                api.set_invisible(hwnd, False)

    # --- watchdog & rejoin --------------------------------------------------

    def _watchdog(self, found: list[roblox.GameWindow], now: float) -> None:
        hung_pids: set[int] = set()
        for w in found:
            state = self.windows[w.hwnd]
            if api.is_hung(w.hwnd):
                state.hung_since = state.hung_since or now
                if now - state.hung_since >= self.cfg.hang_timeout_seconds:
                    hung_pids.add(w.pid)
                    if not state.hung_reported:
                        log.error("Roblox ne répond plus depuis %ss", self.cfg.hang_timeout_seconds)
                        self.notifier.send("⚠️ Roblox ne répond plus")
                        state.hung_reported = True
            else:
                state.hung_since = None
                state.hung_reported = False

        if hung_pids:
            if self.cfg.place_id and self.cfg.auto_rejoin:
                roblox.kill(hung_pids)
            return

        if found:
            self._no_window_since = None
            return
        if self._no_window_since is None:
            self._no_window_since = now
            log.warning("Aucune fenêtre Roblox trouvée")
            if self.cfg.place_id and self.cfg.auto_rejoin:
                self.notifier.send("⚠️ Roblox fermé / déconnecté, relance prévue")
        if not (self.cfg.place_id and self.cfg.auto_rejoin):
            return
        if now - self._no_window_since >= self.cfg.rejoin_after_seconds and now >= self._next_launch_at:
            self._relaunch(now)

    def _check_disconnect(self, found: list[roblox.GameWindow]) -> None:
        line = self.logwatch.poll() if self.logwatch and found else None
        if line and JOINED_PATTERN.lower() in line.lower():
            if self.disconnected:
                log.info("Reconnecté au jeu")
                self.disconnected = False
                now = time.monotonic()
                for state in self.windows.values():  # a new server session starts a fresh idle timer
                    state.last_activity = now
        elif line:
            log.error("Déconnexion détectée dans les logs Roblox : %s", line[:200])
            self.notifier.send("⚠️ Déconnecté du jeu")
            self.disconnected = True
        # Relaunch only when not paused: a disconnect seen during a pause is handled on resume.
        if self.disconnected and self.cfg.place_id and self.cfg.auto_rejoin and not self.paused.is_set():
            pids = {w.pid for w in found} - self._killed
            if pids:
                self._killed |= pids
                roblox.kill(pids)

    def _relaunch(self, now: float) -> None:
        ghosts = roblox.windowless_pids(self.cfg.process_names)
        if ghosts:
            log.info("Nettoyage de %d processus Roblox sans fenêtre", len(ghosts))
            roblox.kill(ghosts)
        roblox.launch_place(self.cfg.place_id)
        self.stats.relaunches += 1
        self.notifier.send(f"🔁 Relance du jeu {self.cfg.place_id}")
        self._next_launch_at = now + backoff(self._launch_attempts)
        self._launch_attempts += 1
