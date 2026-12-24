import SwiftUI

@main
struct PanelCheck {
    @MainActor static func main() async throws {
        _ = NSApplication.shared
        let live = Connection()
        let store = Store()
        let initial = try await live.send(.status)
        let changed = try await live.send(.toggle("paused", true))
        precondition(changed.policy.paused)
        let profile = try await live.send(.preset("performance"))
        precondition(profile.policy.profile == "performance")
        let custom = try await live.send(.set("cpu", 1))
        precondition(custom.policy.cpu == 1 && custom.policy.profile == "custom")
        _ = try await live.send(.preset(initial.policy.profile))
        store.snapshot = try await live.send(.toggle("paused", false))
        precondition(store.snapshot?.policy.paused == false)
        for symbol in ["square.grid.3x3", "memorychip", "gauge.with.dots.needle.67percent", "square.stack.3d.up.fill"] {
            if NSImage(systemSymbolName: symbol, accessibilityDescription: nil) == nil {
                fatalError("Missing symbol: \(symbol)")
            }
        }
        for mode in ["light", "dark", "settings"] {
            store.settings = mode == "settings"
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
        print("SwiftUI and socket checks passed")
    }
}
