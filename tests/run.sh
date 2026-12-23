#!/bin/sh
# Tests in an isolated container: no network, read-only code, the computer's disks are not visible.
set -e
cd "$(dirname "$0")/.."
docker build -q -t barnacle-test -f tests/Dockerfile tests >/dev/null
docker run --rm -v "$PWD:/app:ro" -v barnacle-cargo:/usr/local/cargo/registry barnacle-test cargo fetch --locked
exec docker run --rm --init --network none -v "$PWD:/app:ro" -v barnacle-cargo:/usr/local/cargo/registry \
    -v barnacle-target:/target -e CARGO_TARGET_DIR=/target barnacle-test sh -c "${*:-cargo test --offline && cargo test --offline --lib --features english}"
