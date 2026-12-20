#!/bin/sh
# CI checks the helper without needing Apple Intelligence or an active session.
# After a local Tauri build also check the actual bundle, including its resources.
set -eu
cd "$(dirname "$0")/.."
config=app/src-tauri/tauri.conf.json
minimum=$(plutil -extract bundle.macOS.minimumSystemVersion raw "$config")
version=$(plutil -extract version raw "$config")

check_value() {
    if [ "$2" != "$3" ]; then
        echo "$1 expected $2, got $3" >&2
        exit 1
    fi
}

check_target() {
    actual=$(xcrun vtool -show-build "$1" | awk '$1 == "minos" {print $2}')
    check_value "$1 deployment target" "$minimum" "$actual"
}

check_value "Supported macOS baseline" 26.0 "$minimum"
if [ "${1:-}" = --helper-only ]; then
    check_target target/helpers/dualbook-classifier
    exit 0
fi

app=${1:-target/release/bundle/macos/DualBook.app}
info=$app/Contents/Info.plist
check_value "Minimum system" "$minimum" "$(plutil -extract LSMinimumSystemVersion raw "$info")"
check_value "App version" "$version" "$(plutil -extract CFBundleShortVersionString raw "$info")"
check_target "$app/Contents/MacOS/dualbook-app"
check_target "$app/Contents/Resources/dualbook-classifier"
codesign --verify --strict "$app/Contents/Resources/dualbook-classifier"
codesign --verify --deep --strict --verbose "$app"
