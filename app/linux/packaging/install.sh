#!/bin/sh
# Installs the built Linux app for the current user (no root needed):
#   App       → ~/.local/opt/mavinator/
#   Launcher  → ~/.local/share/applications/de.mavinator.mavinator.desktop
#   Icon      → ~/.local/share/icons/hicolor/scalable/apps/de.mavinator.mavinator.svg
#
# Build first:    (cd app && flutter build linux --release)
# Install:        app/linux/packaging/install.sh
# Uninstall:      app/linux/packaging/install.sh --uninstall
set -eu

ID=de.mavinator.mavinator
HERE=$(cd "$(dirname "$0")" && pwd)
BUNDLE=$(cd "$HERE/../.." && pwd)/build/linux/x64/release/bundle
OPT="$HOME/.local/opt/mavinator"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
DESKTOP="$DATA/applications/$ID.desktop"
ICON="$DATA/icons/hicolor/scalable/apps/$ID.svg"

refresh() {
    command -v update-desktop-database >/dev/null && update-desktop-database -q "$DATA/applications" || true
    command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t -f "$DATA/icons/hicolor" 2>/dev/null || true
}

if pgrep -f "^$OPT/mavinator" >/dev/null 2>&1; then
    echo "mavinator is currently running. Please quit it first (this locks any unlocked vaults)." >&2
    exit 1
fi

if [ "${1:-}" = "--uninstall" ]; then
    rm -rf "$OPT" "$DESKTOP" "$ICON"
    refresh
    echo "mavinator removed. Your list of vaults (~/.local/share/$ID/) and the vaults themselves are kept."
    exit 0
fi

if [ ! -x "$BUNDLE/mavinator" ]; then
    echo "No release build found: $BUNDLE" >&2
    echo "Build it first: (cd app && flutter build linux --release)" >&2
    exit 1
fi

# Copy to a new directory, then swap it in, so there is never a half-copied app in place.
mkdir -p "$(dirname "$OPT")"
rm -rf "$OPT.new"
cp -a "$BUNDLE" "$OPT.new"
rm -rf "$OPT"
mv "$OPT.new" "$OPT"

mkdir -p "$(dirname "$DESKTOP")" "$(dirname "$ICON")"
sed "s|@BIN@|$OPT/mavinator|" "$HERE/$ID.desktop.in" > "$DESKTOP"
cp "$HERE/$ID.svg" "$ICON"
refresh

echo "mavinator installed: $OPT"
echo "Start it from the app overview (search for \"mavinator\" or \"vault\")."
