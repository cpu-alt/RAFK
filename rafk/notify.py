"""Optional Discord webhook notifications, sent in the background."""
import json
import logging
import ssl
import sys
import threading
import urllib.request

log = logging.getLogger(__name__)


class Notifier:
    def __init__(self, webhook_url: str):
        self.webhook_url = webhook_url.strip()

    def send(self, message: str) -> None:
        if not self.webhook_url:
            return
        threading.Thread(target=self._post, args=(message,), daemon=True).start()

    def _post(self, message: str) -> None:
        body = json.dumps({"username": "RAFK", "content": message}).encode()
        req = urllib.request.Request(
            self.webhook_url,
            data=body,
            headers={"Content-Type": "application/json", "User-Agent": "RAFK"},
        )
        try:
            # python.org's Python ships without certificates on a Mac: use the system's.
            context = ssl.create_default_context(cafile="/etc/ssl/cert.pem") if sys.platform == "darwin" else None
            urllib.request.urlopen(req, timeout=10, context=context).close()
        except OSError as exc:
            log.warning("Notification Discord échouée : %s", exc)
