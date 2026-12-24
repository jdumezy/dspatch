#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p build
cargo build --locked
xcrun swiftc -swift-version 6 -parse-as-library -target "$(uname -m)-apple-macos26.0" \
    macos/Appearance.swift macos/Connection.swift macos/Controls.swift macos/Integrations.swift macos/Panel.swift \
    macos/Metrics.swift macos/Monitor.swift macos/Trace.swift macos/Workloads.swift tests/PanelCheck.swift -o build/PanelCheck
export DSPATCH_HOME="$(mktemp -d /tmp/dspatch-panel.XXXXXX)"
cli=target/debug/dspatch
cleanup() {
    "$cli" cancel 2 >/dev/null 2>&1 || true
    "$cli" cancel 1 >/dev/null 2>&1 || true
    wait || true
    "$cli" shutdown >/dev/null 2>&1 || true
    rm -f "$DSPATCH_HOME"/{policy.json,service.lock,groups.lock,next-id}
    if [[ -d "$DSPATCH_HOME/.codex" ]]; then
        rm -f "$DSPATCH_HOME/.codex/AGENTS.md"
        rmdir "$DSPATCH_HOME/.codex"
    fi
    rmdir "$DSPATCH_HOME/active" "$DSPATCH_HOME"
}
trap cleanup EXIT
"$cli" status
"$cli" run --agent codex --name "Release build" -- sleep 20 &
sleep 0.25
"$cli" bench --agent claude --name "Benchmarks" -- sleep 20 &
sleep 0.25
export HOME="$DSPATCH_HOME" CODEX_HOME="$DSPATCH_HOME/.codex" CLAUDE_CONFIG_DIR="$DSPATCH_HOME/.claude" VIBE_HOME="$DSPATCH_HOME/.vibe"
DSPATCH_TEST_CLI="$PWD/$cli" build/PanelCheck
