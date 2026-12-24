import SwiftUI

struct Capacity: View {
    let title: String
    let icon: Instrument
    let value: Int
    let free: Int
    let min: Int
    let max: Int
    var step = 1
    var unit = ""
    var commit: (Int) -> Void
    @State private var draft: Int?
    @State private var input: String?
    @FocusState private var focused: Bool

    var parsed: Int? {
        guard let input, let n = Int(input), (min...max).contains(n) else { return nil }
        return n
    }

    func submit() {
        let n = parsed
        input = nil
        if let n, n != value { commit(n) }
    }

    var body: some View {
        HStack(spacing: 8) {
            Badge(instrument: icon, size: 20)
            Text(title).frame(width: 63, alignment: .leading)
            let lower = Swift.min(max, Swift.max(min, step))
            let upper = Swift.max(lower, max / step * step)
            Slider(value: Binding(get: { Double(Swift.min(upper, Swift.max(lower, draft ?? value))) },
                                  set: { draft = Int(($0 / Double(step)).rounded()) * step }),
                   in: Double(lower)...Double(Swift.max(lower + 1, upper))) { editing in
                if !editing {
                    if let draft, draft != value { commit(draft) }
                    draft = nil
                }
            }
            .disabled(upper <= lower)
            .accessibilityLabel(title)
            Text("\(free)")
                .foregroundStyle(.secondary)
                .frame(width: 38, alignment: .trailing)
                .accessibilityLabel("\(free)\(unit) unreserved")
            Group {
                if input != nil {
                    TextField(title, text: Binding(get: { input ?? "" }, set: { input = $0 }))
                        .textFieldStyle(.roundedBorder)
                        .multilineTextAlignment(.trailing)
                        .focused($focused)
                        .foregroundStyle(parsed == nil ? Color.orange : .primary)
                        .onAppear { focused = true }
                        .onSubmit { if parsed != nil { submit() } }
                        .onExitCommand { input = nil }
                        .onChange(of: focused) { if !focused { submit() } }
                        .help("Enter \(min) to \(max)\(unit)")
                } else {
                    Button { input = String(value) } label: {
                        Text("\(draft ?? value)\(unit)")
                            .fontWeight(.medium)
                            .frame(maxWidth: .infinity, alignment: .trailing)
                            .contentShape(.rect)
                    }
                    .buttonStyle(.plain)
                    .help("Edit \(title.lowercased()) limit")
                    .accessibilityLabel("Edit \(title) limit, \(value)\(unit)")
                }
            }
            .frame(width: 59, alignment: .trailing)
        }
        .monospacedDigit()
        .frame(height: 27)
    }
}

struct Controls: View {
    let state: Snapshot
    let send: (Operation) -> Void
    @Namespace private var selection
    @Environment(\.accessibilityReduceMotion) private var reduced
    private let names = ["quiet", "balanced", "performance", "max", "custom"]

    var body: some View {
        let p = state.policy
        let free = state.available
        VStack(spacing: 10) {
            HStack(spacing: 0) {
                ForEach(names, id: \.self) { name in
                    if name != names.first { Spacer(minLength: 0) }
                    let selected = p.profile == name
                    Button { send(.preset(name)) } label: {
                        Text(name.capitalized)
                            .font(.system(size: 12, weight: selected ? .semibold : .regular))
                            .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                            .padding(.horizontal, 7)
                            .frame(minHeight: 28)
                            .fixedSize()
                            .contentShape(.capsule)
                    }
                    .buttonStyle(.plain)
                    .background {
                        if selected {
                            Capsule().fill(.clear).glassEffect(.regular.interactive(), in: .capsule)
                                .matchedGeometryEffect(id: "profile", in: selection)
                        }
                    }
                    .accessibilityAddTraits(selected ? .isSelected : [])
                    .disabled(name == "custom" && p.custom == nil)
                    .help(name == "custom" && p.custom == nil ? "Edit a limit to save a custom profile" : name.capitalized)
                }
            }
            .animation(reduced ? nil : .snappy(duration: 0.26), value: p.profile)
            .padding(3)
            .background(.quaternary.opacity(0.65), in: .capsule)
            VStack(spacing: 6) {
                HStack(spacing: 8) {
                    Menu {
                        ForEach(names, id: \.self) { name in
                            Menu(name.capitalized) {
                                ForEach([15, 30, 60, 120], id: \.self) { minutes in
                                    Button(minutes < 60 ? "\(minutes) minutes" : minutes == 60 ? "1 hour" : "2 hours") {
                                        send(.timed(name, minutes * 60))
                                    }
                                }
                            }
                            .disabled(name == "custom" && p.custom == nil)
                        }
                    } label: {
                        Label("Temporary profile", systemImage: "timer")
                    }
                    .menuStyle(.borderlessButton).fixedSize()
                    .help("Switch profiles for a limited time")
                    Spacer()
                    Text("Free").frame(width: 38, alignment: .trailing)
                        .help("Unreserved capacity within each limit")
                    Text("Limit").frame(width: 59, alignment: .trailing)
                        .help("Click a limit to edit it")
                }
                .font(.caption).foregroundStyle(.secondary)
                if let timer = p.temporary {
                    HStack {
                        let end = Date(timeIntervalSince1970: Double(timer.until_ms) / 1000)
                        Text("Back to \(timer.restore.profile.capitalized) at \(end.formatted(date: .omitted, time: .shortened))")
                        Spacer()
                        Button("Restore now") { send(.restore) }.controlSize(.small)
                    }
                    .font(.caption).foregroundStyle(.tint)
                }
                Capacity(title: "CPU", icon: .cpu, value: p.cpu, free: free.cpu, min: 1, max: state.machine.cpu) {
                    send(.set("cpu", $0))
                }
                Capacity(title: "Memory", icon: .memory, value: p.memory, free: free.memory, min: 1, max: state.machine.memory, step: 4, unit: " GiB") {
                    send(.set("memory", $0))
                }
                Capacity(title: "GPU jobs", icon: .gpu, value: p.gpu, free: free.gpu, min: 0, max: 8) {
                    send(.set("gpu", $0))
                }
                Capacity(title: "Parallel", icon: .parallel, value: p.jobs, free: free.jobs, min: 1, max: state.machine.cpu) {
                    send(.set("jobs", $0))
                }
            }.padding(.horizontal, 3)
        }
    }
}
