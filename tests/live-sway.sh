#!/bin/sh
# Runs examples/live.rs inside a headless Sway, with native Wayland windows.
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman LIVE_TERMINAL=foot
result=$(mktemp)
config=$(mktemp)
echo "exec sh -c 'target/debug/examples/live; echo \$? > $result; swaymsg exit'" > "$config"
sway -c "$config"
exit "$(cat "$result")"
