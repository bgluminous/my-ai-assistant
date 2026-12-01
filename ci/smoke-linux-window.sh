#!/bin/sh
# Run inside an isolated X11 and D-Bus session without a StatusNotifier host.
set -eu
binary=$1
work=$(mktemp -d)
app_pid=
wm_pid=
cleanup() {
    if [ -n "$app_pid" ]; then kill "$app_pid" 2>/dev/null || :; wait "$app_pid" 2>/dev/null || :; fi
    if [ -n "$wm_pid" ]; then kill "$wm_pid" 2>/dev/null || :; wait "$wm_pid" 2>/dev/null || :; fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
smoke_home="$work/home"
export XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data"
export XDG_CACHE_HOME="$work/cache" XDG_STATE_HOME="$work/state" MYAI_ASSISTANT_HOME="$work/assistant"
export GDK_BACKEND=x11
mkdir -p "$smoke_home" "$XDG_CONFIG_HOME" "$MYAI_ASSISTANT_HOME"
printf '%s\n' '{"accounts":[],"uiLanguage":"en","appUpdate":{"enabled":false},"autostartSilent":true}' > "$MYAI_ASSISTANT_HOME/settings.json"
openbox >"$work/wm.log" 2>&1 &
wm_pid=$!
if [ "${2:-}" = tray ]; then
    env HOME="$smoke_home" /usr/bin/python3 "$(dirname "$0")/test-linux-tray.py" "$binary"
    exit $?
fi
env HOME="$smoke_home" "$binary" --autostart >"$work/app.log" 2>&1 &
app_pid=$!
# The X11 application class stays the same across localized window titles.
window=$(timeout 60 xdotool search --sync --onlyvisible --classname '^my-ai-assistant$' | head -n 1)
if [ -z "$window" ]; then cat "$work/app.log" >&2; exit 1; fi
# WM_DELETE_WINDOW exercises the real main-window close handler.
wmctrl -ic "$(printf '0x%x' "$window")"
for i in $(seq 1 40); do
    if ! kill -0 "$app_pid" 2>/dev/null; then wait "$app_pid"; app_pid=; exit 0; fi
    sleep .25
done
echo "Closing the main window without a tray host left the application running" >&2
exit 1
