#!/usr/bin/env bash
# Test the files the user receives, without consulting an installed CLI.
set -euo pipefail

archive=${1:?provide the native desktop archive}
version=${2:?provide the expected version without v}
work=$(mktemp -d "${TMPDIR:-/tmp}/litze-smoke.XXXXXX")
trap 'rm -rf "$work"' EXIT
root="$work/Applications with spaces"
mkdir "$root" "$work/bin"
unset LITZE_BIN LITZE_SESSION_ID
export XDG_DATA_HOME="$work/data"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1

case "$(uname -s)" in
  Darwin)
    ditto -x -k "$archive" "$root"
    app="$root/Litze.app"
    codesign --verify --strict --deep "$app"
    bin="$app/Contents/MacOS"
    resources="$app/Contents/Resources"
    test -s "$resources/AppIcon.icns"
    test "$(plutil -extract LitzeVersion raw "$app/Contents/Info.plist")" = "$version"
    ;;
  Linux)
    tar xzf "$archive" -C "$root"
    bin="$root/Litze"
    resources=$bin
    "$bin/install-menu-entry.sh"
    entry="$XDG_DATA_HOME/applications/com.niklasheer.litze.desktop"
    grep -Fx "Exec=\"$bin/litze-desktop\"" "$entry"
    if command -v desktop-file-validate >/dev/null; then desktop-file-validate "$entry"; fi
    "$bin/install-menu-entry.sh" --remove
    test ! -e "$entry"
    ;;
  *) exit 1 ;;
esac
test -s "$resources/LICENSE"
test -s "$resources/THIRD-PARTY-NOTICES.txt"
test "$("$bin/litze" --version)" = "litze $version"
test "$("$bin/litze-desktop" --version)" = "litze-desktop $version"

# The runner may have no display or GPU. Exercise Desktop's start command
# with a real, occupied session so it must consult its sibling before launch.
printf '#!/bin/sh\nexit 99\n' >"$work/bin/litze"
chmod +x "$work/bin/litze"
export PATH="$work/bin:$PATH"
git init -q "$work/project"
cd "$work/project"
echo 'limit: 0, icon: false' >view
git add view
git -c user.name=Example -c user.email=example@example.invalid commit -qm base
"$bin/litze" start ../session api ui
if "$bin/litze-desktop" start ../session api 2>"$work/error"; then exit 1; fi
grep -F 'already exists' "$work/error"
echo 'limit: 2, icon: false' >../session/api/view
echo 'limit: 0, icon: true' >../session/ui/view
"$bin/litze" try ../session first api ui
if [ "${LITZE_RENDER:-0}" = 1 ]; then
  "$bin/litze-desktop" ../session --snap "$work/review.png"
  test -s "$work/review.png"
fi
"$bin/litze" apply ../session first
grep -Fx 'limit: 2, icon: true' view
git diff --cached --exit-code
