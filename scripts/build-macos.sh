#!/bin/sh
# Builds dist/Barnacle.app and the dist/Barnacle.dmg installer. Does not run the program.
set -e
cd "$(dirname "$0")/.."
command -v cargo >/dev/null || . "$HOME/.cargo/env"
export CARGO_TARGET_DIR=target/mac MACOSX_DEPLOYMENT_TARGET=11.0
# Keep the home folder (and the user name in it) out of the published binary.
export RUSTFLAGS="--remap-path-prefix=$HOME=/home"
cargo build --release --locked

app="${DIST:-dist}/Barnacle.app"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/mac/release/barnacle "$app/Contents/MacOS/"
cp packaging/macos/Info.plist "$app/Contents/"
for key in CFBundleShortVersionString CFBundleVersion; do
    plutil -replace "$key" -string "$version" "$app/Contents/Info.plist"
done

# Signed without an Apple certificate: enough for your own Mac, others need notarization.
codesign --force --sign - "$app"
codesign --verify --strict "$app"
plutil -lint "$app/Contents/Info.plist"
# The image from which the program is dragged to Applications.
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
dmg="${DIST:-dist}/Barnacle.dmg"
hdiutil create -quiet -ov -volname Barnacle -srcfolder "$stage" -fs HFS+ -format UDZO "$dmg"
hdiutil verify -quiet "$dmg"
echo "Готово: $app і $dmg"
