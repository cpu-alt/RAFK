"""Live check of the kernel keyboard (needs root): what RAFK presses comes out of /dev/input."""
import os
import re
import struct
import sys
import threading
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from rafk.linuxapi import KEYS, Uinput  # noqa: E402

keyboard = Uinput()
devices = Path("/proc/bus/input/devices").read_text()
event = re.search(r'Name="RAFK keyboard"[\s\S]*?(event\d+)', devices)[1]
fd = os.open(f"/dev/input/{event}", os.O_RDONLY)
threading.Timer(20, os._exit, (1,)).start()  # a read that never ends is a failure
keyboard.key(KEYS["space"], True)
keyboard.key(KEYS["space"], False)
got = []
while len(got) < 2:
    data = os.read(fd, 24)
    _, _, kind, code, value = struct.unpack("@llHHi", data)
    if kind == 1:
        got.append((code, value))
print(event, got, flush=True)
os._exit(got != [(57, 1), (57, 0)])
