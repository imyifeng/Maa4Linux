#!/usr/bin/env bash
# Run maa4linux-gui in a private, headless labwc session and drive it.
#
# The session lives on a private XDG_RUNTIME_DIR with a headless wlroots
# backend: nothing appears on the caller's desktop and no input is injected
# into the real session. Use it for automated UI checks (click, type, drag,
# screenshots) from an agent.
#
# Requirements: labwc, grim, wtype, wlr-randr (Arch: `pacman -S labwc grim
#             wtype wlr-randr`), plus cc, wayland-scanner and wayland-client
#             headers for pointer injection.
# Optional: a built .dev/target/debug/maa4linux-gui (or pass --app).
#
# Usage:
#   scripts/gui-smoke-labwc.sh [--app PATH] [--out DIR] [--width N]
#                              [--height N] [--wait SECONDS] [--runtime PATH]
#                              [--keep] [--click X,Y] [--drag X1,Y1,X2,Y2]
#                              [--scroll X,Y,STEPS] [--type TEXT] [--key KEY]
#                              [--sleep SECONDS] [--shot NAME]...
#
# Actions run in the order given; a final shot.png is taken when no --shot is
# used. Screenshots are written to <out>. With --keep, the private session
# (compositor and app logs) is preserved and printed.
#
# Example (coordinates for the 800x600 window in a 1280x720 session):
#   scripts/gui-smoke-labwc.sh --wait 2 \
#       --click 486,130 --sleep 1 \
#       --click 600,326 --type adb-test --shot settings.png
set -euo pipefail

usage() {
    sed -n '2,28p' "$0" | sed 's/^# \{0,1\}//'
}

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Optional local cache of distro helpers (grim/wtype/wlr-randr), see docs.
if [[ -d "$ROOT/.dev/gui-tools/bin" ]]; then
    PATH="$ROOT/.dev/gui-tools/bin:$PATH"
fi
OUT="$ROOT/.dev/gui-smoke"
APP="$ROOT/.dev/target/debug/maa4linux-gui"
WIDTH=1280
HEIGHT=720
WAIT=3
KEEP=0
RUNTIME_ROOT=""
declare -a ACTIONS=()

while (($#)); do
    case "$1" in
        --app) APP="${2:?--app needs a path}"; shift 2 ;;
        --out) OUT="${2:?--out needs a path}"; shift 2 ;;
        --width) WIDTH="${2:?--width needs a number}"; shift 2 ;;
        --height) HEIGHT="${2:?--height needs a number}"; shift 2 ;;
        --wait) WAIT="${2:?--wait needs seconds}"; shift 2 ;;
        --runtime) RUNTIME_ROOT="${2:?--runtime needs a path}"; shift 2 ;;
        --click) ACTIONS+=("click:${2:?--click needs X,Y}"); shift 2 ;;
        --drag) ACTIONS+=("drag:${2:?--drag needs X1,Y1,X2,Y2}"); shift 2 ;;
        --scroll) ACTIONS+=("scroll:${2:?--scroll needs X,Y,STEPS}"); shift 2 ;;
        --type) ACTIONS+=("type:${2:?--type needs text}"); shift 2 ;;
        --key) ACTIONS+=("key:${2:?--key needs a key name}"); shift 2 ;;
        --sleep) ACTIONS+=("sleep:${2:?--sleep needs seconds}"); shift 2 ;;
        --shot) ACTIONS+=("shot:${2:?--shot needs a name}"); shift 2 ;;
        --keep) KEEP=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

for command in labwc grim wlr-randr; do
    if ! command -v "$command" >/dev/null 2>&1; then
        echo "missing required command: $command" >&2
        echo "install with: sudo pacman -S --needed labwc grim wtype wlr-randr" >&2
        exit 1
    fi
done

needs_wtype=0
pointer_built=0
needs_shot=0
for action in "${ACTIONS[@]}"; do
    case "${action%%:*}" in
        type|key) needs_wtype=1 ;;
        shot) needs_shot=1 ;;
    esac
