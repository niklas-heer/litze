# Build Litze Desktop downloads

The [Desktop packages workflow](../.github/workflows/desktop-packages.yml)
checks out the packaging tools from the selected branch. A separate checkout
of the release tag supplies the CLI, desktop app and Cargo lockfiles.
The workflow builds on Linux x86_64 and Apple Silicon. It can upload
workflow artifacts but has no release write permission.

## Build a tag

Run from the Litze repository with the GitHub CLI. Replace the tag for
a later preview.

```sh
gh workflow run desktop-packages.yml --ref main -f tag=v0.1.0-preview.2
```

Each job extracts the archive into a path with spaces. It checks both
versions and exercises the desktop app with a different `litze` on PATH.
It also combines and applies two agents’ changes in a temporary project.
The Linux job installs and removes a menu entry under a temporary data
directory. The macOS job verifies the signature after extraction.

## Verify the downloads

Download both artifacts from the same successful run into a new directory.
Use the numeric run ID from the workflow URL. The snippet uses `sha256sum`
on Linux and `shasum -a 256` on macOS.

```sh
tag=v0.1.0-preview.2
if command -v sha256sum >/dev/null; then sha256=(sha256sum); else sha256=(shasum -a 256); fi
out=$(mktemp -d)
gh run download "$RUN_ID" --dir "$out"
commit=$(git rev-parse "$tag^{commit}")
(
  set -eu
  cd "$out"
  for platform in linux-x86_64 macos-arm64; do
    (
      cd "litze-$tag-$platform"
      test "$(cat ./*.source-sha)" = "$commit"
      "${sha256[@]}" -c ./*.sha256
    )
  done
  cat ./*/*.sha256 >SHA256SUMS
)
```

Check the workflow revision, source commit, executable architecture and
signing status before publishing. Attach only the two archives and
`SHA256SUMS` to the matching release. Verify the public downloads before
linking them from the homepage and [desktop guide](../docs/desktop.md).

## Build locally

Use a clean source checkout and an empty output directory. You need Git,
the Rust toolchain from that checkout and mise. The build uses cargo-about
0.9.2 to collect third-party notices and needs network access. On macOS
you also need the Apple developer tools.

```sh
bash packaging/build.sh /absolute/path/to/source /absolute/path/to/output
```

Linux builds inherit the host’s glibc requirements. Use the Ubuntu 22.04
runner for published archives. On a host with graphics support, set
`LITZE_RENDER=1` to render a real review during the package check.

The workflow signs the macOS app ad hoc. For Developer ID signing on a
Mac, set `LITZE_SIGN_IDENTITY` to a local signing identity. Apple
notarization and stapling require a separate step. After changing an
archive, repeat the smoke test and regenerate its checksum.

To refresh the app icons after changing [icon.svg](icon.svg), run
`rsvg-convert -w 1024 -h 1024 packaging/icon.svg -o packaging/icon-1024.png`
and repeat with 256 in place of 1024.
