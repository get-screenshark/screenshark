#!/bin/bash
# Copies the non-system libraries a binary links (Homebrew's FFmpeg and what it needs) into a
# Frameworks folder and points the binary and each library at the copies. The libraries find
# each other beside themselves and the binary finds them through its rpath, so binaries in
# different places (the app and its editor helper) can share one folder.
#   bundle-dylibs.sh <binary> <frameworks-dir> [<rpath>]
# <rpath> is the folder as the binary sees it (default @executable_path/../Frameworks).
set -euo pipefail
BIN="$1"
DEST="$2"
RPATH="${3:-@executable_path/../Frameworks}"
mkdir -p "$DEST"

# The libraries a file links that don't come with macOS, as paths on disk.
deps() {
    local file="$1" dir
    dir="$(dirname "$(realpath "$file")")"
    otool -L "$file" | tail -n +2 | awk '{print $1}' | while read -r lib; do
        case "$lib" in
            /usr/lib/* | /System/*) ;;
            @loader_path/*) echo "$dir/${lib#@loader_path/}" ;;
            @rpath/*) for d in "$dir" /opt/homebrew/lib /usr/local/lib; do
                    [ -e "$d/${lib#@rpath/}" ] && { echo "$d/${lib#@rpath/}"; break; }
                done ;;
            @executable_path/*) ;;
            *) echo "$lib" ;;
        esac
    done
}

# Rewrites one file's references to the copies, as `<prefix>/<name>`.
relink() {
    local file="$1" prefix="$2"
    otool -L "$file" | tail -n +2 | awk '{print $1}' | while read -r lib; do
        case "$lib" in
            /usr/lib/* | /System/* | "$prefix"/*) continue ;;
        esac
        install_name_tool -change "$lib" "$prefix/$(basename "$lib")" "$file" 2>/dev/null
    done
}

queue=("$BIN")
seen=" "
while [ ${#queue[@]} -gt 0 ]; do
    file="${queue[0]}"
    queue=("${queue[@]:1}")
    while read -r lib; do
        [ -z "$lib" ] && continue
        name="$(basename "$lib")"
        case "$seen" in *" $name "*) continue ;; esac
        seen="$seen$name "
        cp -L "$lib" "$DEST/$name"
        chmod u+w "$DEST/$name"
        install_name_tool -id "@rpath/$name" "$DEST/$name" 2>/dev/null
        queue+=("$lib")
    done < <(deps "$file")
done

relink "$BIN" @rpath
if ! otool -l "$BIN" | grep -A2 LC_RPATH | grep -qF "path $RPATH "; then
    install_name_tool -add_rpath "$RPATH" "$BIN"
fi
for lib in "$DEST"/*.dylib; do
    [ -e "$lib" ] && relink "$lib" @loader_path
done
