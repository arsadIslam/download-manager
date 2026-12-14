#!/bin/sh
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
case "${1-}" in
    ""|--network) ;;
    *) printf '%s\n' "Usage: sh tests/check-native-ffi.sh [--network]" >&2; exit 2 ;;
esac
if [ "$(uname -m)" != arm64 ] || [ "$(uname -s)" != Darwin ]; then
    printf '%s\n' "The native acceptance harness requires Apple Silicon macOS." >&2
    exit 1
fi

build="$root/target/ffi"
mkdir -p "$build"
scratch=$(mktemp -d "$build/run.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
sdk=$(xcrun --sdk macosx --show-sdk-path)
target=arm64-apple-macosx15.0

MACOSX_DEPLOYMENT_TARGET=15.0 cargo build --offline --locked -p download-manager-ffi \
    --lib --target aarch64-apple-darwin --target-dir "$root/target"
archive="$root/target/aarch64-apple-darwin/debug/libdownload_manager_ffi.a"

xcrun --sdk macosx clang -target "$target" -isysroot "$sdk" \
    -std=c11 -Wall -Wextra -Werror -I ffi/include ffi/examples/queue.c "$archive" \
    -framework Security -framework CoreFoundation -liconv -o "$build/queue-c"

xcrun --sdk macosx swiftc -target "$target" -sdk "$sdk" -swift-version 6 -warnings-as-errors \
    -I ffi/include -module-cache-path "$build/swift-cache" \
    -emit-library -static -emit-module -module-name ManagedDownloadClient \
    -emit-module-path "$build/ManagedDownloadClient.swiftmodule" \
    apps/macos/Sources/ManagedDownloads.swift -o "$build/libManagedDownloadClient.a"

xcrun --sdk macosx swiftc -target "$target" -sdk "$sdk" -swift-version 6 -warnings-as-errors \
    -I ffi/include -I "$build" -module-cache-path "$build/swift-cache" \
    -parse-as-library apps/macos/Examples/Queue.swift "$build/libManagedDownloadClient.a" "$archive" \
    -framework Security -framework CoreFoundation -liconv -o "$build/queue-swift"

"$build/queue-c" "$scratch/c-store" "$scratch/c-output"
"$build/queue-swift" "$scratch/swift-store" "$scratch/swift-output"
if [ "${1-}" = "--network" ]; then
    python3 tests/native_http_fixture.py "$scratch" "$build/queue-c" "$build/queue-swift"
fi
