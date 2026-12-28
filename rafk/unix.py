"""What the macOS and Linux backends share."""
import logging
import os
import signal
import subprocess

log = logging.getLogger(__name__)


def spawn(*cmd: str) -> subprocess.Popen | None:
    """Start a detached, silent helper; None if it can't be started."""
    try:
        return subprocess.Popen(
            cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True
        )
    except OSError as exc:
        log.warning("Impossible de lancer %s : %s", cmd[0], exc)
        return None


def terminate_process(pid: int) -> bool:
    if pid <= 0:  # kill(0) would hit our own process group
        return False
    try:
        os.kill(pid, signal.SIGKILL)
    except OSError:
        return False
    return True
