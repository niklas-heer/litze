#!/usr/bin/env bash
# Build, package and smoke-test one Litze desktop archive for this host.
#
# Usage: bash packaging/build.sh SOURCE_DIR OUTPUT_DIR
#
# SOURCE_DIR is a Litze checkout (usually a release tag). The release
# binaries land in SOURCE_DIR/target. OUTPUT_DIR receives the archive plus
# two provenance files:
#   <archive>.sha256      sha256sum-style checksum of the archive
#   <archive>.source-sha  Git commit of SOURCE_DIR the archive was built from
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: bash packaging/build.sh SOURCE_DIR OUTPUT_DIR" >&2
  exit 2
fi

tools_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source_dir=$(cd "$1" && pwd)
mkdir -p "$2"
output_dir=$(cd "$2" && pwd)

package_version() {
  sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' "$1" | head -n 1
}

version=$(package_version "$source_dir/Cargo.toml")
desktop_version=$(package_version "$source_dir/desktop/Cargo.toml")
if [ -z "$version" ]; then
  echo "build: no package version in $source_dir/Cargo.toml" >&2
  exit 1
fi
if [ "$version" != "$desktop_version" ]; then
  echo "build: litze is $version but litze-desktop is ${desktop_version:-missing}" >&2
  exit 1
fi

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) archive="litze-$version-linux-x86_64.tar.gz" ;;
  Darwin-arm64)
    archive="Litze-$version-macos-arm64.zip"
    export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-14.0}"
    ;;
  *)
    echo "build: unsupported host $(uname -s) $(uname -m)" >&2
    exit 1
    ;;
esac

source_sha=$(git -C "$source_dir" rev-parse --verify HEAD)

# Strip release binaries by default. Keep the same settings locally and on CI.
export CARGO_PROFILE_RELEASE_STRIP="${CARGO_PROFILE_RELEASE_STRIP:-symbols}"
export CARGO_PROFILE_RELEASE_OPT_LEVEL="${CARGO_PROFILE_RELEASE_OPT_LEVEL:-2}"
export CARGO_PROFILE_RELEASE_DEBUG="${CARGO_PROFILE_RELEASE_DEBUG:-0}"

# Generate notices first so a missing license fails before the long build.
work=$(mktemp -d "${TMPDIR:-/tmp}/litze-build.XXXXXX")
trap 'rm -rf "$work"' EXIT
notices="$work/THIRD-PARTY-NOTICES.txt"
bash "$tools_dir/notices.sh" "$source_dir" "$notices"

# Run cargo from SOURCE_DIR so rustup honours its rust-toolchain.toml.
(
  cd "$source_dir"
  cargo build --release --locked --bin litze --target-dir "$source_dir/target"
  cargo build --release --locked --manifest-path desktop/Cargo.toml \
    --bin litze-desktop --target-dir "$source_dir/target"
)

bash "$tools_dir/package.sh" "$source_dir" "$output_dir" "$notices"

if [ ! -f "$output_dir/$archive" ]; then
  echo "build: package.sh did not produce $output_dir/$archive" >&2
  exit 1
fi

bash "$tools_dir/smoke.sh" "$output_dir/$archive" "$version"

(
  cd "$output_dir"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$archive" > "$archive.sha256"
  else
    shasum -a 256 "$archive" > "$archive.sha256"
  fi
)
printf '%s\n' "$source_sha" > "$output_dir/$archive.source-sha"

echo "build: $output_dir/$archive ($source_sha)"
