import SwiftUI

@main
struct PanelCheck {
    @MainActor static func main() async throws {
        _ = NSApplication.shared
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
        for symbol in ["square.grid.3x3", "memorychip", "gauge.with.dots.needle.67percent", "square.stack.3d.up.fill"] {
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
            let view = NSHostingView(rootView: panel)
            let window = NSWindow(contentRect: NSRect(origin: .zero, size: view.fittingSize),
                                  styleMask: [.borderless], backing: .buffered, defer: false)
            window.appearance = NSAppearance(named: mode == "dark" ? .darkAqua : .aqua)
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
        let removed = try await store.manager.report(codex, remove: true)
        precondition(removed.agents.first { $0.id == "codex" }!.state == "missing")
        print("SwiftUI and socket checks passed")
    }
}
