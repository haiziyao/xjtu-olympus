#!/bin/bash
# Build a local, ad-hoc signed .app. Does not install or launch the application.
set -euo pipefail

usage() {
    echo "Usage: $0 [debug|release] [aarch64-apple-darwin|x86_64-apple-darwin]" >&2
    exit 2
}

[[ $# -le 2 ]] || usage
cd "$(dirname "$0")/../../.."
profile=${1:-release}
arch=${2:-${CARGO_BUILD_TARGET:-}}
if [[ "${CHARON_UI_BUILT:-}" != 1 ]]; then
    if [[ ! -x charon/app/ui/node_modules/.bin/vite ]]; then npm ci --prefix charon/app/ui; fi
    npm run build --prefix charon/app/ui
fi
[[ -s charon/app/ui/dist/index.html ]] || { echo 'Missing Charon frontend' >&2; exit 1; }
build=(cargo build --locked --package charon-app --bin charon-app --target-dir target)
case "$profile" in
    debug|--debug) profile=debug ;;
    release|--release) profile=release; build+=(--release) ;;
    *) usage ;;
esac
case "$arch" in
    '') ;;
    aarch64-apple-darwin|x86_64-apple-darwin) build+=(--target "$arch") ;;
    *) usage ;;
esac

icon=charon/app/icons/icon.png
[[ -f $icon ]] || { echo "Missing $icon" >&2; exit 1; }
version=$(awk -F '"' '/^version *= *"/ {print $2; exit}' charon/app/Cargo.toml)
version=${version%%[-+]*}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Expected a numeric package version" >&2; exit 1; }

"${build[@]}"
binary="target/${arch:+$arch/}$profile/charon-app"
out="$PWD/target/desktop"
mkdir -p "$out"
stage=$(mktemp -d "$out/.package.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
app="$stage/Charon.app"
contents="$app/Contents"
icons="$stage/Charon.iconset"
mkdir -p "$contents/MacOS" "$contents/Resources" "$icons"
cp LICENSE xjtu-login-core/THIRD_PARTY_NOTICES "$contents/Resources/"
install -m 755 "$binary" "$contents/MacOS/charon-desktop"

for size in 16 32 128 256 512; do
    for scale in 1 2; do
        pixels=$((size * scale))
        filename="icon_${size}x${size}"
        if [[ $scale == 2 ]]; then filename+=@2x; fi
        sips -z "$pixels" "$pixels" "$icon" --out "$icons/$filename.png" >/dev/null
    done
done
iconutil -c icns "$icons" -o "$contents/Resources/Charon.icns"

cat > "$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>cn.xjtu.hub.charon.desktop</string>
    <key>CFBundleName</key><string>Charon</string>
    <key>CFBundleDisplayName</key><string>Charon</string>
    <key>CFBundleExecutable</key><string>charon-desktop</string>
    <key>CFBundleIconFile</key><string>Charon.icns</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$contents/Info.plist"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict "$app"

# The Rust Actions cache can restore a partial .app without its executable.
# Preserve anything unexpected on developer machines; only disposable hosted
# runners can replace a cached directory unconditionally.
if [[ -e "$out/Charon.app" || -L "$out/Charon.app" ]]; then
    if [[ -L "$out/Charon.app" || ! -d "$out/Charon.app" || -L "$out" ]] ||
       [[ ( ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted ) &&
          ! -f "$out/Charon.app/Contents/MacOS/charon-app" &&
          ! -f "$out/Charon.app/Contents/MacOS/charon-desktop" ]]; then
        echo "Unexpected app at $out/Charon.app, refusing to replace it" >&2
        exit 1
    fi
    mv "$out/Charon.app" "$stage/previous.app"
fi
if ! mv "$app" "$out/Charon.app"; then
    if [[ -d "$stage/previous.app" ]]; then mv "$stage/previous.app" "$out/Charon.app"; fi
    exit 1
fi
echo "$out/Charon.app"
