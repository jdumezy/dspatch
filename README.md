# dspatch.

dspatch coordinates builds, test suites and benchmarks on one Mac.
A Rust service grants CPU workers, GiB of unified memory and GPU slots to commands submitted through the CLI.
A native SwiftUI menu bar app provides live controls and a view of the queue.
The app and CLI work independently and share the same per-user scheduler.

## Build and run.

Use macOS 26 or newer, the macOS 26 or newer SDK, Swift 6.2 or newer and a recent stable Rust toolchain.
Build the app and CLI from the repository root.

```sh
./scripts/build.sh
open build/dspatch.app
export PATH="$PWD/target/release:$PATH"
dspatch status
```

The build produces a locally signed app with its own copy of the CLI.
The PATH change above applies to the current shell.
The app uses the stacked layers icon in the menu bar and has no Dock window.
Launching the app or running a CLI command starts the scheduler on demand.

## Schedule work.

```sh
dspatch run --cpu 4 --mem 8G --name "Release build" -- cargo build --release
dspatch run --priority high --timeout 10m -- cargo test
dspatch run --gpu --mem 16G -- python3 train.py
dspatch bench --wait 10m --timeout 30m -- cargo bench
dspatch run --priority background -- make
dspatch status --json
dspatch pause
dspatch resume
dspatch cancel 7
```

A shared job requests up to four workers and two GiB by default.
Use whole numbers for memory in GiB and request a GPU slot with `--gpu`.
A timeout counts from admission and defaults to 30 minutes.
The queue deadline defaults to one hour and can be changed per command with `--wait`.
Time values accept seconds or a suffix such as `30s`, `15m`, `2h` or `1d`, up to seven days.
The CLI forwards standard streams, working directory and exit status.
Queue expiry returns 75, runtime expiry returns 124 and cancellation returns 125.
A failed launch returns 126 or 127.

## Control capacity.

Choose Quiet, Balanced, Performance or Max from the menu bar, or adjust the four budgets individually.
Quiet uses one concurrent job, disables ordinary GPU jobs and lowers scheduling priority.
Balanced starts with half the CPU workers, half the unified memory, one GPU job and up to three concurrent jobs.
Changes affect pending and future jobs.
Running commands retain their reservations until cleanup completes.
Pause keeps existing work running and stops admission, including benchmarks.

```sh
dspatch config --profile balanced
dspatch config --cpu 8 --memory 32G --gpu 1 --jobs 3
dspatch config --boost true --settle 5 --pressure-guard true --timeout 45m
```

Each shared job acquires all its resources together.
High priority jobs precede normal and background jobs, with one priority increment per minute of waiting.
Smaller jobs can fill unused capacity until an eligible older request has waited a minute.
A request above the current profile waits for a policy change or its queue deadline.

An eligible benchmark closes admission to new shared jobs and waits for active jobs to finish.
The default settling period requires three seconds of managed idle time.
With boost enabled, a benchmark can bypass CPU and GPU budgets and runs without injected thread limits unless it requests an explicit worker count.
Its memory reservation, pressure guard and time limits still apply.
This isolates participating jobs only.
Other apps, heat and battery state can still affect timings.

## Resource controls.

The CLI sets thread and build environment variables for Cargo, CMake, Rayon, Rust tests, Go, OpenMP and common numerical libraries.
For a direct invocation of Make, Ninja or xcodebuild it adds a job count unless one was supplied.
Scripts can read `DSPATCH_JOB_ID`, `DSPATCH_MODE`, `DSPATCH_CPU`, `DSPATCH_MEMORY_GIB` and `DSPATCH_GPU`.
Nested runs reuse the outer lease and its deadlines.
Start the outer command with `bench` if a nested step needs exclusive access.

CPU counts guide cooperative tools and GPU slots limit declared GPU jobs.
Memory reservations are estimates.
The guard pauses admission at warning or critical macOS memory pressure.
An already running job can still exceed its reservation.
Commands that create a new session or hand work to a separate build daemon can leave the supervised process group.

## Service and development.

The first client starts a detached scheduler on demand.
The service stores its socket, lock and persistent policy in the private directory `~/.dspatch`.
Set `DSPATCH_HOME` to an absolute private directory to isolate an instance.
Only the submitting CLI launches the requested command.
The broker checks the parent and process group before registering a cleanup watchdog.
Timeouts and cancellation send TERM followed by KILL after a grace period.
A lost client connection triggers cleanup before capacity is returned.
Quitting the menu bar app leaves jobs running.
Use `dspatch shutdown` when idle before replacing the binary, or `dspatch serve` to run a foreground scheduler.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
./scripts/check-panel.sh
```

The panel test changes settings over an isolated socket and renders light, dark and settings previews in the build directory.
No agent hooks or command interception are installed.
