# dspatch.

Share CPU workers, memory and GPU slots across local jobs on macOS 26 or newer.
Benchmarks run alone after managed jobs finish.

```sh
./scripts/install.sh
open /Applications/dspatch.app
export PATH="$HOME/.local/bin:$PATH"

dspatch run --cpu 4 --mem 8G -- cargo build
dspatch bench -- cargo bench
dspatch status
dspatch install codex --dry-run
```

Remove `--dry-run` to install instructions for `codex`, `claude`, `gemini` (including Antigravity) or `mistral`.
Use `dspatch uninstall <agent>` to remove them.
Only wrapped commands participate, and memory reservations are estimates.
