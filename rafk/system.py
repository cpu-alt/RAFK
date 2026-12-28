"""Picks the backend of the current OS: `from .system import api`.

Every backend (winapi, macapi, linuxapi) offers the same functions; window ids are
opaque integers, 0 meaning "no window".
"""
import sys

if sys.platform == "win32":
    from . import winapi as api
elif sys.platform == "darwin":
    from . import macapi as api
elif sys.platform.startswith("linux"):
    from . import linuxapi as api
else:
    raise SystemExit(f"RAFK: {sys.platform} is not supported (Windows, macOS and Linux are)")

__all__ = ["api"]
