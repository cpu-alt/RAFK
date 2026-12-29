#!/bin/sh
# Runs examples/live.rs inside a headless KWin (Plasma's compositor), with XWayland windows.
export XDG_CURRENT_DESKTOP=KDE
result=$(mktemp)
runner=$(mktemp)
printf '#!/bin/sh\ntarget/debug/examples/live\necho $? > %s\n' "$result" > "$runner"
chmod +x "$runner"
timeout 150 dbus-run-session -- kwin_wayland --virtual --width 1280 --height 720 --xwayland --exit-with-session "$runner"
exit "$(cat "$result")"
