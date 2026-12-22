#!/bin/sh
# Builds dist/Barnacle.exe and the dist/Barnacle-Setup.exe installer in a container: read-only code, offline build.
set -e
cd "$(dirname "$0")/.."
mkdir -p "${DIST:-dist}"
docker build -q -t barnacle-test -f tests/Dockerfile tests >/dev/null
docker run --rm -v "$PWD:/app:ro" -v barnacle-cargo:/usr/local/cargo/registry barnacle-test cargo fetch --locked
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
docker run --rm --network none -e VERSION="$version" -v "$PWD:/app:ro" -v "$PWD/${DIST:-dist}:/dist" \
    -v barnacle-cargo:/usr/local/cargo/registry -v barnacle-target-win:/target -e CARGO_TARGET_DIR=/target \
    barnacle-test sh -ec '
        cargo build --release --locked --offline --target x86_64-pc-windows-gnu
        exe=/target/x86_64-pc-windows-gnu/release/barnacle.exe
        info=$(x86_64-w64-mingw32-objdump -p "$exe")
        echo "$info" | grep -q "Subsystem.*Windows GUI" || { echo "Не віконна програма"; exit 1; }
        if echo "$info" | grep -iE "DLL Name: (libgcc|libwinpthread|libstdc)"; then
            echo "Потрібні сторонні DLL"; exit 1
        fi
        grep -aq requireAdministrator "$exe" || { echo "Немає маніфесту адміністратора"; exit 1; }
        cp "$exe" /dist/Barnacle.exe
        makensis -V2 -WX -DVERSION="$VERSION" -DEXE=/dist/Barnacle.exe -DOUT=/dist/Barnacle-Setup.exe \
            packaging/windows/installer.nsi
        # The installer must contain exactly the program that was just built.
        7z e -so /dist/Barnacle-Setup.exe Barnacle.exe | cmp - "$exe"'
echo "Готово: ${DIST:-dist}/Barnacle.exe і Barnacle-Setup.exe"
