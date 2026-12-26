# dspatch.

Coordinate builds, tests and benchmarks across AI coding agents on macOS 26 or newer.
Share CPU workers, memory and GPU slots across jobs, or run a benchmark on its own.

<a href="docs/menu.png"><img src="docs/menu.png" width="38%" alt="Menu bar controls showing resource limits and a benchmark waiting for a build to finish"></a> <a href="docs/activity.png"><img src="docs/activity.png" width="60%" alt="Activity charts for CPU, memory, GPU, disk and network above jobs grouped by agent"></a>

Click the waveform in the menu bar panel to monitor system activity and managed jobs.

```sh
./scripts/install.sh
open /Applications/dspatch.app
export PATH="$HOME/.local/bin:$PATH"

dspatch run --cpu 4 --mem 8G -- cargo build
dspatch bench -- cargo bench
dspatch status
dspatch config --profile quiet --for 30m
dspatch doctor
dspatch install codex --dry-run
```

Manage agent instructions in Settings or remove `--dry-run` to install them for `codex`, `claude`, `gemini` (including Antigravity) or `mistral`.
Use `dspatch uninstall <agent>` to remove them.
Only wrapped commands participate, and memory reservations are estimates.

dspatch is licensed under the [GNU General Public License, version 2 only](LICENSE) (`GPL-2.0-only`).
