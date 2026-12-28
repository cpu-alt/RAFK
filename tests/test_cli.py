import json
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.request
from pathlib import Path

from rafk.dashboard import already_running, send_action

ROOT = Path(__file__).resolve().parent.parent


class CliTests(unittest.TestCase):
    """The real program: starts, obeys `rafk --pause`, quits cleanly."""

    def setUp(self):
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.port = s.getsockname()[1]
        config = Path(tempfile.mkdtemp(), "config.toml")
        config.write_text(f'dashboard_port = {self.port}\npause_hotkey = ""\nprevent_sleep = false\n')
        self.cmd = [sys.executable, "-m", "rafk", "-c", str(config)]

    def state(self) -> dict:
        with urllib.request.urlopen(f"http://127.0.0.1:{self.port}/api/state", timeout=5) as resp:
            return json.load(resp)

    def test_start_pause_quit(self):
        quiet = {"cwd": ROOT, "stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL}
        self.assertEqual(subprocess.run([*self.cmd, "--pause"], **quiet, timeout=20).returncode, 1, "nothing runs yet")
        rafk = subprocess.Popen(self.cmd, **quiet)
        self.addCleanup(rafk.kill)
        deadline = time.monotonic() + 20
        while not already_running(self.port) and time.monotonic() < deadline:
            time.sleep(0.1)
        self.assertFalse(self.state()["paused"])
        self.assertEqual(subprocess.run([*self.cmd, "--pause"], **quiet, timeout=20).returncode, 0)
        self.assertTrue(self.state()["paused"])
        self.assertTrue(send_action(self.port, "quit"))
        self.assertEqual(rafk.wait(10), 0)
