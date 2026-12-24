import SwiftUI

@main
struct Dspatch: App {
    @State private var store: Store = {
        let store = Store()
        store.send(.status)
        return store
    }()

    var body: some Scene {
        MenuBarExtra {
            Panel(store: store)
        } label: {
            Label("dspatch", systemImage: store.snapshot?.policy.paused == true ? "pause.circle" : "square.stack.3d.up")
        }
        .menuBarExtraStyle(.window)
    }
}
