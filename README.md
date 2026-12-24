# dspatch.

A macOS menu bar app and CLI for sharing CPU workers, memory and GPU slots across local jobs.
Benchmarks run alone after managed jobs finish.

Build with Rust and the macOS 26 SDK or newer.

```sh
./scripts/build.sh
open build/dspatch.app
export PATH="$PWD/target/release:$PATH"

dspatch run --cpu 4 --mem 8G -- cargo build
dspatch run --gpu --timeout 15m -- python3 train.py
dspatch bench -- cargo bench
dspatch status
```

Only wrapped commands participate.
Worker limits depend on tool support, and memory reservations are estimates.
