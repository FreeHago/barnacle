#!/bin/sh
# Builds the installers dist/Barnacle.dmg (Ukrainian) and dist/Barnacle-English.dmg. Does not run the program.
set -e
cd "$(dirname "$0")/.."
command -v cargo >/dev/null || . "$HOME/.cargo/env"
export CARGO_TARGET_DIR=target/mac MACOSX_DEPLOYMENT_TARGET=11.0
# Keep the home folder (and the user name in it) out of the published binary.
export RUSTFLAGS="--remap-path-prefix=$HOME=/home"
out="${DIST:-dist}"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
mkdir -p "$out"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

build() { # <dmg name> <cargo arguments>
    dmg="$out/$1.dmg"
    shift
    cargo build --release --locked "$@"
    # The image from which the program is dragged to Applications.
    rm -rf "$stage/image"
    app="$stage/image/Barnacle.app"
    plist="$app/Contents/Info.plist"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    ln -s /Applications "$stage/image/Applications"
    cp target/mac/release/barnacle "$app/Contents/MacOS/"
    cp packaging/macos/Info.plist "$plist"
    for key in CFBundleShortVersionString CFBundleVersion; do
        plutil -replace "$key" -string "$version" "$plist"
    done
    if [ $# -gt 0 ]; then
        reads="Barnacle reads the chosen files to write them to USB sticks."
        plutil -replace CFBundleDevelopmentRegion -string en "$plist"
        plutil -replace NSRemovableVolumesUsageDescription -string "Barnacle writes files to inserted USB sticks and verifies them." "$plist"
        for key in Desktop Documents Downloads; do
            plutil -replace "NS${key}FolderUsageDescription" -string "$reads" "$plist"
        done
        plutil -replace NSNetworkVolumesUsageDescription -string "$reads" "$plist"
        sh packaging/check-english.sh "$app/Contents/MacOS/barnacle"
        sh packaging/check-english.sh "$plist"
    fi
    # Signed without an Apple certificate: enough for your own Mac, others need notarization.
    codesign --force --sign - "$app"
    codesign --verify --strict "$app"
    plutil -lint "$plist"
    hdiutil create -quiet -ov -volname Barnacle -srcfolder "$stage/image" -fs HFS+ -format UDZO "$dmg"
    hdiutil verify -quiet "$dmg"
    echo "Готово: $dmg"
}

build Barnacle
build Barnacle-English --features english
