#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p build
cargo build --locked
xcrun swiftc -swift-version 6 -parse-as-library -target "$(uname -m)-apple-macos26.0" \
    macos/Connection.swift macos/Panel.swift tests/PanelCheck.swift -o build/PanelCheck
export DSPATCH_HOME="$(mktemp -d /tmp/dspatch-panel.XXXXXX)"
cli=target/debug/dspatch
cleanup() {
    "$cli" cancel 2 >/dev/null 2>&1 || true
    "$cli" cancel 1 >/dev/null 2>&1 || true
    wait || true
    "$cli" shutdown >/dev/null 2>&1 || true
    rm -f "$DSPATCH_HOME"/{policy.json,service.lock,groups.lock,next-id}
    rmdir "$DSPATCH_HOME/active" "$DSPATCH_HOME"
}
trap cleanup EXIT
"$cli" status
"$cli" run --agent codex --name "Release build" -- sleep 20 &
sleep 0.25
"$cli" bench --agent claude --name "Benchmarks" -- sleep 20 &
sleep 0.25
build/PanelCheck
