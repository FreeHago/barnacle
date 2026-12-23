#!/bin/sh
# Builds dist/Barnacle.exe and dist/Barnacle-Setup.exe, plus the same two with Barnacle-English
# in the name, in a container: read-only code, offline build.
set -e
cd "$(dirname "$0")/.."
mkdir -p "${DIST:-dist}"
docker build -q -t barnacle-test -f tests/Dockerfile tests >/dev/null
docker run --rm -v "$PWD:/app:ro" -v barnacle-cargo:/usr/local/cargo/registry barnacle-test cargo fetch --locked
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
docker run --rm --network none -e VERSION="$version" -v "$PWD:/app:ro" -v "$PWD/${DIST:-dist}:/dist" \
    -v barnacle-cargo:/usr/local/cargo/registry -v barnacle-target-win:/target -e CARGO_TARGET_DIR=/target \
    barnacle-test sh -ec '
        build() { # <name> <installer language> <cargo arguments>
            name=$1 language=$2
            shift 2
            cargo build --release --locked --offline --target x86_64-pc-windows-gnu "$@"
            exe=/target/x86_64-pc-windows-gnu/release/barnacle.exe
            info=$(x86_64-w64-mingw32-objdump -p "$exe")
            echo "$info" | grep -q "Subsystem.*Windows GUI" || { echo "Не віконна програма"; exit 1; }
            if echo "$info" | grep -iE "DLL Name: (libgcc|libwinpthread|libstdc)"; then
                echo "Потрібні сторонні DLL"; exit 1
            fi
            grep -aq requireAdministrator "$exe" || { echo "Немає маніфесту адміністратора"; exit 1; }
            [ "$language" != English ] || sh packaging/check-english.sh "$exe"
            cp "$exe" "/dist/$name.exe"
            makensis -V2 -WX -DVERSION="$VERSION" -DLANGUAGE="$language" -DEXE="/dist/$name.exe" \
                -DOUT="/dist/$name-Setup.exe" packaging/windows/installer.nsi
            # The installer must contain exactly the program that was just built.
            7z e -so "/dist/$name-Setup.exe" Barnacle.exe | cmp - "$exe"
        }
        build Barnacle Ukrainian
        build Barnacle-English English --features english'
echo "Готово: Barnacle і Barnacle-English (.exe та -Setup.exe) у ${DIST:-dist}"
