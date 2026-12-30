#!/bin/bash
# Builds the FFmpeg the macOS binaries (and the app) ship with, from source, for this Mac's
# architecture: shared libraries that run on macOS 15 and later, whatever macOS builds them.
# Homebrew's FFmpeg can't be shipped: its libraries require the macOS they were built for (the
# builder's), and it includes GPL encoders (x264, x265).
#
#   packaging/build-ffmpeg-macos.sh     → $FFMPEG_ROOT/macos-<arch>-<version>/
#                                         (FFMPEG_ROOT: build/ffmpeg unless it's set)
#
# LGPL only: Apple's VideoToolbox (H.264/HEVC encoding and decoding) and AudioToolbox, and
# FFmpeg's own codecs and formats; no external libraries but the system's zlib and bzip2. FFmpeg picks its CPU-specific code at run time, so the build is portable.
# Needs Xcode's command line tools and nasm (Intel:
# brew install nasm, for FFmpeg's x86 assembly).
set -euo pipefail
root="${FFMPEG_ROOT:-$(cd "$(dirname "$0")/.." && pwd)/build/ffmpeg}"
VERSION="${FFMPEG_VERSION:-8.1.3}"
MIN_MACOS="15.0" # what the binaries support
arch="$(uname -m)"
prefix="$root/macos-$arch-$VERSION"
src_root="$root/src"

if [ -f "$prefix/lib/pkgconfig/libavcodec.pc" ] && [ "${1:-}" != "--force" ]; then
    echo "Already built: $prefix (--force to build again)"
    exit 0
fi
if [ "$arch" = x86_64 ] && ! command -v nasm >/dev/null; then
    echo "Needs nasm for FFmpeg's x86 assembly: brew install nasm" >&2
    exit 1
fi

mkdir -p "$src_root"
tarball="$src_root/ffmpeg-$VERSION.tar.xz"
if [ ! -f "$tarball" ]; then
    curl -fL --retry 3 -o "$tarball.part" "https://ffmpeg.org/releases/ffmpeg-$VERSION.tar.xz"
    mv "$tarball.part" "$tarball"
fi
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
tar -xJf "$tarball" -C "$work"
cd "$work/ffmpeg-$VERSION"

export MACOSX_DEPLOYMENT_TARGET="$MIN_MACOS"
flags="-mmacosx-version-min=$MIN_MACOS"
./configure \
    --prefix="$prefix" \
    --arch="$arch" \
    --cc=clang \
    --extra-cflags="$flags" \
    --extra-ldflags="$flags" \
    --enable-shared --disable-static \
    --disable-programs --disable-doc --disable-debug \
    --disable-autodetect \
    --enable-videotoolbox --enable-audiotoolbox \
    --enable-zlib --enable-bzlib --disable-iconv \
    --disable-avdevice --disable-network \
    --install-name-dir="$prefix/lib"
make -j"$(sysctl -n hw.ncpu)"
rm -rf "$prefix"
make install

# Every library must run on macOS $MIN_MACOS.
for lib in "$prefix"/lib/*.dylib; do
    [ -L "$lib" ] && continue
    min="$(otool -l "$lib" | awk '/LC_BUILD_VERSION/{b=1} b&&/minos/{print $2; exit}')"
    [ "$min" = "$MIN_MACOS" ] || { echo "$lib needs macOS $min" >&2; exit 1; }
done
# LGPL: no GPL or non-free parts.
grep -q "#define CONFIG_GPL 0" config.h && grep -q "#define CONFIG_NONFREE 0" config.h ||
    { echo "The build isn't LGPL-only" >&2; exit 1; }
echo "Built FFmpeg $VERSION for macOS $MIN_MACOS+ ($arch): $prefix"