done
if ((needs_wtype)) && ! command -v wtype >/dev/null 2>&1; then
    echo "missing required command: wtype" >&2
    echo "install with: sudo pacman -S --needed labwc grim wtype wlr-randr" >&2
    exit 1
fi
if [[ ! -x "$APP" ]]; then
    echo "app is not executable: $APP" >&2
    echo "build it first: cargo build -p maa4linux-gui" >&2
    exit 1
fi
if [[ -z "$RUNTIME_ROOT" && -n "${MAA4LINUX_RUNTIME_ROOT:-}" ]]; then
    RUNTIME_ROOT="$MAA4LINUX_RUNTIME_ROOT"
fi
if [[ -z "$RUNTIME_ROOT" && -d "$ROOT/.dev/runtime" ]]; then
    RUNTIME_ROOT="$ROOT/.dev/runtime"
fi
if [[ -n "$RUNTIME_ROOT" && ! -d "$RUNTIME_ROOT" ]]; then
    echo "runtime directory does not exist: $RUNTIME_ROOT" >&2
    exit 1
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/maa4linux-gui-labwc.XXXXXX")"
RUNTIME="$TMP/runtime"
DATA="$TMP/data"
mkdir -p "$RUNTIME" "$DATA" "$OUT"
chmod 700 "$RUNTIME"
unset DISPLAY WAYLAND_DISPLAY

# Keep the nested session away from the user's config, data and input method.
export XDG_RUNTIME_DIR="$RUNTIME"
export XDG_CONFIG_HOME="$TMP/config"
export XDG_DATA_HOME="$TMP/xdg-data"
export XDG_CACHE_HOME="$TMP/cache"
export XDG_CURRENT_DESKTOP=labwc
export MAA4LINUX_DATA_DIR="$DATA"
if [[ -n "$RUNTIME_ROOT" ]]; then
    export MAA4LINUX_RUNTIME_ROOT="$RUNTIME_ROOT"
fi
export WLR_BACKENDS=headless
export WLR_LIBINPUT_NO_DEVICES=1
export WLR_RENDERER_ALLOW_SOFTWARE=1
export QT_IM_MODULE=none
export XMODIFIERS=@im=none
export GTK_IM_MODULE=none
export SDL_IM_MODULE=none

LABWC_PID=""
APP_PID=""
cleanup() {
    set +e
    [[ -n "$APP_PID" ]] && kill "$APP_PID" 2>/dev/null
    [[ -n "$LABWC_PID" ]] && kill -- "-$LABWC_PID" 2>/dev/null
    sleep 0.3
    [[ -n "$APP_PID" ]] && kill -9 "$APP_PID" 2>/dev/null
    [[ -n "$LABWC_PID" ]] && kill -9 -- "-$LABWC_PID" 2>/dev/null
    if ((KEEP)); then
        echo "kept private session: $TMP"
    else
        rm -rf "$TMP"
    fi
}
trap cleanup EXIT

setsid labwc >"$TMP/labwc.log" 2>&1 &
LABWC_PID=$!

for _ in $(seq 1 100); do
    for socket in "$RUNTIME"/wayland-*; do
        if [[ -S "$socket" ]]; then
            WAYLAND_DISPLAY="${socket##*/}"
            break 2
        fi
    done
    if ! kill -0 "$LABWC_PID" 2>/dev/null; then
        echo "labwc failed to start:" >&2
        cat "$TMP/labwc.log" >&2
        exit 1
    fi
    sleep 0.1
done
if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
    echo "labwc did not create a Wayland socket in $RUNTIME" >&2
    cat "$TMP/labwc.log" >&2
    exit 1
fi
export WAYLAND_DISPLAY

OUTPUT="$(wlr-randr | awk 'NR == 1 { print $1 }')"
if [[ -z "$OUTPUT" ]]; then
    echo "wlr-randr reported no output:" >&2
    wlr-randr >&2
    exit 1
fi
if ! wlr-randr --output "$OUTPUT" --custom-mode "${WIDTH}x${HEIGHT}" \
        >"$TMP/wlr-randr.log" 2>&1; then
    echo "failed to set ${WIDTH}x${HEIGHT} on $OUTPUT:" >&2
    cat "$TMP/wlr-randr.log" >&2
    exit 1
