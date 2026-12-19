"""Double-clic : lance RAFK sans console. Il vit dans la zone de notification
(la petite flèche de la barre des tâches) et ouvre son tableau de bord."""
import ctypes
import logging
import os
import shutil
import sys

os.chdir(os.path.dirname(os.path.abspath(__file__)))
if not os.path.exists("config.toml"):
    shutil.copy("config.example.toml", "config.toml")
sys.argv = [sys.argv[0], "--open"]

from rafk.__main__ import main  # noqa: E402

ERRORS = {
    1: "RAFK s'est arrêté sur une erreur. Détails dans %LOCALAPPDATA%\\RAFK\\rafk.log",
    2: "config.toml est invalide : lance RAFK.bat pour voir l'erreur.",
    3: "Le port du tableau de bord est déjà pris : change dashboard_port dans config.toml.",
}
try:
    code = main()
except Exception:
    logging.exception("RAFK a planté")
    code = 1
if code in ERRORS:
    ctypes.windll.user32.MessageBoxW(None, ERRORS[code], "RAFK", 0x10)
