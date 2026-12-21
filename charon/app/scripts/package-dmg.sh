#!/bin/bash
# Package the same verified app that goes into the in-app update archive.
set -euo pipefail
app=${1:?Expected path to Charon.app}
target=${2:?Expected Rust macOS target}
out=${3:?Expected output directory}
case "$target" in
    aarch64-apple-darwin) arch=arm64 ;;
    x86_64-apple-darwin) arch=x86_64 ;;
    *) exit 2 ;;
esac
mkdir -p "$out"
work=$(mktemp -d)
mount="$work/mount"
cleanup() {
    if [[ -d "$mount" ]]; then
        hdiutil detach "$mount" >/dev/null || return 1
    fi
    rm -rf "$work"
}
trap cleanup EXIT
mkdir "$work/root"
ditto "$app" "$work/root/Charon.app"
ln -s /Applications "$work/root/Applications"
image="$work/Charon.dmg"
hdiutil create -volname Charon -fs HFS+ -format UDZO -srcfolder "$work/root" "$image"
hdiutil verify "$image" >/dev/null
hdiutil attach -readonly -nobrowse -noautoopen -mountpoint "$mount" "$image"
[[ $(readlink "$mount/Applications") == /Applications ]]
codesign --verify --strict "$mount/Charon.app"
lipo "$mount/Charon.app/Contents/MacOS/charon-desktop" -verify_arch "$arch"
hdiutil detach "$mount"
mv "$image" "$out/Charon-$target.dmg"
