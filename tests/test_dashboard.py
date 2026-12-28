import json
import threading
import unittest
import urllib.error
import urllib.request

from rafk.config import from_dict
from rafk.dashboard import Dashboard


class FakeApp:
    def __init__(self):
        self.cfg = from_dict({})
        self.paused = threading.Event()
        self.stopping = threading.Event()

    def toggle_pause(self):
        self.paused.clear() if self.paused.is_set() else self.paused.set()

    def request_nudge(self):
        pass

    def snapshot(self):
        return {"paused": self.paused.is_set(), "stealth": self.cfg.stealth, "windows": []}


class DashboardTests(unittest.TestCase):
    def setUp(self):
        self.app = FakeApp()
        self.dash = Dashboard(self.app, 0)
        self.dash.start()
        self.addCleanup(self.dash.stop)

    def call(self, path, method="GET", headers=None):
        req = urllib.request.Request(self.dash.url.rstrip("/") + path, method=method, headers=headers or {})
        try:
            with urllib.request.urlopen(req, timeout=5) as resp:
                return resp.status, resp.read()
        except urllib.error.HTTPError as err:
            err.close()
            return err.code, b""

    def test_serves_page_and_state(self):
        self.assertEqual(self.call("/")[0], 200)
        self.assertEqual(self.call("/icon.ico?v=2")[0], 200)
        status, body = self.call("/api/state")
        self.assertEqual(status, 200)
        self.assertFalse(json.loads(body)["paused"])

    def test_post_needs_csrf_header(self):
        self.assertEqual(self.call("/api/quit", "POST")[0], 403)
        self.assertFalse(self.app.stopping.is_set())
        self.assertEqual(self.call("/api/quit", "POST", {"X-RAFK": "1"})[0], 200)
        self.assertTrue(self.app.stopping.is_set())

    def test_rejects_foreign_host(self):
        self.assertEqual(self.call("/api/state", headers={"Host": "evil.example"})[0], 403)

    def test_actions(self):
        self.call("/api/pause", "POST", {"X-RAFK": "1"})
        self.assertTrue(self.app.paused.is_set())
        _, body = self.call("/api/stealth", "POST", {"X-RAFK": "1"})
        self.assertFalse(json.loads(body)["stealth"])
        self.assertEqual(self.call("/api/nope", "POST", {"X-RAFK": "1"})[0], 404)
