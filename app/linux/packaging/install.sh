#!/bin/sh
# Installiert die gebaute Linux-App für den eigenen Benutzer (ohne root):
#   App      → ~/.local/opt/mavinator/
#   Starter  → ~/.local/share/applications/de.mavinator.mavinator.desktop
#   Symbol   → ~/.local/share/icons/hicolor/scalable/apps/de.mavinator.mavinator.svg
#
# Vorher bauen:   (cd app && flutter build linux --release)
# Installieren:   app/linux/packaging/install.sh
# Entfernen:      app/linux/packaging/install.sh --uninstall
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
    echo "mavinator läuft gerade. Bitte erst beenden (dabei werden Tresore gesperrt)." >&2
    exit 1
fi

if [ "${1:-}" = "--uninstall" ]; then
    rm -rf "$OPT" "$DESKTOP" "$ICON"
    refresh
    echo "mavinator entfernt. Die Liste deiner Tresore (~/.local/share/$ID/) und die Tresore selbst bleiben."
    exit 0
fi

if [ ! -x "$BUNDLE/mavinator" ]; then
    echo "Kein Release-Build gefunden: $BUNDLE" >&2
    echo "Erst bauen: (cd app && flutter build linux --release)" >&2
    exit 1
fi

# Neu kopieren und dann austauschen, damit nie eine halb kopierte App dasteht.
mkdir -p "$(dirname "$OPT")"
rm -rf "$OPT.neu"
cp -a "$BUNDLE" "$OPT.neu"
rm -rf "$OPT"
mv "$OPT.neu" "$OPT"

mkdir -p "$(dirname "$DESKTOP")" "$(dirname "$ICON")"
sed "s|@BIN@|$OPT/mavinator|" "$HERE/$ID.desktop.in" > "$DESKTOP"
cp "$HERE/$ID.svg" "$ICON"
refresh

echo "mavinator installiert: $OPT"
echo "Starten über die App-Übersicht (Suche: „mavinator“ oder „Tresor“)."
