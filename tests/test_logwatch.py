import tempfile
import time
import unittest
from pathlib import Path

from rafk.logwatch import LogWatcher

PATTERNS = ["Lost connection with reason"]


class LogWatcherTests(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())

    def write(self, name: str, text: str, mode: str = "a") -> Path:
        path = self.dir / name
        with path.open(mode, encoding="utf-8") as f:
            f.write(text)
        return path

    def test_ignores_lines_written_before_start(self):
        self.write("old.log", "Lost connection with reason: old\n")
        watcher = LogWatcher(PATTERNS, self.dir)
        self.assertIsNone(watcher.poll())

    def test_detects_new_matching_line(self):
        self.write("s.log", "boot\n")
        watcher = LogWatcher(PATTERNS, self.dir)
        self.write("s.log", "noise\n2026 [FLog::Network] Lost connection with reason : 277\n")
        self.assertIn("277", watcher.poll())
        self.assertIsNone(watcher.poll())

    def test_default_patterns_match_real_roblox_lines(self):
        from rafk.config import Config

        watcher = LogWatcher(Config().disconnect_patterns, self.dir)
        real = {
            "278": "2026-12-19T11:06:40.455Z,4258.455078,2538,6,Info [DFLog::NetworkClient] "
            "Client:Disconnect setting replicator disconnect reason to 278\n",
            "lost": "... disconnected with reason: Lost connection to the game server, please reconnect\n",
        }
        for key, line in real.items():
            self.write("s.log", line)
            self.assertIsNotNone(watcher.poll(), key)
        self.write("s.log", "Client:Disconnect setting replicator disconnect reason to 285\n")
        self.assertIsNone(watcher.poll(), "285 = you left: must not trigger a relaunch")

    def test_waits_for_complete_line(self):
        watcher = LogWatcher(PATTERNS, self.dir)
        self.write("s.log", "Lost connection with")
        self.assertIsNone(watcher.poll())
        self.write("s.log", " reason: 279\n")
        self.assertIn("279", watcher.poll())

    def test_follows_new_session_log(self):
        self.write("a.log", "x\n")
        watcher = LogWatcher(PATTERNS, self.dir)
        time.sleep(0.05)
        self.write("b.log", "Lost connection with reason: new session\n")
        self.assertIn("new session", watcher.poll())

    def test_ignores_studio_and_crash_handler_logs(self):
        self.write("0.1_Player_A_last.log", "boot\n")
        watcher = LogWatcher(PATTERNS, self.dir)
        self.write("0.1_Player_A_last.log", "Lost connection with reason: 277\n")
        time.sleep(0.05)
        self.write("0.1_Studio_B_last.log", "Lost connection with reason: studio\n")
        self.write("0.1_Player_A_CrashHandler_last.log", "x\n")
        self.assertIn("277", watcher.poll())

    def test_going_back_to_an_older_log_does_not_reread_it(self):
        self.write("a.log", "Lost connection with reason: old\n")
        self.write("b.log", "x\n")
        watcher = LogWatcher(PATTERNS, self.dir)
        for name in ("b.log", "a.log", "b.log", "a.log"):
            time.sleep(0.05)
            self.write(name, "noise\n")
            self.assertIsNone(watcher.poll())

    def test_same_file_started_over(self):  # Sober's latest.log
        self.write("latest.log", "a long first session\n" * 20)
        watcher = LogWatcher(PATTERNS, self.dir)
        self.write("latest.log", "Lost connection with reason: 278\n", mode="w")
        self.assertIn("278", watcher.poll())

    def test_missing_dir_is_harmless(self):
        self.assertIsNone(LogWatcher(PATTERNS, self.dir / "nope").poll())


if __name__ == "__main__":
    unittest.main()
