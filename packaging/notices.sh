#!/usr/bin/env bash
# Generate the third-party license notices shipped with Litze release packages.
#
# Usage: bash packaging/notices.sh SOURCE_DIR NOTICES_FILE
#
# SOURCE_DIR is a Litze checkout (absolute path) and NOTICES_FILE the absolute
# path of the plain-text notices to write. The notices cover the `litze` CLI
# (Cargo.toml, Cargo.lock) and Litze Desktop (desktop/Cargo.toml,
# desktop/Cargo.lock) for both x86_64 Linux and arm64 macOS, so the same file
# can ship in either package. Run it on x86_64 Linux or arm64 macOS with Rust
# and mise installed; it needs network access the first time to fetch crates
# and the pinned upstream license files.
#
# cargo-about covers every crate in both dependency graphs. Rune also embeds
# fonts and cursor images into the desktop binary; this script appends their
# notices from the locked Rune checkout, and fails if any expected file is
# missing so a Rune update cannot silently drop them.
#
# Set CARGO_ABOUT to a cargo-about 0.9.2 binary to skip `mise exec`.
set -euo pipefail

cargo_about_version=0.9.2

die() {
	printf 'notices: %s\n' "$*" >&2
	exit 1
}

[ "$#" -eq 2 ] || die "usage: bash packaging/notices.sh SOURCE_DIR NOTICES_FILE"
source_dir=$1
notices_file=$2
case $source_dir in /*) ;; *) die "SOURCE_DIR must be an absolute path: $source_dir" ;; esac
case $notices_file in /*) ;; *) die "NOTICES_FILE must be an absolute path: $notices_file" ;; esac
[ -f "$source_dir/Cargo.toml" ] && [ -f "$source_dir/Cargo.lock" ] || die "no Cargo.toml and Cargo.lock in $source_dir"
[ -f "$source_dir/desktop/Cargo.toml" ] && [ -f "$source_dir/desktop/Cargo.lock" ] || die "no desktop/Cargo.toml and desktop/Cargo.lock in $source_dir"
[ -d "$(dirname "$notices_file")" ] || die "output directory does not exist: $(dirname "$notices_file")"
command -v cargo >/dev/null || die "cargo is not installed"

packaging_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
config=$packaging_dir/about.toml
template=$packaging_dir/notices.hbs
[ -f "$config" ] && [ -f "$template" ] || die "missing about.toml or notices.hbs next to $0"

if [ -n "${CARGO_ABOUT:-}" ]; then
	cargo_about=("$CARGO_ABOUT")
else
	command -v mise >/dev/null || die "mise is not installed (or set CARGO_ABOUT)"
	cargo_about=(mise exec "github:EmbarkStudios/cargo-about@$cargo_about_version" -- cargo-about)
fi
got=$("${cargo_about[@]}" --version) || die "cannot run cargo-about"
[ "$got" = "cargo-about $cargo_about_version" ] || die "expected cargo-about $cargo_about_version, got '$got'"

work=$(mktemp -d "${TMPDIR:-/tmp}/litze-notices.XXXXXX")
trap 'rm -rf "$work"' EXIT

# Both packages ship on both platforms; about.toml lists the target triples.
about() {
	# One config serves both graphs, so cargo-about warns about clarifications
	# for crates the other graph uses. Show its log only when it fails.
	if ! "${cargo_about[@]}" generate --locked --fail \
		--config "$config" --manifest-path "$1" --output-file "$2" "$template" \
		2>"$work/about.log"; then
		cat "$work/about.log" >&2
		die "cargo-about failed for $1"
	fi
}
about "$source_dir/Cargo.toml" "$work/cli.txt"
about "$source_dir/desktop/Cargo.toml" "$work/desktop.txt"

# Locate the locked Rune checkout through Cargo instead of guessing its path.
cargo metadata --locked --format-version 1 --manifest-path "$source_dir/desktop/Cargo.toml" \
	>"$work/metadata.json" || die "cargo metadata failed for desktop/Cargo.toml"
rune_manifest=$(grep -o '"manifest_path":"[^"]*/crates/rune/Cargo.toml"' "$work/metadata.json" | head -n 1 | sed 's/^"manifest_path":"//; s/"$//')
[ -n "$rune_manifest" ] || die "Rune is not in the desktop dependency graph"
rune_root=$(cd "$(dirname "$rune_manifest")/../.." && pwd -P)
rune_rev=$(sed -n 's/^source = "git+https:\/\/github.com\/anomalyco\/rune?rev=\([0-9a-f]*\)#.*/\1/p' "$source_dir/desktop/Cargo.lock" | head -n 1)
[ -n "$rune_rev" ] || die "no locked Rune revision in desktop/Cargo.lock"

