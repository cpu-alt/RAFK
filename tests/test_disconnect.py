import tempfile
import unittest
from pathlib import Path
from unittest import mock

from rafk import app as app_module
from rafk.app import JOINED_PATTERN, AntiAfk
from rafk.config import from_dict
from rafk.logwatch import LogWatcher
from rafk.roblox import GameWindow

# Real lines from a Roblox client log (12/2026).
KICK = "2026-12-19T15:31:52.552Z,20170.5,1b24,6,Info [DFLog::NetworkClient] Client:Disconnect setting replicator disconnect reason to 278\n"
JOIN = "2026-12-19T11:07:38.093Z,4316.0,1348,6,Info [DFLog::NetworkClient] Connection accepted from 128.116.32.33|50321\n"
FOUND = [GameWindow(hwnd=1, pid=42, title="Roblox")]


class DisconnectTests(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.log = self.dir / "s.log"
        self.log.write_text("boot\n", encoding="utf-8")

    def make(self, **cfg) -> AntiAfk:
        app = AntiAfk(from_dict(cfg))
        app.logwatch = LogWatcher([*app.cfg.disconnect_patterns, JOINED_PATTERN], self.dir)
        return app

    def write(self, text: str) -> None:
        with self.log.open("a", encoding="utf-8") as f:
            f.write(text)

    def test_kick_then_reconnect_in_same_window(self):
        app = self.make()
        self.write(KICK)
        app._check_disconnect(FOUND)
        self.assertTrue(app.disconnected)
        self.write(JOIN)
        app._check_disconnect(FOUND)
        self.assertFalse(app.disconnected)

    def test_latest_event_wins_within_one_poll(self):
        app = self.make()
        self.write(KICK + JOIN)
        app._check_disconnect(FOUND)
        self.assertFalse(app.disconnected)

    def test_paused_detects_but_relaunches_only_on_resume(self):
        app = self.make(place_id=123)
        app.paused.set()
        with mock.patch.object(app_module.roblox, "kill") as kill:
            self.write(KICK)
            app._check_disconnect(FOUND)
            self.assertTrue(app.disconnected)
            kill.assert_not_called()
            app.paused.clear()
            app._check_disconnect(FOUND)
            app._check_disconnect(FOUND)
            kill.assert_called_once_with({42})