fi

"$APP" >"$TMP/app.log" 2>&1 &
APP_PID=$!
sleep "$WAIT"
if ! kill -0 "$APP_PID" 2>/dev/null; then
    echo "app exited before the first action:" >&2
    cat "$TMP/app.log" >&2
    exit 1
fi

POINTER="$TMP/wlr-pointer"
build_pointer() {
    for command in cc wayland-scanner pkg-config; do
        if ! command -v "$command" >/dev/null 2>&1; then
            echo "missing required command for pointer injection: $command" >&2
            exit 1
        fi
    done
    if ! pkg-config --exists wayland-client; then
        echo "missing wayland-client development files" >&2
        exit 1
    fi

    wayland-scanner client-header \
        "$ROOT/scripts/wayland/wlr-virtual-pointer-unstable-v1.xml" \
        "$TMP/wlr-virtual-pointer-client.h"
    wayland-scanner private-code \
        "$ROOT/scripts/wayland/wlr-virtual-pointer-unstable-v1.xml" \
        "$TMP/wlr-virtual-pointer-protocol.c"
    # shellcheck disable=SC2046
    cc -O2 -Wall -Wextra -I"$TMP" -o "$POINTER" \
        "$ROOT/scripts/wayland/wlr-pointer.c" \
        "$TMP/wlr-virtual-pointer-protocol.c" \
        $(pkg-config --cflags --libs wayland-client)
}

shot_path() {
    local name="$1"

    [[ "$name" == /* ]] || name="$OUT/$name"
    [[ "$name" == *.png ]] || name="$name.png"
    printf '%s' "$name"
}

take_shot() {
    local path
    path="$(shot_path "$1")"

    for attempt in 1 2 3; do
        if timeout 10 grim -o "$OUTPUT" "$path" 2>"$TMP/grim.log"; then
            echo "screenshot: $path"
            return 0
        fi
        sleep 0.2
    done

    echo "grim failed to capture $path:" >&2
    cat "$TMP/grim.log" >&2
    return 1
}

for action in "${ACTIONS[@]}"; do
    kind="${action%%:*}"
    value="${action#*:}"

    case "$kind" in
        click)
            IFS=, read -r x y <<<"$value"
            if [[ -z "${x:-}" || -z "${y:-}" ]]; then
                echo "invalid --click value: $value" >&2
                exit 2
            fi
            ((pointer_built)) || { build_pointer; pointer_built=1; }
            "$POINTER" --width "$WIDTH" --height "$HEIGHT" click "$x" "$y"
            ;;
        drag)
            IFS=, read -r x1 y1 x2 y2 <<<"$value"
            if [[ -z "${x1:-}" || -z "${y1:-}" || -z "${x2:-}" || -z "${y2:-}" ]]; then
                echo "invalid --drag value: $value" >&2
                exit 2
            fi
            ((pointer_built)) || { build_pointer; pointer_built=1; }
            "$POINTER" --width "$WIDTH" --height "$HEIGHT" \
                drag "$x1" "$y1" "$x2" "$y2"
            ;;
        scroll)
            IFS=, read -r x y steps <<<"$value"
            if [[ -z "${x:-}" || -z "${y:-}" || ! "${steps:-}" =~ ^-?[0-9]+$ ]]; then
                echo "invalid --scroll value: $value" >&2
                exit 2
            fi
            ((pointer_built)) || { build_pointer; pointer_built=1; }
            "$POINTER" --width "$WIDTH" --height "$HEIGHT" \
                scroll "$x" "$y" "$steps"
            ;;
        type)
            # A small inter-key delay keeps gpui's Input from dropping keys.
            printf '%s' "$value" | wtype -d 20 -
            ;;
        key)
            wtype -k "$value"
            ;;
        sleep)
            sleep "$value"
            ;;
        shot)
            take_shot "$value"
            needs_shot=1
            ;;
        *)
            echo "internal error: unknown action $kind" >&2
            exit 2
            ;;
    esac
done

if ((!needs_shot)); then
    take_shot shot.png
fi
