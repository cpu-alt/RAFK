import ctypes, subprocess, sys, tempfile, time
from ctypes import byref, c_int, c_void_p
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from rafk import macapi as m
from rafk.macapi import cf, cg, _declare, _str, _windows, _ax_get
_declare(cg, "AXUIElementCreateSystemWide", c_void_p)
_declare(cg, "AXUIElementGetPid", c_int, c_void_p, ctypes.POINTER(c_int))
_declare(cg, "GetFrontProcess", c_int, c_void_p)
_declare(cg, "GetProcessPID", c_int, c_void_p, ctypes.POINTER(c_int))
_declare(cg, "SetFrontProcess", c_int, c_void_p)
_declare(cg, "GetProcessForPID", c_int, c_int, c_void_p)
names = {}
def nm(pid):
    names.update(dict(m.list_processes())); return f"{pid}:{names.get(pid)}"
def flag(pid, attr="AXFrontmost"):
    app = cg.AXUIElementCreateApplication(pid); err, v = _ax_get(app, attr)
    return err, (cf.CFBooleanGetValue(v) if v else None)
def report(label):
    print("==", label, flush=True)
    print("  windows ", [nm(p) + f" {r.w:.0f}x{r.h:.0f}" for p, r in _windows(m.LIST_ON_SCREEN)][:6])
    err, v = _ax_get(cg.AXUIElementCreateSystemWide(), "AXFocusedApplication"); pid = c_int()
    if v: cg.AXUIElementGetPid(v, byref(pid))
    print("  ax focus", err, nm(pid.value))
    psn = (ctypes.c_uint32 * 2)(); e1 = cg.GetFrontProcess(psn); e2 = cg.GetProcessPID(psn, byref(pid))
    print("  carbon  ", e1, e2, nm(pid.value))
    print("  lsapp   ", subprocess.run("lsappinfo info -only pid,name $(lsappinfo front)", shell=True, capture_output=True, text=True).stdout.split())
    print("  AXFrontmost", {n: flag(p) for n, p in pids.items()}, flush=True)
def keys(n): 
    f = folder / n; return f.read_text().split() if f.exists() else []
folder = Path(tempfile.mkdtemp()); pids = {}
def start(n, x):
    p = subprocess.Popen([sys.executable, "tests/live.py", "--window", n, str(folder / n), str(x)]); pids[n] = p.pid; return p
a = start("Roblox", 40); time.sleep(5); report("game open")
b = start("user", 520); time.sleep(5); report("user open")
def ax(pid): return cg.AXUIElementSetAttributeValue(cg.AXUIElementCreateApplication(pid), _str("AXFrontmost"), m.CF_TRUE)
def carbon(pid):
    psn = (ctypes.c_uint32 * 2)(); return cg.GetProcessForPID(pid, psn), cg.SetFrontProcess(psn)
for how in (ax, carbon):
    for n in ("Roblox", "user", "Roblox"):
        print("activate", how.__name__, n, how(pids[n])); time.sleep(1.5); report("after " + n)
        before = {k: len(keys(k)) for k in pids}
        m.press_key("w"); time.sleep(.5)
        print("  key went to", {k: keys(k)[before[k]:] for k in pids}, flush=True)
import threading
for hold in (0.1, 0.1, 0.3):
    seen = {0: 0, 1: 0}; n = 0; end = time.monotonic() + hold + 0.6
    threading.Thread(target=lambda: (time.sleep(.2), m._post_key(100, True), time.sleep(hold), m._post_key(100, False))).start()
    while time.monotonic() < end:
        n += 1
        for s in seen: seen[s] += cg.CGEventSourceKeyState(s, 100)
        time.sleep(0.01)
    print("  F8 hold", hold, "polls", n, "seen down per state", seen, flush=True)
subprocess.run(["screencapture", "-x", "screen.png"])
a.kill(); b.kill()
