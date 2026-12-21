#!/bin/sh
# Add or remove a per-user application menu entry for this Litze folder.
#   ./install-menu-entry.sh           install or refresh the entry
#   ./install-menu-entry.sh --remove  remove the entry and icon
# Writes only under ${XDG_DATA_HOME:-$HOME/.local/share}; needs no root.
set -eu

id=com.niklasheer.litze
data="${XDG_DATA_HOME:-${HOME:?HOME is not set}/.local/share}"
entry="$data/applications/$id.desktop"
icon="$data/icons/hicolor/256x256/apps/$id.png"

case "${1:-}" in
  --remove)
    rm -f "$entry" "$icon"
    echo "Removed the Litze menu entry."
    exit 0
    ;;
  "") ;;
  *)
    echo "Usage: $0 [--remove]" >&2
    exit 64
    ;;
esac

dir="$(cd "$(dirname "$0")" && pwd -P)"
app="$dir/litze-desktop"
[ -x "$app" ] || { echo "Missing $app" >&2; exit 66; }
[ -f "$dir/litze.png" ] || { echo "Missing $dir/litze.png" >&2; exit 66; }

# Desktop entry Exec values need quoting rules for these characters.
# Refuse them instead of escaping, so the entry always runs this file.
case "$app" in
  *[\"\`\$\\%]* | *"
"*)
    echo "Move this folder to a path without quotes, \$, %, \\ or newlines first." >&2
    exit 65
    ;;
esac

mkdir -p "$data/applications" "$(dirname "$icon")"
cp "$dir/litze.png" "$icon"
tmp="$entry.tmp.$$"
cat >"$tmp" <<EOF
[Desktop Entry]
Type=Application
Name=Litze
GenericName=Agent Work Review
Comment=Review parallel agent work against a shared snapshot
Exec="$app"
TryExec=$app
Icon=$id
Terminal=false
Categories=Development;
StartupNotify=false
StartupWMClass=litze-desktop
EOF
chmod 644 "$tmp"
mv "$tmp" "$entry"
echo "Added Litze to the application menu: $entry"
