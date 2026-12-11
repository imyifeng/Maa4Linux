#!/bin/sh
# Install (or remove) the Maa4Linux desktop entry and icon for the current user.
#
# Files land in the XDG data directory:
#   $XDG_DATA_HOME/applications/maa4linux.desktop
#   $XDG_DATA_HOME/icons/hicolor/256x256/apps/maa4linux.png
# (defaults to ~/.local/share). Fixed file names make re-running safe: a second
# install overwrites in place and never adds a duplicate menu item.
#
# The desktop entry starts `maa4linux-gui`, so the binary must be on PATH
# (for example ~/.local/bin/maa4linux-gui) when launched from the menu. This
# script does not install the binary; packaging does that in M4.
#
# Usage:
#   scripts/install-desktop.sh              install or refresh
#   scripts/install-desktop.sh --uninstall  remove, including a stale icon
#   scripts/install-desktop.sh --help
#
# Set DESTDIR to stage files under a package root instead of the live user dir.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
desktop_src="$root/packaging/linux/maa4linux.desktop"
icon_src="$root/packaging/linux/maa4linux.png"

usage() {
    cat <<'EOF'
Usage: scripts/install-desktop.sh [--uninstall] [--help]

Installs the Maa4Linux desktop entry and 256px icon for the current user:
  $XDG_DATA_HOME/applications/maa4linux.desktop
  $XDG_DATA_HOME/icons/hicolor/256x256/apps/maa4linux.png

Options:
  --uninstall, -u  remove both files (safe to repeat)
  --help, -h       show this help

Environment:
  XDG_DATA_HOME    data directory (default: ~/.local/share)
  DESTDIR          optional staging root, e.g. for distro packaging
EOF
}

die() {
    printf 'install-desktop: %s\n' "$*" >&2
    exit 1
}

uninstall=0
while [ $# -gt 0 ]; do
    case "$1" in
        --uninstall|-u) uninstall=1 ;;
        --help|-h) usage; exit 0 ;;
        --) shift; break ;;
        *) usage >&2; die "unknown option: $1" ;;
    esac
    shift
done

[ -n "${HOME:-}" ] || die 'HOME is not set'
data_home=${XDG_DATA_HOME:-"$HOME/.local/share"}
destdir=${DESTDIR:-}

case "$data_home" in
    /*) ;;
    *) die "XDG_DATA_HOME must be an absolute path: $data_home" ;;
esac

app_dir="$destdir$data_home/applications"
icon_dir="$destdir$data_home/icons/hicolor/256x256/apps"
desktop_dst="$app_dir/maa4linux.desktop"
icon_dst="$icon_dir/maa4linux.png"

refresh_caches() {
    # Only touch live caches; staged installs must not run desktop tooling.
    [ -z "$destdir" ] || return 0
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$app_dir" >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -t "$destdir$data_home/icons/hicolor" >/dev/null 2>&1 || true
    fi
}

if [ "$uninstall" = 1 ]; then
    rm -f "$desktop_dst" "$icon_dst"
    # Drop the now-empty icon directory, but never the shared hicolor tree.
    rmdir "$icon_dir" 2>/dev/null || true
    refresh_caches
    printf 'Removed %s\n' "$desktop_dst"
    printf 'Removed %s\n' "$icon_dst"
    exit 0
fi

[ -r "$desktop_src" ] || die "missing source file: $desktop_src"
[ -r "$icon_src" ] || die "missing source file: $icon_src"

install -D -m 0644 "$desktop_src" "$desktop_dst"
install -D -m 0644 "$icon_src" "$icon_dst"
refresh_caches

printf 'Installed %s\n' "$desktop_dst"
printf 'Installed %s\n' "$icon_dst"

if ! command -v maa4linux-gui >/dev/null 2>&1; then
    printf 'Note: maa4linux-gui is not on PATH; install the binary to ~/.local/bin or adjust Exec=.\n' >&2
fi
