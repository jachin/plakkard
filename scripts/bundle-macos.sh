#!/usr/bin/env bash
# Builds Plakkard.app and a disk image to hand out, in target/bundle/:
#
#   devbox run bundle
#
# - Release build, for macOS 14 (Sonoma) and later: the devbox (Nix) Rust
#   standard library is built for 14, so older isn't possible with it.
#   Universal (Apple Silicon + Intel)
#   when the x86_64-apple-darwin Rust target is installed (rustup target add
#   x86_64-apple-darwin); otherwise for this Mac's architecture only.
# - The devbox (Nix) toolchain links libiconv from /nix/store; the binary is
#   pointed at the system's copy (the same Apple library) instead, and the
#   script fails if anything else outside the system is linked.
# - Signed with your Apple Development certificate when the keychain has
#   one (free with an Apple ID: Xcode → Settings → Accounts). That gives the
#   app the same identity in every build, so the keychain remembers "Always
#   Allow" for its Immich API key. Without one it's signed ad hoc, which
#   runs on the Mac that built it, but each build is a new app to the
#   keychain and asks again.
# - PLAKKARD_SIGN_IDENTITY picks the certificate ("-" for ad hoc). To hand it
#   to others without Gatekeeper warnings, sign with a Developer ID
#   (PLAKKARD_SIGN_IDENTITY="Developer ID Application: …") and notarize it
#   (xcrun notarytool submit target/bundle/Plakkard-<version>.dmg …).
#
# Videos need ffmpeg and ffprobe, which aren't bundled: the app looks next
# to its executable, on PATH, and in Homebrew's and MacPorts' folders.

set -euo pipefail
cd "$(dirname "$0")/.."

NAME=Plakkard
BUNDLE_ID=app.plakkard.Plakkard
MIN_MACOS=14.0
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
BUILD=$(git rev-list --count HEAD 2>/dev/null || echo 0)
OUT=target/bundle
APP=$OUT/$NAME.app
IDENTITY=${PLAKKARD_SIGN_IDENTITY:-}
if [[ -z $IDENTITY ]]; then
    # The first Apple Development certificate, by its fingerprint (names can
    # repeat when a certificate is renewed).
    IDENTITY=$(security find-identity -v -p codesigning 2>/dev/null |
        awk '/"Apple Development: /{print $2; exit}')
    IDENTITY=${IDENTITY:--}
fi
# Only Developer ID builds go to Apple's timestamp server (notarization
# needs it); it isn't wanted for a development certificate.
timestamp=()
if security find-identity -v -p codesigning 2>/dev/null | grep -F "$IDENTITY" |
    grep -q '"Developer ID Application: '; then
    timestamp=(--timestamp)
fi

export MACOSX_DEPLOYMENT_TARGET=$MIN_MACOS

host=$(rustc -vV | sed -n 's/^host: //p')
targets=("$host")
sysroot=$(rustc --print sysroot)
for t in aarch64-apple-darwin x86_64-apple-darwin; do
    if [[ $t != "$host" && -d $sysroot/lib/rustlib/$t ]]; then
        targets+=("$t")
    fi
done

binaries=()
for t in "${targets[@]}"; do
    echo "Building for ${t}…"
    cargo build --release --locked --target "$t"
    binaries+=("target/$t/release/plakkard")
done

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
exe=$APP/Contents/MacOS/plakkard
if (( ${#binaries[@]} > 1 )); then
    lipo -create -output "$exe" "${binaries[@]}"
else
    cp "${binaries[0]}" "$exe"
    echo "Only $host: add the other Mac architecture with rustup for a universal app."
fi

# Point Nix-store libraries at the system's own copies.
otool -L "$exe" | awk 'NR > 1 { print $1 }' | grep '^/nix/store/' | while read -r lib; do
    base=$(basename "$lib")
    case $base in
        libiconv.2.dylib) install_name_tool -change "$lib" "/usr/lib/$base" "$exe" ;;
        *) echo "error: linked to $lib, which other Macs don't have" >&2; exit 1 ;;
    esac
done
foreign=$(otool -L "$exe" | awk 'NR > 1 { print $1 }' | grep -v -e '^/usr/lib/' -e '^/System/' || true)
if [[ -n $foreign ]]; then
    echo "error: linked to libraries outside the system:" >&2
    echo "$foreign" >&2
    exit 1
fi

cp assets/icon.icns "$APP/Contents/Resources/$NAME.icns"
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleDisplayName</key><string>$NAME</string>
    <key>CFBundleExecutable</key><string>plakkard</string>
    <key>CFBundleIconFile</key><string>$NAME</string>
    <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>$NAME</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$BUILD</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.photography</string>
    <key>LSMinimumSystemVersion</key><string>$MIN_MACOS</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSHumanReadableCopyright</key><string>Open-source licenses: About $NAME</string>
</dict>
</plist>
EOF
plutil -lint "$APP/Contents/Info.plist" >/dev/null

if [[ $IDENTITY == - ]]; then
    codesign --force --sign - "$APP"
else
    codesign --force --options runtime ${timestamp[@]+"${timestamp[@]}"} --sign "$IDENTITY" "$APP"
fi
codesign --verify --strict "$APP"

dmg=$OUT/$NAME-$VERSION.dmg
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp -R "$APP" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
hdiutil create -quiet -volname "$NAME $VERSION" -srcfolder "$stage" -format UDZO "$dmg"
if [[ $IDENTITY != - ]]; then
    codesign --sign "$IDENTITY" ${timestamp[@]+"${timestamp[@]}"} "$dmg"
fi

echo
echo "$APP  ($(lipo -archs "$exe"), macOS $MIN_MACOS+, version $VERSION build $BUILD)"
echo "$dmg  ($(du -h "$dmg" | cut -f1))"
echo "Signed by: $(codesign -dvv "$APP" 2>&1 | sed -n 's/^Authority=//p' | head -1 | grep . || echo "ad hoc")"
