"""Finding, launching and killing the Roblox client."""
import logging
import time
from dataclasses import dataclass

from .system import api

log = logging.getLogger(__name__)


@dataclass(frozen=True)
class GameWindow:
    hwnd: int
    pid: int
    title: str


def roblox_pids(process_names: list[str]) -> set[int]:
    """Every Roblox process. Walks all processes: not for the every-second path."""
    names = {n.lower() for n in process_names}
    return {pid for pid, name in api.list_processes() if name.lower() in names}


def find_game_windows(process_names: list[str]) -> list[GameWindow]:
    """Game windows of the Roblox client."""
    return [GameWindow(*w) for w in api.game_windows(process_names)]


def windowless_pids(process_names: list[str]) -> set[int]:
    """Roblox processes running without a game window (stuck launch, ghost)."""
    windows = find_game_windows(process_names)
    if windows and api.HELPER_PROCESSES:
        return set()
    return roblox_pids(process_names) - {w.pid for w in windows}


def launch_uri(place_id: int) -> str:
    return f"roblox://experiences/start?placeId={place_id}"


def launch_place(place_id: int) -> None:
    """Open a Roblox place through its roblox:// link."""
    log.info("Lancement du jeu %s", place_id)
    api.launch(launch_uri(place_id))


def kill(pids: set[int]) -> None:
    for pid in pids:
        if api.terminate_process(pid):
            log.info("Processus Roblox %s arrêté", pid)
        else:
            log.warning("Impossible d'arrêter le processus %s", pid)


def wait_for_window(process_names: list[str], timeout: float) -> list[GameWindow]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        windows = find_game_windows(process_names)
        if windows:
            return windows
        time.sleep(1)
    return []
