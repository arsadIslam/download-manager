#!/bin/sh
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
cd "$root"
case "${1-}" in
    ""|--tests) test "$#" -le 1 ;;
    --gui-check) test "$#" -eq 2 ;;
    *) printf '%s\n' "Usage: sh apps/macos/build.sh [--tests|--gui-check RUN_DIRECTORY]" >&2; exit 2 ;;
esac
if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then
    printf '%s\n' "Relay Downloads requires Apple Silicon macOS for this build." >&2
    exit 1
fi

build="$root/target/macos"
if [ "${1-}" = "--gui-check" ]; then
    scratch=$(CDPATH='' cd -- "$2" && pwd -P)
    run_name=${scratch##*/}
    case "$run_name" in
        check.*[!A-Za-z0-9.]*|check.) exit 2 ;;
        check.*) ;;
        *) exit 2 ;;
    esac
    build="$scratch"
fi
mkdir -p "$build"
sdk=$(xcrun --sdk macosx --show-sdk-path)

MACOSX_DEPLOYMENT_TARGET=15.0 cargo build --offline --locked -p download-manager-ffi \
    --lib --target aarch64-apple-darwin --target-dir "$root/target"
archive="$root/target/aarch64-apple-darwin/debug/libdownload_manager_ffi.a"

swift() {
    xcrun --sdk macosx swiftc -target arm64-apple-macosx15.0 -sdk "$sdk" \
        -swift-version 6 -warnings-as-errors -I ffi/include -I "$build" \
        -module-cache-path "$build/module-cache" "$@"
}

swift -emit-library -static -emit-module -module-name ManagedDownloadClient \
    -emit-module-path "$build/ManagedDownloadClient.swiftmodule" \
    apps/macos/Sources/ManagedDownloads.swift -o "$build/libManagedDownloadClient.a"

link() {
    swift -parse-as-library "$@" "$build/libManagedDownloadClient.a" "$archive" \
        -framework Security -framework CoreFoundation -liconv
}

swift -parse-as-library apps/macos/Assets/MakeRelayIcon.swift -o "$build/make-relay-icon"
"$build/make-relay-icon" "$build/Relay.icns" "$build/Relay-icon-preview.png"

bundle_resources() {
    mkdir -p "$1/Contents/MacOS" "$1/Contents/Resources"
    cp apps/macos/App/Info.plist "$1/Contents/Info.plist"
    cp "$build/Relay.icns" "$1/Contents/Resources/Relay.icns"
}

if [ "${1-}" = "--gui-check" ]; then
    check="$scratch/Relay Bundle Check.app"
    mkdir "$check"
    bundle_resources "$check"
    /usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier org.relaydownloads.local.$run_name" \
        "$check/Contents/Info.plist"
    link -D RELAY_BUNDLE_CHECK apps/macos/App/*.swift apps/macos/Tests/BundleCheck.swift \
        apps/macos/Tests/RelayCapture.swift -o "$check/Contents/MacOS/RelayDownloads"
    /usr/bin/codesign --sign - "$check"
    /usr/bin/codesign --verify --strict "$check"
    swift -parse-as-library apps/macos/Tests/BundleCheckLauncher.swift -o "$scratch/launch-check"
    exit 0
fi

bundle="$build/Relay Downloads.app"
bundle_resources "$bundle"
link apps/macos/App/*.swift -o "$bundle/Contents/MacOS/RelayDownloads"
/usr/bin/plutil -lint "$bundle/Contents/Info.plist"
/usr/bin/codesign --force --sign - "$bundle"
/usr/bin/codesign --verify --strict "$bundle"
executable="$bundle/Contents/MacOS/RelayDownloads"
test "$(xcrun lipo -archs "$executable")" = arm64
xcrun vtool -show-build "$executable" | tee "$build/relay-build-version.txt"
grep -Eq '^ *minos 15\.0$' "$build/relay-build-version.txt"
test "$(/usr/libexec/PlistBuddy -c 'Print :LSMinimumSystemVersion' "$bundle/Contents/Info.plist")" = 15.0
xcrun otool -L "$executable" > "$build/relay-linked-libraries.txt"
cat "$build/relay-linked-libraries.txt"
awk 'NR > 1 && $1 !~ /^\/System\/Library\// && $1 !~ /^\/usr\/lib\// { bad = 1 } END { exit bad }' \
    "$build/relay-linked-libraries.txt"
grep -Fq '/SwiftUI.framework/' "$build/relay-linked-libraries.txt"
printf '%s\n' "$bundle"

if [ "${1-}" = "--tests" ]; then
    link apps/macos/App/AppModel.swift apps/macos/App/AppTermination.swift apps/macos/App/LocalFiles.swift \
        apps/macos/App/QueuePresentation.swift apps/macos/Tests/AppChecks.swift \
        -o "$build/app-checks"
fi
