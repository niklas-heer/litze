#!/bin/bash
# Package prebuilt Litze release binaries for the host platform.
#
#   bash packaging/package.sh SOURCE_DIR OUTPUT_DIR NOTICES_FILE
#
# SOURCE_DIR    Litze checkout whose target/release holds litze and
#               litze-desktop, built for the version in its Cargo.toml.
# OUTPUT_DIR    Directory that receives the archive. Created if missing.
# NOTICES_FILE  Third-party license notices for both executables.
#
# Linux x86_64:        litze-VERSION-linux-x86_64.tar.gz with Litze/ inside.
# macOS Apple Silicon: Litze-VERSION-macos-arm64.zip with Litze.app inside,
#                      signed ad hoc unless LITZE_SIGN_IDENTITY names a
#                      Developer ID identity (then hardened and timestamped).
#
# Builds nothing and uses no network. SOURCE_DATE_EPOCH, if set, fixes
# archive timestamps on Linux. Runs on macOS bash 3.2 and Linux bash.
set -euo pipefail

die() { echo "package.sh: $1" >&2; exit "${2:-1}"; }

[ $# -eq 3 ] || { echo "Usage: bash packaging/package.sh SOURCE_DIR OUTPUT_DIR NOTICES_FILE" >&2; exit 64; }
source_dir="$1" output_dir="$2" notices="$3"
for path in "$source_dir" "$output_dir" "$notices"; do
  case "$path" in /*) ;; *) die "paths must be absolute: $path" 64 ;; esac
done
[ -d "$source_dir" ] || die "missing source directory $source_dir" 66
[ -f "$notices" ] && [ -s "$notices" ] || die "missing or empty notices file $notices" 66

packaging=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
license="$source_dir/LICENSE"
cli="$source_dir/target/release/litze"
desktop="$source_dir/target/release/litze-desktop"
for file in "$license" "$packaging/icon-1024.png" "$packaging/icon-256.png"; do
  [ -f "$file" ] || die "missing $file" 66
done
for file in "$cli" "$desktop"; do
  [ -f "$file" ] && [ -x "$file" ] || die "missing executable $file" 66
done

# The version comes from the first version key of [package] only.
version="$(awk '
  /^\[/ { in_package = ($0 == "[package]"); next }
  in_package && /^version[ \t]*=/ {
    sub(/^version[ \t]*=[ \t]*"/, ""); sub(/".*$/, ""); print; exit
  }' "$source_dir/Cargo.toml")"
version_re='^([0-9]+)\.([0-9]+)\.([0-9]+)(-preview\.([0-9]+))?$'
[[ "$version" =~ $version_re ]] || die "unsupported version '$version' in Cargo.toml" 65
major="${BASH_REMATCH[1]}" minor="${BASH_REMATCH[2]}" patch="${BASH_REMATCH[3]}"
preview="${BASH_REMATCH[5]:-}"
short_version="$major.$minor.$patch"

# Both executables must report exactly this version.
check_version() {
  local got
  got="$("$1" --version 2>/dev/null)" || die "$1 --version failed" 65
  [ "$got" = "$2 $version" ] || die "$1 reports '$got', expected '$2 $version'" 65
}
check_version "$cli" litze
check_version "$desktop" litze-desktop

# Read N bytes at OFFSET as lowercase hex without separators.
hex_at() { od -An -tx1 -j "$2" -N "$3" "$1" | tr -d ' \n'; }

# Check a PNG's signature and IHDR size.
check_png() {
  local want
  want="$(printf '%08x%08x' "$2" "$2")"
  [ "$(hex_at "$1" 0 8)" = 89504e470d0a1a0a ] || die "$1 is not a PNG" 65
  [ "$(hex_at "$1" 16 8)" = "$want" ] || die "$1 must be $2x$2 pixels" 65
}
check_png "$packaging/icon-1024.png" 1024
check_png "$packaging/icon-256.png" 256

mkdir -p "$output_dir"
work="$(mktemp -d "${TMPDIR:-/tmp}/litze-package.XXXXXX")"
trap 'rm -rf "$work"' EXIT

# Move a finished archive into place without leaving a partial file behind.
publish() {
  local tmp="$output_dir/.$2.$$"
  cp "$1" "$tmp"
  mv -f "$tmp" "$output_dir/$2"
  echo "Packaged $output_dir/$2"
}

package_linux() {
  local file
  for file in "$cli" "$desktop"; do
    # ELF, 64-bit, little-endian; e_machine 0x3e is x86-64.
    [ "$(hex_at "$file" 0 6)" = 7f454c460201 ] && [ "$(hex_at "$file" 18 2)" = 3e00 ] ||
      die "$file is not a Linux x86_64 executable" 65
  done
  local name="litze-$version-linux-x86_64.tar.gz"
  local root="$work/Litze"
  mkdir -p "$root"
  install -m 755 "$cli" "$root/litze"
  install -m 755 "$desktop" "$root/litze-desktop"
  install -m 755 "$packaging/linux/install-menu-entry.sh" "$root/install-menu-entry.sh"
  install -m 644 "$packaging/icon-256.png" "$root/litze.png"
  install -m 644 "$license" "$root/LICENSE"
  install -m 644 "$notices" "$root/THIRD-PARTY-NOTICES.txt"
  sed "s/@VERSION@/$version/g" "$packaging/linux/README.txt" >"$root/README.txt"
  chmod 644 "$root/README.txt"
  chmod 755 "$root"

  if tar --version 2>/dev/null | grep -q 'GNU tar'; then
    local mtime="@${SOURCE_DATE_EPOCH:-$(date +%s)}"
    (cd "$work" && tar --sort=name --owner=0 --group=0 --numeric-owner \
      --mtime="$mtime" --format=gnu -cf - Litze) | gzip -9n >"$work/$name"
  else
    (cd "$work" && tar -cf - Litze) | gzip -9n >"$work/$name"
  fi
  gzip -t "$work/$name"
  publish "$work/$name" "$name"
}

package_macos() {
  local file
  for file in "$cli" "$desktop"; do
    # Mach-O 64-bit little-endian, CPU type arm64 (0x0100000c).
    [ "$(hex_at "$file" 0 8)" = cffaedfe0c000001 ] ||
      die "$file is not a thin macOS arm64 executable" 65
  done
  (( major <= 99 && minor <= 99 && patch <= 99 )) || die "version $version is too large" 65
  # CFBundleVersion must be numeric and must sort previews before the
  # release: 0.1.0-preview.2 -> 1.0.2, 0.1.0 -> 1.0.100.
  local build=100 is_preview=false
  if [ -n "$preview" ]; then
    (( preview >= 1 && preview <= 99 )) || die "preview number must be 1-99" 65
    build="$preview" is_preview=true
  fi
  local bundle_version="$((major * 100 + minor)).$patch.$build"

  local iconset="$work/AppIcon.iconset" pts dbl
  mkdir -p "$iconset"
  for pts in 16 32 128 256 512; do
    dbl=$((pts * 2))
    sips -z "$pts" "$pts" "$packaging/icon-1024.png" --out "$iconset/icon_${pts}x${pts}.png" >/dev/null
    sips -z "$dbl" "$dbl" "$packaging/icon-1024.png" --out "$iconset/icon_${pts}x${pts}@2x.png" >/dev/null
  done

  local app="$work/Litze.app"
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
  iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"
  install -m 755 "$desktop" "$app/Contents/MacOS/litze-desktop"
  install -m 755 "$cli" "$app/Contents/MacOS/litze"
  install -m 644 "$license" "$app/Contents/Resources/LICENSE"
  install -m 644 "$notices" "$app/Contents/Resources/THIRD-PARTY-NOTICES.txt"
  sed -e "s/@SHORT_VERSION@/$short_version/g" -e "s/@BUNDLE_VERSION@/$bundle_version/g" \
    -e "s/@VERSION@/$version/g" -e "s/@PREVIEW@/$is_preview/g" \
    "$packaging/Info.plist" >"$app/Contents/Info.plist"
  printf 'APPL????' >"$app/Contents/PkgInfo"
  plutil -lint -s "$app/Contents/Info.plist"
  [ "$(plutil -extract CFBundleVersion raw "$app/Contents/Info.plist")" = "$bundle_version" ] ||
    die "Info.plist did not take the bundle version" 65

  # Sign nested code first, then the bundle, which seals the main executable.
  local identity="${LITZE_SIGN_IDENTITY:--}"
  if [ "$identity" = - ]; then
    codesign --force --sign - --timestamp=none "$app/Contents/MacOS/litze"
    codesign --force --sign - --timestamp=none "$app"
  else
    codesign --force --sign "$identity" --options runtime --timestamp "$app/Contents/MacOS/litze"
    codesign --force --sign "$identity" --options runtime --timestamp "$app"
  fi
  codesign --verify --strict --verbose=2 "$app/Contents/MacOS/litze"
  codesign --verify --deep --strict --verbose=2 "$app"
  "$app/Contents/MacOS/litze" --version >/dev/null
  "$app/Contents/MacOS/litze-desktop" --version >/dev/null

  local name="Litze-$version-macos-arm64.zip"
  ditto -c -k --sequesterRsrc --keepParent "$app" "$work/$name"
  local check="$work/check"
  mkdir -p "$check"
  ditto -x -k "$work/$name" "$check"
  codesign --verify --deep --strict "$check/Litze.app"
  publish "$work/$name" "$name"
}

case "$(uname -s)/$(uname -m)" in
  Linux/x86_64) package_linux ;;
  Darwin/arm64) package_macos ;;
  *) die "unsupported host $(uname -s)/$(uname -m); package on Linux x86_64 or macOS arm64" 69 ;;
esac
