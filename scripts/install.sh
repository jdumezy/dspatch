#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

app=/Applications/dspatch.app
cli="$app/Contents/MacOS/dspatch-cli"
link="$HOME/.local/bin/dspatch"
source_app="$PWD/build/Local.noindex/dspatch.app"

if [[ -e "$link" || -L "$link" ]] && [[ "$(readlink "$link" || true)" != "$cli" ]]; then
    echo "Another executable owns $link" >&2
    exit 1
fi
if [[ -e "$app" || -L "$app" ]]; then
    if [[ -L "$app" || "$(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist")" != com.jdumezy.dspatch ]]; then
        echo "Unexpected application at $app" >&2
        exit 1
    fi
    if pgrep -f "^$app/Contents/MacOS/Dspatch( |$)" >/dev/null; then
        echo "Quit dspatch before updating." >&2
        exit 1
    fi
fi

./scripts/build.sh
mkdir -p "$(dirname "$link")"
if [[ -e "$app" ]]; then
    if [[ -S "${DSPATCH_HOME:-$HOME/.dspatch}/service.sock" ]] && pgrep -f "^$cli serve$" >/dev/null; then
        "$cli" shutdown
    fi
    backup="$(mktemp -d "$PWD/build/Local.noindex/previous.XXXXXXXX")"
    mv "$app" "$backup/dspatch.app"
fi
if ! mv "$source_app" "$app"; then
    if [[ -n "${backup:-}" ]]; then
        mv "$backup/dspatch.app" "$app"
    fi
    exit 1
fi
codesign --verify --deep --strict "$app"
if [[ ! -L "$link" ]]; then
    ln -s "$cli" "$link"
fi
"$link" --version
if [[ -n "${backup:-}" ]]; then
    /usr/bin/trash "$backup"
fi
echo "Installed $app and $link"
