#!/bin/sh
# Installs ScreenShark's command line on macOS or Linux, or updates it:
#   curl -fsSL https://raw.githubusercontent.com/get-screenshark/screenshark/main/install.sh | sh
# It goes in ~/.local/share/screenshark, with a link in ~/.local/bin. Nothing needs sudo.
# SCREENSHARK_VERSION=0.1.0 picks a version; the newest otherwise.
set -eu
repo="get-screenshark/screenshark"
home="${XDG_DATA_HOME:-$HOME/.local/share}/screenshark"
bin="$HOME/.local/bin"
fail() { echo "screenshark: $1" >&2; exit 1; }

case "$(uname -s)" in
    Darwin) os=macos ;;
    Linux) os=linux ;;
    *) fail "no build for $(uname -s). On Windows, use install.ps1" ;;
esac
case "$(uname -m)" in
    arm64 | aarch64) arch=arm64 ;;
    x86_64 | amd64) arch=x64 ;;
    *) fail "no build for $(uname -m)" ;;
esac
[ "$os-$arch" != linux-arm64 ] || fail "no Linux ARM build yet: build it from source (see the README)"
if [ "$os" = macos ] && [ "$(sw_vers -productVersion | cut -d. -f1)" -lt 15 ]; then
    fail "needs macOS 15 or later"
fi

version="${SCREENSHARK_VERSION:-}"
if [ -z "$version" ]; then
    # The newest release's page is at …/releases/tag/v<version>.
    url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest")" ||
        fail "couldn't reach GitHub"
    version="${url##*/v}"
    case "$version" in [0-9]*) ;; *) fail "couldn't find the newest version" ;; esac
fi
version="${version#v}"
name="screenshark-cli-$version-$os-$arch"
from="${SCREENSHARK_DOWNLOADS:-https://github.com/$repo/releases/download/v$version}"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
echo "Downloading ScreenShark $version ($os, $arch)…"
curl -fL --progress-bar -o "$tmp/$name.tar.gz" "$from/$name.tar.gz" || fail "couldn't download $name.tar.gz"
curl -fsSL -o "$tmp/SHA256SUMS" "$from/SHA256SUMS" || fail "couldn't download the checksums"
if command -v sha256sum >/dev/null; then
    sum="$(sha256sum "$tmp/$name.tar.gz" | cut -d' ' -f1)"
else
    sum="$(shasum -a 256 "$tmp/$name.tar.gz" | cut -d' ' -f1)"
fi
grep -q "^$sum  $name.tar.gz\$" "$tmp/SHA256SUMS" || fail "the download doesn't match its checksum"
tar -xzf "$tmp/$name.tar.gz" -C "$tmp"

# In place of the version before, once the new one is known to start.
"$tmp/$name/screenshark-cli" --version >/dev/null || fail "this build doesn't start on this computer"
mkdir -p "$home" "$bin"
rm -rf "$home/cli.old"
[ ! -e "$home/cli" ] || mv "$home/cli" "$home/cli.old"
mv "$tmp/$name" "$home/cli"
rm -rf "$home/cli.old"
ln -sf "$home/cli/screenshark-cli" "$bin/screenshark"

echo "Installed: $bin/screenshark"
case ":$PATH:" in
    *":$bin:"*) ;;
    *) echo "Add it to your PATH:  export PATH=\"\$HOME/.local/bin:\$PATH\"" ;;
esac
echo "Next: \`screenshark setup\` connects your AI agents; \`screenshark help\` lists every command."
