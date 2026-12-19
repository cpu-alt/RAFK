"""Double-clic : lance RAFK sans console. Il vit dans la zone de notification
(la petite flèche de la barre des tâches) et ouvre son tableau de bord."""
import ctypes
import os
import shutil
import sys

os.chdir(os.path.dirname(os.path.abspath(__file__)))
if not os.path.exists("config.toml"):
    shutil.copy("config.example.toml", "config.toml")
sys.argv = [sys.argv[0], "--open"]

from rafk.__main__ import main  # noqa: E402

if main() == 2:
    ctypes.windll.user32.MessageBoxW(None, "config.toml est invalide : lance RAFK.bat pour voir l'erreur.", "RAFK", 0x10)
