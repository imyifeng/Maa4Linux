#!/usr/bin/env bash
# Run maa4linux-gui in a private, headless KWin session and save a screenshot.
#
# This never opens a window on the caller's desktop: KWin's --virtual backend
# renders into a framebuffer, and the whole run lives on a private D-Bus bus
# and XDG_RUNTIME_DIR. Use it for visual checks and screenshots from an agent.
#
# Requirements: kwin_wayland, dbus-run-session, spectacle (KDE Plasma 6).
# Optional: a built .dev/target/debug/maa4linux-gui (or pass --app).
#
# Usage:
#   scripts/gui-smoke-headless.sh [--app PATH] [--out DIR] [--width N] [--height N]
#                                 [--wait SECONDS] [--keep]
#
# The screenshot is written to <out>/shot.png. With --keep, the private
# runtime/data directory is preserved and printed for inspection.
set -euo pipefail

usage() {
    sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
}

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/.dev/gui-smoke"
APP="$ROOT/.dev/target/debug/maa4linux-gui"
WIDTH=1280
HEIGHT=720
WAIT=3
KEEP=0

while (($#)); do
    case "$1" in
        --app) APP="${2:?--app needs a path}"; shift 2 ;;
        --out) OUT="${2:?--out needs a path}"; shift 2 ;;
        --width) WIDTH="${2:?--width needs a number}"; shift 2 ;;
        --height) HEIGHT="${2:?--height needs a number}"; shift 2 ;;
        --wait) WAIT="${2:?--wait needs seconds}"; shift 2 ;;
        --keep) KEEP=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

# Private bus: avoids colliding with the user's org.kde.KWin on the session bus.
if [[ -z "${MAA4LINUX_HEADLESS_SESSION:-}" ]]; then
    exec dbus-run-session -- env MAA4LINUX_HEADLESS_SESSION=1 "$0" \
        --app "$APP" --out "$OUT" --width "$WIDTH" --height "$HEIGHT" \
        --wait "$WAIT" $( ((KEEP)) && printf '%s' --keep )
fi

for command in kwin_wayland spectacle; do
    if ! command -v "$command" >/dev/null 2>&1; then
        echo "missing required command: $command" >&2
        exit 1
    fi
done
if [[ ! -x "$APP" ]]; then
    echo "app is not executable: $APP" >&2
    echo "build it first: cargo build -p maa4linux-gui" >&2
    exit 1
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/maa4linux-gui-smoke.XXXXXX")"
RUNTIME="$TMP/runtime"
DATA="$TMP/data"
CONFIG="$TMP/config"
mkdir -p "$RUNTIME" "$DATA" "$CONFIG" "$OUT"
chmod 700 "$RUNTIME"
: >"$OUT/shot.png"

APP_PID=""
KWIN_PID=""
cleanup() {
    set +e
    [[ -n "$APP_PID" ]] && kill "$APP_PID" 2>/dev/null
    [[ -n "$KWIN_PID" ]] && kill -- "-$KWIN_PID" 2>/dev/null
    sleep 0.5
    [[ -n "$APP_PID" ]] && kill -9 "$APP_PID" 2>/dev/null
    [[ -n "$KWIN_PID" ]] && kill -9 -- "-$KWIN_PID" 2>/dev/null
    if ((KEEP)); then
        echo "kept private session: $TMP"
    else
        rm -rf "$TMP"
    fi
}
trap cleanup EXIT

export XDG_RUNTIME_DIR="$RUNTIME"
export XDG_CONFIG_HOME="$CONFIG"
export XDG_CURRENT_DESKTOP=KDE
export MAA4LINUX_DATA_DIR="$DATA"
# Keep the nested session away from the user's input method and display.
export QT_IM_MODULE=none
export XMODIFIERS=@im=none
export GTK_IM_MODULE=none
export SDL_IM_MODULE=none
unset DISPLAY
unset WAYLAND_DISPLAY

setsid kwin_wayland --virtual --socket wayland-test --xwayland \
    --width "$WIDTH" --height "$HEIGHT" \
    --no-global-shortcuts --no-lockscreen --inputmethod /bin/true \
    >"$TMP/kwin.log" 2>&1 &
KWIN_PID=$!

for _ in $(seq 1 100); do
    [[ -S "$RUNTIME/wayland-test" ]] && break
    sleep 0.1
done
if ! kill -0 "$KWIN_PID" 2>/dev/null; then
    echo "kwin_wayland failed to start:" >&2
    cat "$TMP/kwin.log" >&2
    exit 1
fi

WAYLAND_DISPLAY=wayland-test "$APP" >"$TMP/app.log" 2>&1 &
APP_PID=$!
sleep "$WAIT"
if ! kill -0 "$APP_PID" 2>/dev/null; then
    echo "app exited before the screenshot:" >&2
    cat "$TMP/app.log" >&2
    exit 1
fi

if ! WAYLAND_DISPLAY=wayland-test timeout 20 spectacle -b -n -f \
        -o "$OUT/shot.png" >"$TMP/spectacle.log" 2>&1; then
    echo "spectacle failed:" >&2
    cat "$TMP/spectacle.log" >&2
    exit 1
fi
if [[ ! -s "$OUT/shot.png" ]]; then
    echo "spectacle produced no screenshot" >&2
    cat "$TMP/spectacle.log" >&2
    exit 1
fi

echo "screenshot: $OUT/shot.png"
