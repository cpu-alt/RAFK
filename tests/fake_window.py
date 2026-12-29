"""A window for examples/live.rs, which writes the keys it receives to a file.

    fake_window.py window <title> <file> <x>    a Tk window
    fake_window.py terminal <file>              inside a terminal (native Wayland)
"""
import os
import sys


def write(out: str, key: str) -> None:
    with open(out, "a") as f:
        f.write(key + "\n")


def window(title: str, out: str, x: str) -> None:
    import tkinter as tk

    root = tk.Tk(className=title)
    root.title(title)
    root.geometry(f"420x320+{x}+60")
    root.bind("<Key>", lambda event: write(out, event.keysym))
    root.mainloop()


def terminal(out: str) -> None:
    import tty

    tty.setraw(0)
    names = {b" ": "space", b"\x1b[D": "Left", b"\x1b[C": "Right"}
    while data := os.read(0, 64):
        write(out, names.get(data, data.decode(errors="replace")))


{"window": window, "terminal": terminal}[sys.argv[1]](*sys.argv[2:])
