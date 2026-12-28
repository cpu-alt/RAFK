"""Global pause/resume hotkey, listened for on a background thread."""
import logging
import threading
from collections.abc import Callable

from .system import api

log = logging.getLogger(__name__)


def parse(name: str) -> int:
    """'F1'..'F24' -> 1..24."""
    upper = name.strip().upper()
    if upper.startswith("F") and upper[1:].isdigit() and 1 <= int(upper[1:]) <= 24:
        return int(upper[1:])
    raise ValueError(f"Unsupported hotkey {name!r} (use F1..F24)")


class HotkeyListener:
    def __init__(self, key_name: str, on_press: Callable[[], None]):
        self.key_name = key_name
        self.on_press = on_press
        self.ready = threading.Event()  # set once the hotkey works

    def start(self) -> None:
        # Never stopped: the OS frees the hotkey when RAFK exits.
        threading.Thread(target=self._run, daemon=True).start()
        self.ready.wait(2)

    def _run(self) -> None:
        if not api.hotkey_loop(parse(self.key_name), self.on_press, self.ready):
            log.warning(
                "Raccourci %s indisponible ici : associe plutôt la commande « rafk --pause » à un raccourci du système",
                self.key_name,
            )
