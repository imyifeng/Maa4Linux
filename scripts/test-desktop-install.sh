#!/bin/sh
# Idempotency and correctness checks for the Linux desktop integration.
#
# Runs the user-level installer inside a throwaway XDG_DATA_HOME, so it never
# touches the real application menu. Also cross-checks the desktop entry and
# icon against the running UI (app_id, binary name), then validates the file
# with desktop-file-validate.
#
# Usage: scripts/test-desktop-install.sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
installer="$root/scripts/install-desktop.sh"
desktop_src="$root/packaging/linux/maa4linux.desktop"
icon_src="$root/packaging/linux/maa4linux.png"

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    exit 1
}

pass() {
    printf 'ok: %s\n' "$*"
}

expect_file() {
    [ -f "$1" ] || fail "expected file: $1"
}

expect_absent() {
    [ ! -e "$1" ] || fail "expected absent: $1"
}

count_files() {
    find "$1" -type f -name "$2" | wc -l | tr -d ' '
}

# --- 1. Source assets -------------------------------------------------------
expect_file "$installer"
expect_file "$desktop_src"
expect_file "$icon_src"
pass 'assets and installer exist'

command -v desktop-file-validate >/dev/null 2>&1 ||
    fail 'desktop-file-validate is required'

# --no-hints: the ticket requires two main categories (Utility;Game;), which
# the spec flags as a hint, not an error.
desktop-file-validate --no-hints "$desktop_src"
pass 'desktop-file-validate accepts packaging/linux/maa4linux.desktop'

# --- 2. Required desktop entry keys -----------------------------------------
for line in \
    'Type=Application' \
    'Exec=maa4linux-gui' \
    'Icon=maa4linux' \
    'StartupWMClass=maa4linux' \
    'Categories=Utility;Game;' \
    'Terminal=false'
do
    grep -qxF "$line" "$desktop_src" || fail "desktop entry missing: $line"
done
pass 'desktop entry contains the required keys'

# Exactly one [Desktop Entry] group and no duplicated keys in it.
groups=$(grep -c '^\[' "$desktop_src")
[ "$groups" = 1 ] || fail "expected exactly one desktop group, got $groups"
for key in Type Exec Icon StartupWMClass Categories Terminal; do
    n=$(grep -c "^$key=" "$desktop_src")
    [ "$n" = 1 ] || fail "expected one $key= line, got $n"
done
pass 'desktop entry has a single group and no duplicate keys'

# --- 3. Cross-check with the UI crate (app_id / WM_CLASS / Exec) ------------
app_id=$(sed -n 's/.*app_id: Some("\([^"]*\)".*/\1/p' "$root/crates/ui/src/shell.rs" | head -n 1)
[ -n "$app_id" ] || fail 'could not find app_id in crates/ui/src/shell.rs'
[ "$app_id" = "maa4linux" ] || fail "unexpected app_id: $app_id"

wm_class=$(sed -n 's/^StartupWMClass=//p' "$desktop_src")
[ "$wm_class" = "$app_id" ] ||
    fail "StartupWMClass ($wm_class) must equal window app_id ($app_id)"
pass "StartupWMClass matches window app_id ($app_id)"

bin_name=$(awk '/^\[\[bin\]\]/{in_bin=1; next} /^\[/{in_bin=0} in_bin && /^name[[:space:]]*=/{gsub(/"/, "", $3); print $3; exit}' "$root/crates/ui/Cargo.toml")
[ -n "$bin_name" ] || fail 'could not find [[bin]] name in crates/ui/Cargo.toml'
exec_name=$(sed -n 's/^Exec=//p' "$desktop_src")
[ "$exec_name" = "$bin_name" ] ||
    fail "Exec ($exec_name) must match the UI binary name ($bin_name)"
pass "Exec matches the UI binary ($bin_name)"

icon_name=$(sed -n 's/^Icon=//p' "$desktop_src")
[ "$icon_name" = "$app_id" ] ||
    fail "Icon ($icon_name) should match the app_id ($app_id)"
pass "Icon name matches the app_id ($app_id)"

