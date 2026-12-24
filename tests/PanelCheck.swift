import SwiftUI

@main
struct PanelCheck {
    @MainActor static func main() async throws {
        _ = NSApplication.shared
        checkTrace()
        checkCadence()
        let live = Connection()
        let store = Store()
        let initial = try await live.send(.status)
        let env = ProcessInfo.processInfo.environment
        guard let cli = env["DSPATCH_TEST_CLI"], let home = env["DSPATCH_HOME"],
              home.hasPrefix("/tmp/dspatch-panel."), env["CODEX_HOME"] == home + "/.codex" else {
            fatalError("Run scripts/check-panel.sh")
        }
        store.manager = AgentManager(executable: URL(fileURLWithPath: cli))
        let report = try await store.manager.report()
        precondition(report.scheduler == "ready" && report.agents.count == 4)
        let codex = report.agents.first { $0.id == "codex" }!
        precondition(codex.state == "missing" && codex.path == home + "/.codex/AGENTS.md")
        let updated = try await store.manager.report(codex)
        precondition(updated.agents.first { $0.id == "codex" }!.state == "installed")
        precondition(initial.available.cpu == initial.policy.cpu - initial.active[0].grant.cpu)
        precondition(initial.available.memory == initial.policy.memory - initial.active[0].grant.memory)
        let changed = try await live.send(.toggle("paused", true))
        precondition(changed.policy.paused)
        let profile = try await live.send(.preset("performance"))
        precondition(profile.policy.profile == "performance")
        let custom = try await live.send(.set("cpu", 1))
        precondition(custom.policy.cpu == 1 && custom.policy.profile == "custom")
        let temporary = try await live.send(.timed("quiet", 1800))
        precondition(temporary.policy.temporary?.restore.cpu == 1)
        let restored = try await live.send(.restore)
        precondition(restored.policy.cpu == 1 && restored.policy.temporary == nil)
        _ = try await live.send(.preset(initial.policy.profile))
        let remembered = try await live.send(.preset("custom"))
        precondition(remembered.policy.cpu == 1)
        _ = try await live.send(.preset(initial.policy.profile))
        store.snapshot = try await live.send(.toggle("paused", false))
        precondition(store.snapshot?.policy.paused == false)
        for symbol in Instrument.allCases.map(\.rawValue) + ["waveform.path.ecg", "square.stack.3d.up.fill"] {
            if NSImage(systemSymbolName: symbol, accessibilityDescription: nil) == nil {
                fatalError("Missing symbol: \(symbol)")
            }
        }
        for mode in ["light", "dark", "settings", "agents", "timer"] {
            if mode == "timer" { store.snapshot = try await live.send(.timed("quiet", 1800)) }
            store.integrations = mode == "agents"
            store.settings = mode == "settings" || store.integrations
            let panel = Panel(store: store).background(Color(nsColor: .windowBackgroundColor))
                .environment(\.colorScheme, mode == "dark" ? .dark : .light)
            try await render(panel, mode)
        }
        let activity = Activity()
        let workloads = Workloads(activity: activity)
        let labels: [String?] = ["CI", "ci", "Unlabeled", nil, "CI"]
        let jobs = labels.enumerated().map { index, label in
            Snapshot.Job(id: index, elapsed: 0, pgid: nil, ended_ms: nil, grant: initial.active[0].grant,
                         state: "running", name: "Build", project: "", reason: "", priority: "", agent: label, bench: false)
        }
        let groups = Dictionary(grouping: jobs, by: workloads.sectionKey)
        precondition(groups.count == 4 && groups["CI"]?.count == 2)
        precondition(groups["ci"]?.first?.id == 1 && groups["Unlabeled"]?.first?.id == 2 && groups[nil]?.first?.id == 3)
        activity.visible = true
        for _ in 0..<40 {
            if activity.samples.count >= 2 { break }
            try await Task.sleep(for: .milliseconds(100))
        }
        activity.paused = true
        let sample = activity.samples.last!
        precondition(sample.cores.count == initial.machine.cpu)
        precondition(sample.cores.allSatisfy { (0...1).contains($0) })
        precondition(sample.memory != nil && sample.swap != nil)
        let id = initial.active[0].id
        precondition(activity.workers[id]?.first?.memory ?? 0 > 0)
        precondition(activity.workers[id]?.first?.cpu != nil)
        let count = activity.samples.count
        for mode in ["activity", "compact"] {
            let compact = mode == "compact"
            let panel = MonitorView(activity: activity)
                .frame(width: compact ? 800 : 970, height: compact ? 580 : 740)
                .background(Color(nsColor: .windowBackgroundColor))
                .environment(\.colorScheme, compact ? .light : .dark)
            try await render(panel, mode)
        }
        try await Task.sleep(for: .seconds(1))
        precondition(activity.samples.count == count)
        activity.visible = false
        activity.paused = false
        _ = try await live.send(.cancel(id))
        try await Task.sleep(for: .milliseconds(400))
        let ended = try await live.send(.monitor)
        precondition(ended.recent?.first?.id == id)
        precondition(activity.samples.count == count)
        let removed = try await store.manager.report(codex, remove: true)
        precondition(removed.agents.first { $0.id == "codex" }!.state == "missing")
        print("SwiftUI and socket checks passed")
    }

