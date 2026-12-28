import unittest
from unittest import mock

from rafk import app as app_module
from rafk.app import RETRY_SECONDS, AntiAfk, WindowState
from rafk.config import from_dict


class UserIdleTests(unittest.TestCase):
    """The loop must tell the user's input from the keys RAFK sends."""

    def setUp(self):
        self.now, self.idle = 1000.0, 100.0
        for target, value in ((app_module.time, "monotonic"), (app_module.api, "idle_seconds")):
            patch = mock.patch.object(target, value, lambda v=value: self.now if v == "monotonic" else self.idle)
            patch.start()
            self.addCleanup(patch.stop)
        self.app = AntiAfk(from_dict({"detect_disconnect": False}))

    def test_own_input_is_not_the_user(self):
        self.app._own_input_until = self.now
        self.now, self.idle = 1010.0, 9.5  # last input 0.5 s after our nudge ended
        self.assertEqual(self.app._user_idle_seconds(), 110)

    def test_user_input_resets(self):
        self.app._own_input_until = self.now
        self.now, self.idle = 1010.0, 2.0
        self.assertEqual(self.app._user_idle_seconds(), 2)

    def test_unknown_idle_counts_as_away(self):
        self.idle = float("inf")
        app = AntiAfk(from_dict({"detect_disconnect": False}))
        self.assertEqual(app._user_idle_seconds(), float("inf"))

    def test_failed_focus_waits_before_retrying(self):
        self.app.windows[7] = WindowState(last_activity=300.0, interval=600)
        with mock.patch.object(self.app, "_nudge_window", return_value=None), mock.patch.object(
            app_module.api, "foreground_window", return_value=0
        ):
            self.app._nudge([7])
        self.assertEqual(self.app.windows[7].interval, 700 + RETRY_SECONDS)
        self.assertEqual(self.app.stats.nudges, 0)
