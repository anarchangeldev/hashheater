#!/usr/bin/env bash
# Build the macOS release of HashHeater for a tag: one universal app (Apple
# Silicon + Intel) and a universal command-line tool. See docs/RELEASING.md.
#
#   scripts/build-mac.sh vX.Y.Z            # build and check; no upload
#   scripts/build-mac.sh vX.Y.Z --upload   # ... and upload to the GitHub release
#
# - Builds the exact tag in a separate, clean git worktree (default:
#   <repo>-build next to this checkout; its target/ is kept between runs).
#   Set BUILD_DIR to use another directory.
# - Fails unless Cargo.toml and crates/gui/tauri.conf.json carry the tag's
#   version; every cargo call uses --locked.
# - Remaps local paths ($HOME, cargo home, the build directory) so they don't
#   end up in the published binaries, then scans the binaries and the
#   updater tarball (tar headers too) and fails if a local path is left.
# - No updater signing here: the key never leaves the maintainer's Windows
#   PC. It signs HashHeater_universal.app.tar.gz with sign-and-publish.ps1,
#   checking the SHA-256 printed here.
# - Output: dist/<tag>/, SHA-256 of every file printed and written to
#   dist/SHA256SUMS-<tag>-macos.txt.
set -euo pipefail

usage() { echo "usage: $0 vX.Y.Z [--upload] [--no-fetch]" >&2; exit 2; }
[ $# -ge 1 ] || usage
TAG="$1"; shift
UPLOAD=0; FETCH=1
for a in "$@"; do
  case "$a" in
    --upload) UPLOAD=1 ;;
    --no-fetch) FETCH=0 ;;
    *) usage ;;
  esac
done
[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$ ]] || { echo "not a version tag: $TAG" >&2; exit 2; }
[ "$(uname -s)" = Darwin ] || { echo "run this on a Mac" >&2; exit 1; }

step() { printf '\n\033[36m==> %s\033[0m\n' "$*"; }

REPO="$(cd "$(dirname "$0")/.." && pwd -P)"
TOOLS="$REPO/scripts/release-tools.mjs"
VERSION="${TAG#v}"
TARGET=universal-apple-darwin
BUILD_DIR="${BUILD_DIR:-$REPO-build}"
DIST="$REPO/dist/$TAG"

# ------------------------------------------------------------------ source
step "Source: $TAG in a clean worktree"
[ "$FETCH" = 1 ] && git -C "$REPO" fetch --quiet origin "refs/tags/$TAG:refs/tags/$TAG"
COMMIT="$(git -C "$REPO" rev-parse --verify --quiet "refs/tags/$TAG^{commit}")" || { echo "tag $TAG not found" >&2; exit 1; }
if [ ! -e "$BUILD_DIR/.git" ]; then
  git -C "$REPO" worktree add --detach "$BUILD_DIR" "$COMMIT"
else
  git -C "$BUILD_DIR" checkout --quiet --force --detach "$COMMIT"
fi
# Everything not in the tag goes, except the build cache.
git -C "$BUILD_DIR" clean -ffdxq -e /target/
[ -z "$(git -C "$BUILD_DIR" status --porcelain)" ] || { echo "build worktree is not clean" >&2; exit 1; }
[ "$(git -C "$BUILD_DIR" rev-parse HEAD)" = "$COMMIT" ] || { echo "build worktree is not at $COMMIT" >&2; exit 1; }
BUILD_DIR="$(cd "$BUILD_DIR" && pwd -P)"
echo "  $BUILD_DIR at $COMMIT"

# The version is not patched here (that would break --locked): it must be in the tag.
cargo_v="$(sed -nE 's/^version = "(.*)"/\1/p' "$BUILD_DIR/Cargo.toml" | head -1)"
tauri_v="$(node -p "require('$BUILD_DIR/crates/gui/tauri.conf.json').version")"
if [ "$cargo_v" != "$VERSION" ] || [ "$tauri_v" != "$VERSION" ]; then
  echo "tag $TAG but Cargo.toml says $cargo_v and tauri.conf.json says $tauri_v" >&2; exit 1
fi

