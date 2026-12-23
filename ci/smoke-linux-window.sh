#!/bin/sh
# Run inside an isolated X11 and D-Bus session without a StatusNotifier host.
set -eu
binary=$1
work=$(mktemp -d)
app_pid=
wm_pid=
cleanup() {
    status=$?
    trap - EXIT
    if [ -n "$app_pid" ]; then kill "$app_pid" 2>/dev/null || :; wait "$app_pid" 2>/dev/null || :; fi
    if [ -n "$wm_pid" ]; then kill "$wm_pid" 2>/dev/null || :; wait "$wm_pid" 2>/dev/null || :; fi
    # A renderer can still be finishing cache writes after the main process exits.
    for delay in 0 0.1 0.2 0.4 0.8; do
        if [ "$delay" != 0 ]; then sleep "$delay"; fi
        if message=$(LC_ALL=C rm -rf -- "$work" 2>&1); then exit "$status"; fi
        case "$message" in
            *"Directory not empty"*) ;;
            *) break ;;
        esac
    done
    printf '%s\n' "$message" >&2
    if [ "$status" -eq 0 ]; then status=1; fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
smoke_home="$work/home"
export XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data"
export XDG_CACHE_HOME="$work/cache" XDG_STATE_HOME="$work/state" MYAI_ASSISTANT_HOME="$work/assistant"
# Renderer processes can outlive the smoke app. Keep Mesa off the disposable disk cache.
export MESA_SHADER_CACHE_DISABLE=true
export GDK_BACKEND=x11 XDG_SESSION_TYPE=x11 XDG_CURRENT_DESKTOP=Openbox
unset WAYLAND_DISPLAY
mkdir -p "$smoke_home" "$XDG_CONFIG_HOME" "$MYAI_ASSISTANT_HOME"
printf '%s\n' '{"accounts":[],"uiLanguage":"en","appUpdate":{"enabled":false},"autostartSilent":true}' > "$MYAI_ASSISTANT_HOME/settings.json"
openbox >"$work/wm.log" 2>&1 &
wm_pid=$!
# The host must dock into a window already managed by Openbox.
for i in $(seq 1 50); do
    if wmctrl -m >/dev/null 2>&1; then break; fi
    sleep .1
done
wmctrl -m >/dev/null
case "${2:-}" in
    tray|xembed|xembed-hidpi|shell)
        env HOME="$smoke_home" /usr/bin/python3 "$(dirname "$0")/test-linux-tray.py" "$binary" "$2"
        exit $?
        ;;
esac
env HOME="$smoke_home" "$binary" --autostart >"$work/app.log" 2>&1 &
app_pid=$!
# The application class is stable across locales. A window can disappear while
# xdotool walks the X11 tree, so retry that search within the same 60-second limit.
search_log="$work/window-search.log"
window=$(timeout 60 sh -c '
    while kill -0 "$1" 2>/dev/null; do
        if matches=$(LC_ALL=C xdotool search --onlyvisible --classname "^my-ai-assistant$" 2>"$2"); then
            if [ -n "$matches" ]; then
                printf "%s\n" "$matches" | head -n 1
                exit 0
            fi
        else
            status=$?
            # No match exits with status 1 and no error message.
            [ "$status" -eq 1 ] || exit "$status"
            if [ -s "$2" ] && ! grep -Fq "BadWindow (invalid Window parameter)" "$2"; then
                exit "$status"
            fi
        fi
        sleep .25
    done
    exit 1
' wait-for-main-window "$app_pid" "$search_log") || {
    status=$?
    # dash may only reap the application after the foreground search returns.
    if ! kill -0 "$app_pid" 2>/dev/null; then
        echo "Application exited before a visible main window appeared" >&2
    elif [ "$status" -eq 124 ]; then
        echo "Timed out waiting for a visible main window (60 seconds)" >&2
    fi
    if [ -s "$search_log" ]; then cat "$search_log" >&2; fi
    cat "$work/app.log" >&2
    exit 1
}
# WM_DELETE_WINDOW exercises the real main-window close handler.
wmctrl -ic "$(printf '0x%x' "$window")"
for i in $(seq 1 40); do
    if ! kill -0 "$app_pid" 2>/dev/null; then wait "$app_pid"; app_pid=; exit 0; fi
    sleep .25
done
echo "Closing the main window without a tray host left the application running" >&2
exit 1
