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
# fonts, cursor images and Unicode tables into the desktop binary and adapts
# accessibility code; this script appends their notices from the locked Rune
# checkout, and fails if any expected file is missing so a Rune update cannot
# silently drop them.
#
# Part 4 lists where to get the source of every MPL-2.0 crate, and is left out
# when there are none. The script derives the list from `cargo metadata
# --locked` for both graphs, checks it against cargo-about's output, and fails
# if such a crate comes from a source other than crates.io or a pinned Git
# revision.
#
# Set CARGO_ABOUT to a cargo-about 0.9.2 binary to skip `mise exec`. The
# script uses jq from PATH, or runs jq through mise if it is missing.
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

if command -v jq >/dev/null; then
	jq=(jq)
else
	command -v mise >/dev/null || die "jq is not installed (or install mise)"
	jq=(mise exec jq@1.7.1 -- jq)
fi
"${jq[@]}" --version >/dev/null || die "cannot run jq"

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
inter=crates/rune-text-fonts/assets/Inter-LICENSE.txt
plex=crates/rune-text-fonts/assets/IBMPlexMono-LICENSE.txt
default_fonts=crates/rune-text-fonts/src/fonts/default_fonts.rs
a11y_notices=crates/rune-a11y/THIRD_PARTY_NOTICES.md
unicode_tables=crates/rune-unicode/src/tables/ascii.rs
rune_notices=THIRD_PARTY_NOTICES.md
for f in "$inter" "$plex" "$default_fonts" "$a11y_notices" "$unicode_tables" "$rune_notices" crates/rune-el/src/input/cursor.rs; do
	need "$f"
done
grep -q 'Inter-Regular.ttf' "$rune_root/$default_fonts" || die "Rune no longer embeds Inter; review the notices"
grep -q 'IBMPlexMono-Regular.ttf' "$rune_root/$default_fonts" || die "Rune no longer embeds IBM Plex Mono; review the notices"
grep -q '^This Font Software is licensed under the SIL Open Font License, Version 1.1.' "$rune_root/$inter" || die "unexpected $inter"

# The Chromium cursor section of Rune's own notices, up to the next separator.
awk '/^## [0-9]+\. Chromium Windows Cursor Bitmaps/{p=1} p&&/^---$/{exit} p' \
	"$rune_root/$rune_notices" >"$work/cursors.md"
grep -q 'Copyright 2015 The Chromium Authors' "$work/cursors.md" || die "Chromium cursor notice not found in Rune's $rune_notices"

# The full Unicode notice heads each generated table, as a comment.
awk '/^\/\/ UNICODE LICENSE V3/{p=1} p&&!/^\/\//{exit} p' "$rune_root/$unicode_tables" |
	sed 's/^\/\/ \{0,1\}//' >"$work/unicode.txt"
grep -q 'Unicode, Inc.' "$work/unicode.txt" || die "Unicode notice not found in $unicode_tables"
grep -q 'AccessKit Authors' "$rune_root/$a11y_notices" || die "AccessKit notice not found in $a11y_notices"

# MPL-2.0 crates: walk the normal (non-dev, non-build) dependencies of each
# package for the targets in about.toml, like cargo-about does, and keep every
# crate whose license mentions MPL.
targets=$(sed -n 's/^targets = \[\(.*\)\]$/\1/p' "$config" | tr -d '" ' | tr ',' ' ')
[ -n "$targets" ] || die "no targets in $config"
platforms=()
for t in $targets; do
	platforms+=(--filter-platform "$t")
done
cat >"$work/mpl.jq" <<'JQ'
(.resolve.nodes
  | map({key: .id, value: [.deps[] | select(any(.dep_kinds[]; .kind == null)) | .pkg]})
  | from_entries) as $graph
