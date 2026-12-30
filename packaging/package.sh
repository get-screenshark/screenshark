#!/bin/bash
# Builds the command line for this Mac or Linux computer and packs it, with the FFmpeg
# libraries it loads (LGPL builds, replaceable: they're separate files in lib/) and the
# licenses of what's in it:
#   packaging/package.sh      → dist/screenshark-cli-<version>-<macos|linux>-<arm64|x64>.tar.gz
# macOS builds FFmpeg first (build-ffmpeg-macos.sh); Linux needs FFMPEG_DIR, an unpacked shared
# LGPL build, and patchelf. Both need cargo-about (cargo install cargo-about --features cli).
# macOS signs with SIGN_IDENTITY (a Developer ID; ad hoc without one) and notarizes with
# APPLE_ID, APPLE_TEAM_ID and APPLE_APP_PASSWORD when they're set.
set -euo pipefail
cd "$(dirname "$0")/.."
version="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
case "$(uname -m)" in arm64 | aarch64) arch=arm64 ;; x86_64) arch=x64 ;; *) echo "Unsupported: $(uname -m)" >&2; exit 1 ;; esac
case "$(uname -s)" in Darwin) os=macos ;; Linux) os=linux ;; *) echo "Unsupported: $(uname -s)" >&2; exit 1 ;; esac
name="screenshark-cli-$version-$os-$arch"
stage="dist/$name"
rm -rf "$stage" "dist/$name.tar.gz"
mkdir -p "$stage/lib" "$stage/licenses"

if [ "$os" = macos ]; then
    export FFMPEG_ROOT="${FFMPEG_ROOT:-$PWD/build/ffmpeg}" FFMPEG_VERSION="${FFMPEG_VERSION:-8.1.3}"
    packaging/build-ffmpeg-macos.sh
    export PKG_CONFIG_PATH="$FFMPEG_ROOT/macos-$(uname -m)-$FFMPEG_VERSION/lib/pkgconfig"
    export MACOSX_DEPLOYMENT_TARGET=15.0
    tar -xJOf "$FFMPEG_ROOT/src/ffmpeg-$FFMPEG_VERSION.tar.xz" \
        "ffmpeg-$FFMPEG_VERSION/COPYING.LGPLv2.1" > "$stage/licenses/FFmpeg.txt"
    ffmpeg_source="https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz (built with packaging/build-ffmpeg-macos.sh)"
else
    : "${FFMPEG_DIR:?an unpacked shared LGPL build of FFmpeg 8}"
    export FFMPEG_DIR
    cp "$FFMPEG_DIR/LICENSE.txt" "$stage/licenses/FFmpeg.txt"
    ffmpeg_source="https://github.com/BtbN/FFmpeg-Builds"
fi

cargo build --release --locked -p screenshark-agent
cp "${CARGO_TARGET_DIR:-target}/release/screenshark-cli" "$stage/"
bin="$stage/screenshark-cli"

if [ "$os" = macos ]; then
    packaging/bundle-dylibs.sh "$bin" "$stage/lib" "@executable_path/lib"
    # Changing the paths broke the signatures.
    if [ -n "${SIGN_IDENTITY:-}" ]; then
        codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$stage"/lib/*.dylib
        codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" \
            --identifier com.getscreenshark.cli --entitlements packaging/macos.entitlements "$bin"
        codesign --verify --strict "$stage"/lib/*.dylib "$bin"
    else
        codesign --force --sign - "$stage"/lib/*.dylib "$bin"
    fi
else
    for lib in avcodec avformat avutil swscale swresample; do
        cp -L "$FFMPEG_DIR"/lib/lib$lib.so.[0-9]* "$stage/lib/" 2>/dev/null || true
        rm -f "$stage"/lib/lib$lib.so.*.*
    done
    for lib in "$stage"/lib/*.so.*; do patchelf --set-rpath '$ORIGIN' "$lib"; done
    patchelf --set-rpath '$ORIGIN/lib' "$bin"
    strip "$bin"
    if ldd "$bin" | grep -q 'not found'; then ldd "$bin" >&2; exit 1; fi
fi

cp LICENSE README.md "$stage/"
printf 'lib/ holds FFmpeg (https://ffmpeg.org), under the LGPL: see FFmpeg.txt.\nSource: %s\nYou may replace these files with your own build of the same version.\n' \
    "$ffmpeg_source" > "$stage/licenses/FFmpeg-source.txt"
cargo about generate --locked -m agent/Cargo.toml -c packaging/about.toml packaging/about.hbs \
    -o "$stage/licenses/third-party.html"

# It runs from where it's unpacked, with nothing else set up.
env -i HOME="$HOME" PATH=/usr/bin:/bin "$bin" --version
env -i HOME="$HOME" PATH=/usr/bin:/bin "$bin" tools > /dev/null
# Apple's check, so macOS opens it without a warning (it looks the program up online: a bare
# program can't carry the ticket).
if [ "$os" = macos ] && [ -n "${SIGN_IDENTITY:-}" ] && [ -n "${APPLE_ID:-}" ]; then
    zip="$(mktemp -d)/notarize.zip"
    ditto -c -k --keepParent "$stage" "$zip"
    result="$(xcrun notarytool submit "$zip" --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" \
        --password "$APPLE_APP_PASSWORD" --wait 2>&1)" || { echo "$result" >&2; exit 1; }
    echo "$result"
    grep -q 'status: Accepted' <<<"$result" || { echo "Apple didn't accept it" >&2; exit 1; }
fi
tar -czf "dist/$name.tar.gz" -C dist "$name"
echo "Built dist/$name.tar.gz"
