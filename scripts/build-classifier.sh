#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
mkdir -p target/helpers
# Use the desktop deployment target even when building the helper on its own.
minimum=$(plutil -extract bundle.macOS.minimumSystemVersion raw app/src-tauri/tauri.conf.json)
swiftc -target "$(uname -m)-apple-macosx$minimum" -O -parse-as-library \
    helpers/classifier/main.swift -o target/helpers/dualbook-classifier