# ------------------------------------------------------------------ environment
CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_HOME_DIR="${RUSTUP_HOME:-$HOME/.rustup}"
# rustc: when several prefixes match, the last one wins, so the most specific comes last.
flags=(
  "--remap-path-prefix=$HOME=~"
  "--remap-path-prefix=$RUSTUP_HOME_DIR=/rustup"
  "--remap-path-prefix=$CARGO_HOME_DIR=/cargo"
  "--remap-path-prefix=$BUILD_DIR=."
)
# Encoded form: separated by 0x1F, so paths with spaces survive.
CARGO_ENCODED_RUSTFLAGS="$(IFS=$'\x1f'; echo "${flags[*]}")"
export CARGO_ENCODED_RUSTFLAGS
unset RUSTFLAGS TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD
export CI=true
# No AppleDouble (._*) files or extended attributes in tarballs.
export COPYFILE_DISABLE=1

# ------------------------------------------------------------------ build
step "Rust targets"
rustup target add aarch64-apple-darwin x86_64-apple-darwin

step "UI dependencies (npm ci)"
(cd "$BUILD_DIR/ui" && npm ci --no-audit --no-fund)
TAURI_CLI="$BUILD_DIR/ui/node_modules/@tauri-apps/cli/tauri.js"

step "Desktop app: universal .app + .dmg"
(cd "$BUILD_DIR/crates/gui" && node "$TAURI_CLI" build --target "$TARGET" \
  --config '{"bundle":{"createUpdaterArtifacts":false}}' -- --locked)

step "Command-line tool (universal, with the dashboard embedded)"
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  (cd "$BUILD_DIR" && cargo build --release --locked -p hashheater --features embed-ui --target "$t")
done

# ------------------------------------------------------------------ collect
step "Collect into $DIST"
rm -rf "$DIST"; mkdir -p "$DIST"
BUNDLE="$BUILD_DIR/target/$TARGET/release/bundle"
APP="$BUNDLE/macos/HashHeater.app"
[ -d "$APP" ] || { echo "no $APP" >&2; exit 1; }
DMG="$(ls "$BUNDLE"/dmg/*_"$VERSION"_universal.dmg 2>/dev/null | head -1 || true)"
[ -n "$DMG" ] || { echo "no .dmg for $VERSION" >&2; exit 1; }
cp "$DMG" "$DIST/"
# Updater bundle, as Tauri would make it; no owner names in the tar headers.
tar -czf "$DIST/HashHeater_universal.app.tar.gz" --uid 0 --gid 0 --numeric-owner \
  -C "$BUNDLE/macos" HashHeater.app
lipo -create -output "$DIST/hashheater-universal-apple-darwin" \
  "$BUILD_DIR/target/aarch64-apple-darwin/release/hashheater" \
  "$BUILD_DIR/target/x86_64-apple-darwin/release/hashheater"
lipo -info "$DIST/hashheater-universal-apple-darwin"

# ------------------------------------------------------------------ check
step "No local paths in the binaries"
(cd "$BUILD_DIR" && node "$TOOLS" scan --forbid "$BUILD_DIR" --forbid "$REPO" "$APP/Contents/MacOS" "$DIST")

step "SHA-256"
SUMS="$REPO/dist/SHA256SUMS-$TAG-macos.txt"
(cd "$DIST" && shasum -a 256 -- *) | tee "$SUMS" | sed 's/^/  /'

# ------------------------------------------------------------------ upload
if [ "$UPLOAD" = 1 ]; then
  step "Upload to the $TAG release"
  gh release upload "$TAG" --clobber --repo anarchangeldev/hashheater "$DIST"/*
  echo
  echo "Uploaded. On the Windows PC with the signing key, run:"
  sha="$(cd "$DIST" && shasum -a 256 HashHeater_universal.app.tar.gz | cut -d' ' -f1)"
  echo "  .\\scripts\\sign-and-publish.ps1 -Tag $TAG -Sha256 @{ 'HashHeater_universal.app.tar.gz' = '$sha' }"
else
  echo
  echo "Dry run: nothing uploaded. Files are in $DIST"
fi