    @MainActor static func checkCadence() {
        let start = ContinuousClock.now
        let next = Activity.nextDeadline(from: start, interval: 1.5, now: start + .milliseconds(90))
        precondition(next == start + .milliseconds(1500))
        let late = next + .seconds(4)
        precondition(Activity.nextDeadline(from: next, interval: 2.5, now: late) == late + .milliseconds(2500))
    }

    static func checkTrace() {
        func window(_ times: [Double]) -> TraceWindow {
            let samples = times.map {
                ActivitySample(time: $0, cores: [0.25], gpu: nil, memory: nil, compressed: nil,
                               swap: nil, disk: Rates(), network: Rates())
            }
            return TraceWindow(samples, range: 60, keys: [\.cpu], ceiling: 1)
        }
        let old = window([0, 1.5, 3])
        let next = window([0, 1.5, 3, 4.5])
        precondition(next.follows(old))
        precondition(!window([3, 10]).follows(old))
        let motion = TraceMotion(next, from: old, start: 5, duration: 1.5)
        let hit = motion.hit(at: 98, width: 106, now: 5.3)
        precondition(hit.sample?.time == 3 && hit.next == 6)
        precondition(motion.hit(at: 98, width: 106, now: 6.01).sample?.time == 4.5)
        let still = TraceMotion(next, from: old, start: 5, duration: 0).hit(at: 98, width: 106, now: 5)
        precondition(still.sample?.time == 4.5 && still.next == nil)
        let full = window([0, 1.5, 60, 61.5])
        precondition(full.span == 60 && full.x(0, width: 206) < 0)
        let gap = TraceMotion(full, from: nil, start: 62, duration: 1.5)
        precondition(gap.hit(at: 100, width: 206, now: 63).sample == nil)
        let movingGap = TraceMotion(full, from: window([0, 1.5, 60]), start: 62, duration: 1.5)
        let edge = movingGap.hit(at: 193, width: 206, now: 62)
        precondition(edge.sample == nil && edge.next != nil)
        precondition(movingGap.hit(at: 193, width: 206, now: edge.next! + 0.01).sample?.time == 60)
        let before = window([0, 40, 42, 44, 60, 62])
        let after = window([0, 40, 42, 44, 60, 62, 64])
        let rolling = TraceMotion(after, from: before, start: 64, duration: 2)
        let x = (before.x(42, width: 206) + after.x(42, width: 206)) / 2
        precondition(rolling.hit(at: x, width: 206, now: 65).sample?.time == 42)
    }

    @MainActor static func render(_ panel: some View, _ mode: String) async throws {
        let view = NSHostingView(rootView: panel)
        let window = NSWindow(contentRect: NSRect(origin: .zero, size: view.fittingSize),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: ["dark", "activity"].contains(mode) ? .darkAqua : .aqua)
        window.contentView = view
        view.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(150))
        let rect = view.bounds
        guard let bitmap = view.bitmapImageRepForCachingDisplay(in: rect) else { fatalError() }
        view.cacheDisplay(in: rect, to: bitmap)
        let data = bitmap.representation(using: .png, properties: [:])!
        try data.write(to: URL(fileURLWithPath: "build/\(mode).png"))
        print("Rendered \(mode) at \(rect.size)")
    }
}
