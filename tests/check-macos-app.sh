#!/bin/sh
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
case "${1-}" in
    ""|--network|--gui) ;;
    *) printf '%s\n' "Usage: sh tests/check-macos-app.sh [--network|--gui]" >&2; exit 2 ;;
esac

build="$root/target/macos"
mkdir -p "$build"
scratch=$(mktemp -d "$build/check.XXXXXX")
if [ "${1-}" = "--gui" ]; then
    if sh apps/macos/build.sh --gui-check "$scratch" && "$scratch/launch-check" "$scratch"; then
        rm -rf "$scratch"
        exit 0
    fi
    printf '%s\n' "Isolated GUI check files retained at $scratch" >&2
    exit 1
fi

trap 'rm -rf "$scratch"' EXIT
sh apps/macos/build.sh --tests
mkdir "$scratch/offline"
"$build/app-checks" --offline "$scratch/offline"
if [ "${1-}" = "--network" ]; then
    python3 tests/macos_http_fixture.py "$build/app-checks" "$scratch"
fi