| (.packages | map({key: .id, value: .}) | from_entries) as $pkgs
| {seen: {}, todo: [.resolve.root // empty]}
| until(.todo | length == 0;
    .todo[0] as $id
    | .todo |= .[1:]
    | if .seen[$id] then . else .seen[$id] = true | .todo += $graph[$id] end)
| .seen | keys[] | $pkgs[.]
| select((.license // "") | test("MPL"))
| [.name, .version, .license, (.source // "none"), (.repository // "")]
| @tsv
JQ
: >"$work/mpl.tsv"
for manifest in "$source_dir/Cargo.toml" "$source_dir/desktop/Cargo.toml"; do
	cargo metadata --locked --format-version 1 "${platforms[@]}" --manifest-path "$manifest" \
		>"$work/graph.json" || die "cargo metadata failed for $manifest"
	"${jq[@]}" -e '.resolve.root != null' "$work/graph.json" >/dev/null || die "no root package in $manifest"
	"${jq[@]}" -r -f "$work/mpl.jq" "$work/graph.json" >>"$work/mpl.tsv" || die "cannot list MPL crates for $manifest"
done
sort -u -o "$work/mpl.tsv" "$work/mpl.tsv"

# Every crate cargo-about files under MPL-2.0 must have a source entry.
awk '/\(MPL-2\.0\)$/{p=1; next} p&&/^  - /{print $2" "$3; seen=1; next} p&&seen{p=0; seen=0}' \
	"$work/cli.txt" "$work/desktop.txt" | sort -u >"$work/about-mpl.txt"
cut -f1,2 "$work/mpl.tsv" | tr '\t' ' ' | sort -u >"$work/meta-mpl.txt"
missing=$(comm -23 "$work/about-mpl.txt" "$work/meta-mpl.txt")
[ -z "$missing" ] || die "cargo-about lists MPL-2.0 crates that cargo metadata missed: $missing"

crates_io='registry+https://github.com/rust-lang/crates.io-index'
while IFS=$'\t' read -r name version license source repository; do
	printf -- '- %s %s (%s)\n' "$name" "$version" "$license"
	case $source in
	"$crates_io")
		printf '  Source: https://crates.io/crates/%s/%s\n' "$name" "$version"
		printf '  Download: https://crates.io/api/v1/crates/%s/%s/download\n' "$name" "$version"
		;;
	git+*'#'*)
		url=${source#git+}
		rev=${url##*#}
		url=${url%%#*}
		url=${url%%\?*}
		[ -n "$rev" ] && [ -n "$url" ] || die "cannot read the Git source of MPL crate $name $version: $source"
		printf '  Source: %s at revision %s\n' "$url" "$rev"
		;;
	*)
		die "MPL crate $name $version has an unsupported source '$source'; add its source link to Part 4"
		;;
	esac
	[ -z "$repository" ] || printf '  Upstream repository: %s\n' "$repository"
done <"$work/mpl.tsv" >"$work/mpl.txt"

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
	printf '\n%s\nPart 3: Fonts, images, data and adapted code in Rune\n%s\n\n' "$rule" "$rule"
	printf -- '------------------------------------------------------------------------------\n'
	printf 'Inter (Inter-Regular, Inter-Medium, Inter-SemiBold)\n\n'
	cat "$rune_root/$inter"
	printf '\n------------------------------------------------------------------------------\n'
	printf 'IBM Plex Mono (IBMPlexMono-Regular)\n\n'
	cat "$rune_root/$plex"
	printf '\n------------------------------------------------------------------------------\n'
	sed 's/^## [0-9]*\. //' "$work/cursors.md"
	printf '\n------------------------------------------------------------------------------\n'
	printf 'Unicode data tables (rune-unicode)\n\n'
	cat "$work/unicode.txt"
	printf '\n------------------------------------------------------------------------------\n'
	printf 'Accessibility code adapted by Rune (rune-a11y). Part 1 has the Apache-2.0 text.\n\n'
	cat "$rune_root/$a11y_notices"
	printf '\n'
	if [ -s "$work/mpl.tsv" ]; then
		printf '\n%s\nPart 4: Source code for MPL-2.0 components\n%s\n\n' "$rule" "$rule"
		printf 'The crates below are licensed under the Mozilla Public License 2.0\n'
		printf '(MPL-2.0), reproduced in Parts 1 and 2. Litze distributes them\n'
		printf 'unmodified, at the exact versions pinned in Cargo.lock and\n'
		printf 'desktop/Cargo.lock at https://github.com/niklas-heer/litze. You can get\n'
		printf 'the source code of each version from the links below.\n\n'
		cat "$work/mpl.txt"
	fi
} >"$work/notices.txt"

# Sanity checks: both graphs, both platforms, Rune, any MPL-2.0 sources and no
# template leftovers or HTML escapes.
check() {
	grep -q -F -- "$1" "$work/notices.txt" || die "generated notices lack '$1'"
}
check '  - similar '
check '  - rune-text '
check '  - rune-objc '
check '  - rune-wayland '
check 'Copyright (c) 2026 Anomaly'
check 'The Inter Project Authors'
check 'IBM Corp.'
check 'The Chromium Authors'
check 'UNICODE LICENSE V3'
check 'The AccessKit Authors'
if [ -s "$work/mpl.tsv" ]; then
	check 'Part 4: Source code for MPL-2.0 components'
fi
if grep -q -F '{{' "$work/notices.txt"; then
	die "generated notices contain unrendered template text"
fi
if grep -q -F '&quot;' "$work/notices.txt"; then
	die "generated notices contain HTML-escaped text"
fi

mv "$work/notices.txt" "$notices_file"
printf 'notices: wrote %s\n' "$notices_file" >&2