# --- 4. Icon is a 256x256 PNG ----------------------------------------------
# PNG signature (8 bytes) + IHDR length/type (4+4) + width/height (4+4).
set -- $(od -An -v -tu1 -N24 "$icon_src")
[ "$1 $2 $3 $4 $5 $6 $7 $8" = "137 80 78 71 13 10 26 10" ] ||
    fail 'icon is not a PNG'
[ "${13} ${14} ${15} ${16}" = "73 72 68 82" ] || fail 'icon has no IHDR chunk'
width=$(( ${17} * 16777216 + ${18} * 65536 + ${19} * 256 + ${20} ))
height=$(( ${21} * 16777216 + ${22} * 65536 + ${23} * 256 + ${24} ))
[ "$width" = 256 ] && [ "$height" = 256 ] ||
    fail "icon must be 256x256, got ${width}x${height}"
pass 'icon is a 256x256 PNG'

# --- 5. Install twice into a throwaway data home ----------------------------
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export XDG_DATA_HOME="$tmp/data"
export HOME="$tmp/home"
mkdir -p "$HOME"

sh "$installer"
sh "$installer"

app_dir="$XDG_DATA_HOME/applications"
icon_dir="$XDG_DATA_HOME/icons/hicolor/256x256/apps"
installed_desktop="$app_dir/$app_id.desktop"
installed_icon="$icon_dir/$icon_name.png"

expect_file "$installed_desktop"
expect_file "$installed_icon"
[ "$(count_files "$app_dir" '*.desktop')" = 1 ] ||
    fail 'installing twice must not add a second menu entry'
[ "$(count_files "$XDG_DATA_HOME/icons" '*.png')" = 1 ] ||
    fail 'installing twice must not add a second icon'
cmp -s "$desktop_src" "$installed_desktop" || fail 'installed desktop differs from source'
cmp -s "$icon_src" "$installed_icon" || fail 'installed icon differs from source'
desktop-file-validate --no-hints "$installed_desktop"
pass 'install is idempotent and installs exactly one entry and one icon'

# Icon= resolvable: the only installed icon is the one the desktop names.
resolved_icon=$(find "$XDG_DATA_HOME/icons" -type f -name "$icon_name.png" | head -n 1)
[ "$resolved_icon" = "$installed_icon" ] ||
    fail "Icon=$icon_name does not resolve to $installed_icon (got '$resolved_icon')"
pass "Icon=$icon_name resolves to the installed PNG"

# --- 6. Uninstall twice, then reinstall ------------------------------------
sh "$installer" --uninstall
sh "$installer" --uninstall

expect_absent "$installed_desktop"
expect_absent "$installed_icon"
[ "$(find "$XDG_DATA_HOME" -name '*maa4linux*' | wc -l | tr -d ' ')" = 0 ] ||
    fail 'uninstall left maa4linux files behind'
pass 'uninstall is idempotent and leaves no maa4linux files'

sh "$installer"
expect_file "$installed_desktop"
expect_file "$installed_icon"
pass 'reinstall after uninstall restores the entry exactly once'

# --- 7. DESTDIR staging (used by distro packaging) -------------------------
stage="$tmp/stage"
DESTDIR="$stage" sh "$installer"
expect_file "$stage$XDG_DATA_HOME/applications/maa4linux.desktop"
expect_file "$stage$XDG_DATA_HOME/icons/hicolor/256x256/apps/maa4linux.png"
[ "$(find "$stage" -type f | wc -l | tr -d ' ')" = 2 ] ||
    fail 'staged install should create exactly the desktop file and icon'
DESTDIR="$stage" sh "$installer" --uninstall
expect_absent "$stage$XDG_DATA_HOME/applications/maa4linux.desktop"
expect_absent "$stage$XDG_DATA_HOME/icons/hicolor/256x256/apps/maa4linux.png"
pass 'DESTDIR staging installs and removes only the two assets'

# --- 8. --help is side-effect free -----------------------------------------
sh "$installer" --help >/dev/null
pass '--help works'

printf 'desktop integration checks passed\n'