need() {
	[ -f "$rune_root/$1" ] || die "Rune $rune_rev no longer has $1; review the embedded asset notices"
}
inter=crates/rune/assets/Inter-LICENSE.txt
plex=crates/rune/assets/IBMPlexMono-LICENSE.txt
cantarell=vendor/sctk-adwaita/src/title/Cantarell-Regular.ttf
rune_notices=THIRD_PARTY_NOTICES.md
for f in "$inter" "$plex" "$cantarell" "$rune_notices" crates/rune-text/src/fonts/default_fonts.rs crates/rune/src/input/cursor.rs; do
	need "$f"
done
grep -q 'Inter-Regular.ttf' "$rune_root/crates/rune-text/src/fonts/default_fonts.rs" || die "Rune no longer embeds Inter; review the notices"
grep -q 'IBMPlexMono-Regular.ttf' "$rune_root/crates/rune-text/src/fonts/default_fonts.rs" || die "Rune no longer embeds IBM Plex Mono; review the notices"
grep -q 'include_bytes!("Cantarell-Regular.ttf")' "$rune_root/vendor/sctk-adwaita/src/title/ab_glyph_renderer.rs" || die "sctk-adwaita no longer embeds Cantarell; review the notices"
grep -q '^This Font Software is licensed under the SIL Open Font License, Version 1.1.' "$rune_root/$inter" || die "unexpected $inter"

# The Chromium cursor section of Rune's own notices, up to the next separator.
awk '/^## [0-9]+\. Chromium Windows Cursor Bitmaps/{p=1} p&&/^---$/{exit} p' \
	"$rune_root/$rune_notices" >"$work/cursors.md"
grep -q 'Copyright 2015 The Chromium Authors' "$work/cursors.md" || die "Chromium cursor notice not found in Rune's $rune_notices"

rule='=============================================================================='
{
	printf 'Third-party notices for Litze\n\n'
	printf 'Litze is distributed under the MIT License (see LICENSE). The Litze command\n'
	printf 'line tool and Litze Desktop include the third-party software listed below,\n'
	printf 'for x86_64 Linux and arm64 macOS builds. Each license text is reproduced as\n'
	printf 'published by the crate or its upstream repository.\n\n'
	printf '%s\nPart 1: litze command line tool\n%s\n\n' "$rule" "$rule"
	cat "$work/cli.txt"
	printf '\n%s\nPart 2: Litze Desktop\n%s\n\n' "$rule" "$rule"
	printf 'Litze Desktop includes the litze library above and the following crates,\n'
	printf 'including the Rune UI framework (https://github.com/anomalyco/rune,\n'
	printf 'revision %s).\n\n' "$rune_rev"
	cat "$work/desktop.txt"
	printf '\n%s\nPart 3: Fonts and images embedded in Litze Desktop by Rune\n%s\n\n' "$rule" "$rule"
	printf -- '------------------------------------------------------------------------------\n'
	printf 'Inter (Inter-Regular, Inter-Medium, Inter-SemiBold)\n\n'
	cat "$rune_root/$inter"
	printf '\n------------------------------------------------------------------------------\n'
	printf 'IBM Plex Mono (IBMPlexMono-Regular)\n\n'
	cat "$rune_root/$plex"
	printf '\n------------------------------------------------------------------------------\n'
	printf 'Cantarell (Cantarell-Regular, Linux window title bar via sctk-adwaita)\n\n'
	printf 'Copyright (c) 2009-2011, Understanding Limited (dave@understandinglimited.com),\n'
	printf 'Copyright (c) 2010-2011, Jakub Steiner (jimmac@gmail.com).\n\n'
	# Same SIL Open Font License 1.1 text as shipped with Inter, without its copyright line.
	sed -n '/^This Font Software is licensed under the SIL Open Font License/,$p' "$rune_root/$inter"
	printf '\n------------------------------------------------------------------------------\n'
	sed 's/^## [0-9]*\. //' "$work/cursors.md"
} >"$work/notices.txt"

# Sanity checks: both graphs, both platforms, Rune and no template leftovers.
check() {
	grep -q -F -- "$1" "$work/notices.txt" || die "generated notices lack '$1'"
}
check '  - similar '
check '  - rune-text '
check '  - objc2-app-kit '
check '  - wayland-client '
check 'Copyright (c) 2026 Anomaly'
check 'The Inter Project Authors'
check 'IBM Corp.'
check 'The Chromium Authors'
if grep -q -F '{{' "$work/notices.txt"; then
	die "generated notices contain unrendered template text"
fi

mv "$work/notices.txt" "$notices_file"
printf 'notices: wrote %s\n' "$notices_file" >&2
