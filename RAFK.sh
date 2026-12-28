#!/bin/sh
# Lance RAFK sur macOS et Linux et ouvre son tableau de bord. Ctrl+C pour arrêter.
cd "$(dirname "$0")" || exit 1
[ -f config.toml ] || cp config.example.toml config.toml
[ $# -eq 0 ] && set -- --open
# /opt/homebrew: not in the PATH of a double-clicked script.
PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin"
for python in python3 python3.14 python3.13 python3.12 python3.11; do
    if "$python" -c 'import sys; sys.exit(sys.version_info < (3, 11))' 2>/dev/null; then
        exec "$python" -m rafk "$@"
    fi
done
# uv downloads a recent Python by itself.
command -v uv >/dev/null && exec uv run --no-project --python 3.13 python -m rafk "$@"
echo "RAFK a besoin de Python 3.11 ou plus récent : https://www.python.org/downloads/" >&2
exit 1
