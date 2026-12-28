"""Detect in-game disconnects (error 277, kicks…) by tailing Roblox's own logs.

The game window stays open on the "Disconnected" dialog, so the watchdog can't
see it; the client log can.
"""
import logging
import os
from pathlib import Path

from .system import api

log = logging.getLogger(__name__)


# Studio, the installer and the crash handler log to the same folder as the game.
NOT_THE_GAME = ("studio", "installer", "crashhandler")


class LogWatcher:
    def __init__(self, patterns: list[str], log_dir: Path | None = None):
        self.patterns = [p.lower() for p in patterns]
        self.log_dir = log_dir or api.LOG_DIR
        # Read position per file id, not name: Sober reuses "latest.log" for each session.
        # Start at the end of whatever exists now: old sessions don't count.
        self._offsets: dict[int, int] = {s.st_ino: s.st_size for _, s in self._logs()}

    def _logs(self) -> list[tuple[Path, os.stat_result]]:
        found = []
        try:
            for path in self.log_dir.glob("*.log"):
                if not any(word in path.name.lower() for word in NOT_THE_GAME):
                    found.append((path, path.stat()))
        except OSError:  # Roblox deletes old logs while we look
            pass
        return found

    def poll(self) -> str | None:
        """Return the last new log line matching a pattern, if any: the latest
        event wins (a disconnect followed by a rejoin means connected)."""
        path, stat = max(self._logs(), key=lambda log: log[1].st_mtime, default=(None, None))
        if path is None:
            return None
        offset = self._offsets.get(stat.st_ino, 0)
        if offset == stat.st_size:  # nothing new: don't even open it
            return None
        if offset > stat.st_size:  # emptied and started over
            offset = 0
        try:
            with path.open("rb") as f:
                f.seek(offset)
                chunk = f.read()
        except OSError:
            return None
        # Only consume complete lines; keep a partial last line for next poll.
        end = chunk.rfind(b"\n") + 1
        self._offsets[stat.st_ino] = offset + end
        found = None
        for line in chunk[:end].decode("utf-8", errors="ignore").splitlines():
            lower = line.lower()
            if any(p in lower for p in self.patterns):
                found = line.strip()
        return found
