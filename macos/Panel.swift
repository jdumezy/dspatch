import SwiftUI

@MainActor @Observable
final class Store {
    private let connection = Connection()
    var snapshot: Snapshot?
    var problem: String?
    var settings = false
    private var revision = 0

    func send(_ action: Operation) {
        revision += 1
        let current = revision
        Task {
            do {
                let fresh = try await connection.send(action)
                guard current == revision else { return }
                snapshot = fresh
                problem = nil
            } catch {
                if current == revision { problem = error.localizedDescription }
            }
        }
    }

    func observe() async {
        while !Task.isCancelled {
            let current = revision
            do {
                let state = try await connection.send(.status)
                if current == revision { snapshot = state }
            } catch {
                if current == revision { problem = error.localizedDescription }
            }
            try? await Task.sleep(for: .seconds(1))
        }
    }
}

struct RoundButton: View {
    let title: String
    let symbol: String
    let action: () -> Void
    var body: some View {
        Button(action: action) {
            Label(title, systemImage: symbol)
                .labelStyle(.iconOnly)
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(Color.accentColor)
                .frame(width: 22, height: 24)
        }
        .buttonStyle(.glass)
        .buttonBorderShape(.circle)
        .help(title)
    }
}

struct Capacity: View {
    let title: String
    let icon: String
    let value: Int
    let min: Int
    let max: Int
    var unit = ""
    var commit: (Int) -> Void
    @State private var draft: Double?

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: icon)
                .foregroundStyle(.secondary)
                .frame(width: 18)
            Text(title).frame(width: 66, alignment: .leading)
            Slider(value: Binding(get: { draft ?? Double(value) }, set: { draft = $0.rounded() }),
                   in: Double(min)...Double(Swift.max(min + 1, max))) { editing in
                if !editing, let draft {
                    commit(Int(draft))
                    self.draft = nil
                }
            }
            .disabled(max <= min)
            .accessibilityLabel(title)
            Text("\(Int(draft ?? Double(value)))\(unit)")
                .monospacedDigit()
                .fontWeight(.medium)
                .frame(width: 55, alignment: .trailing)
        }
        .frame(height: 27)
    }
}

struct JobRow: View {
    let job: Snapshot.Job
    let cancel: () -> Void
    var running: Bool { job.state == "running" }
    var color: Color { job.bench ? .purple : running ? .teal : .secondary }

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: job.bench ? "gauge.with.dots.needle.67percent" : running ? "terminal" : "clock")
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(color)
                .frame(width: 32, height: 32)
                .background(color.opacity(0.13), in: .rect(cornerRadius: 9))
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(job.name).fontWeight(.medium)
                    if let agent = job.agent { Text(agent).foregroundStyle(.tint).font(.caption) }
                    if !job.project.isEmpty { Text(job.project).foregroundStyle(.secondary) }
                }
                .lineLimit(1)
                let grant = job.grant
                let resources = "\(grant.cpu) CPU · \(grant.memory) GiB" + (grant.gpu ? " · GPU" : "")
                let description = job.bench ? "Exclusive · \(grant.cpu) CPU" : resources
                Text(running ? description : job.state == "stopping" ? "Stopping…" : job.reason)
                    .foregroundStyle(.secondary).font(.caption).lineLimit(1)
            }
            Spacer(minLength: 0)
            Text(Duration.seconds(job.elapsed).formatted(.time(pattern: .minuteSecond)))
                .font(.caption.monospacedDigit()).foregroundStyle(.secondary)
            Button(action: cancel) {
                Image(systemName: "xmark.circle.fill").symbolRenderingMode(.hierarchical)
                    .font(.system(size: 16)).foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Cancel \(job.name)")
            .help("Cancel \(job.name)")
            .disabled(job.state == "stopping")
        }
        .frame(height: 42)
        .help("#\(job.id) · \(job.priority.capitalized) priority · \(job.grant.timeout)s timeout")
    }
}

struct Panel: View {
    @Bindable var store: Store

    var body: some View {
        VStack(spacing: 15) {
            header
            if let issue = store.problem {
                HStack {
                    Label(issue, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.orange).lineLimit(3).fixedSize(horizontal: false, vertical: true)
                    Spacer()
                    Button("Retry") { store.send(.status) }
                }
            }
            if let state = store.snapshot {
                if store.settings {
                    settings(state)
                } else {
                    capacity(state)
                    jobs(state)
                }
            } else if store.problem == nil {
                ProgressView().controlSize(.small).frame(height: 100)
            }
            Divider()
            HStack {
                if let state = store.snapshot {
                    Image(systemName: "memorychip")
                    Text("Memory pressure · \(state.pressure.capitalized)")
                        .foregroundStyle(["warning","critical"].contains(state.pressure) ? Color.orange : .secondary)
                }
                Spacer()
                Button("Quit dspatch") { NSApplication.shared.terminate(nil) }
                    .buttonStyle(.plain).keyboardShortcut("q")
                    .help("Close the menu bar app. Jobs continue in the scheduler.")
            }
            .font(.caption).foregroundStyle(.secondary)
        }
        .padding(18)
        .frame(width: 386)
        .background(alignment: .topLeading) {
            RadialGradient(colors: [.cyan.opacity(0.115), .clear], center: .topLeading,
                           startRadius: 0, endRadius: 260)
                .allowsHitTesting(false)
        }
        .task { await store.observe() }
    }

    var header: some View {
        HStack(spacing: 9) {
            if store.settings {
                RoundButton(title: "Back", symbol: "chevron.left") { store.settings = false }
                Text("Settings").font(.title3.weight(.semibold))
            } else {
                Image(systemName: "square.stack.3d.up.fill")
                    .symbolRenderingMode(.hierarchical).foregroundStyle(.tint)
                    .font(.system(size: 23, weight: .semibold))
                Text("dspatch").font(.system(size: 21, weight: .bold, design: .rounded))
                Spacer()
                if let s = store.snapshot {
                    let paused = s.policy.paused
                    HStack(spacing: 5) {
                        Circle().fill(paused ? .orange : .green).frame(width: 6, height: 6)
                        Text(paused ? "Paused" : s.active.isEmpty ? "Ready" : "\(s.active.count) active")
                            .font(.caption.weight(.medium)).foregroundStyle(.secondary)
                    }.padding(.trailing, 3)
                    RoundButton(title: paused ? "Resume queue" : "Pause new jobs", symbol: paused ? "play.fill" : "pause.fill") {
                        store.send(.toggle("paused", !paused))
                    }
                }
                RoundButton(title: "Settings", symbol: "gearshape") { store.settings = true }
            }
            if store.settings { Spacer() }
        }
    }

    func capacity(_ state: Snapshot) -> some View {
        let p = state.policy
        return VStack(spacing: 12) {
            HStack(spacing: 2) {
                ForEach(["quiet", "balanced", "performance", "max"], id: \.self) { name in
                    let selected = p.profile == name
                    Button {
                        store.send(.preset(name))
                    } label: {
                        Text(name.capitalized)
                            .font(.system(size: 12, weight: selected ? .semibold : .regular))
                            .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                            .padding(.horizontal, 10)
                            .frame(maxWidth: .infinity, minHeight: 28)
                            .fixedSize(horizontal: name == "performance", vertical: false)
                            .contentShape(.capsule)
                    }
                    .buttonStyle(.plain)
                    .glassEffect(selected ? .regular.interactive() : .identity, in: .capsule)
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
            .padding(3)
            .background(.quaternary.opacity(0.65), in: .capsule)
            VStack(spacing: 6) {
                Capacity(title: "CPU", icon: "cpu", value: p.cpu, min: 1, max: state.machine.cpu) {
                    store.send(.set("cpu", $0))
                }
                Capacity(title: "Memory", icon: "memorychip", value: p.memory, min: 1, max: state.machine.memory, unit: " GiB") {
                    store.send(.set("memory", $0))
                }
                Capacity(title: "GPU jobs", icon: "square.grid.3x3", value: p.gpu, min: 0, max: 8) {
                    store.send(.set("gpu", $0))
                }
                Capacity(title: "Parallel", icon: "rectangle.stack", value: p.jobs, min: 1, max: state.machine.cpu) {
                    store.send(.set("jobs", $0))
                }
            }.padding(.horizontal, 3)
        }
    }

    func jobs(_ s: Snapshot) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Divider()
            HStack {
                Text("Jobs").font(.headline)
                Spacer()
                Text("\(s.active.count) running  ·  \(s.waiting.count) waiting")
                    .foregroundStyle(.secondary).font(.caption.monospacedDigit())
            }
            if s.jobs.isEmpty {
                HStack(spacing: 12) {
                    Image(systemName: "terminal").font(.title2).foregroundStyle(.secondary)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(s.policy.paused ? "New jobs will wait" : "No jobs in the queue").fontWeight(.medium)
                        Text("dspatch run -- <command>").font(.system(.caption, design: .monospaced))
                            .textSelection(.enabled).foregroundStyle(.secondary)
                    }
                    Spacer()
                }
                .padding(14).background(.quaternary.opacity(0.45), in: .rect(cornerRadius: 14))
            } else {
                ScrollView {
                    LazyVStack(spacing: 5) {
                        ForEach(s.active + s.waiting) { job in
                            JobRow(job: job) { store.send(.cancel(job.id)) }
                        }
                    }
                }
                .frame(height: CGFloat(min(5, s.jobs.count)) * 47)
                .scrollBounceBehavior(.basedOnSize)
            }
        }
    }

    func settings(_ s: Snapshot) -> some View {
        let p = s.policy
        return VStack(alignment: .leading, spacing: 15) {
            Divider()
            HStack {
                Text("Benchmark boost")
                Spacer()
                Toggle("Benchmark boost", isOn: Binding(get: { p.boost }, set: { store.send(.toggle("boost", $0)) })).labelsHidden()
            }
            Text("Allow exclusive benchmarks to use all CPU workers and bypass the GPU job limit.")
                .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                Text("Settle time")
                Spacer()
                Picker("Settle time", selection: Binding(get: { p.settle }, set: { store.send(.set("settle", $0)) })) {
                    ForEach(Array(Set([0, 3, 5, 10, 30, 60, p.settle])).sorted(), id: \.self) { n in
                        Text(n == 0 ? "None" : "\(n) seconds").tag(n)
                    }
                }.labelsHidden().fixedSize()
            }
            Divider()
            HStack {
                Text("Memory pressure guard")
                Spacer()
                Toggle("Memory pressure guard", isOn: Binding(get: { p.pressure_guard }, set: { store.send(.toggle("pressure_guard", $0)) })).labelsHidden()
            }
            Text("Wait for memory pressure to return to normal before starting new jobs.")
                .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                Text("Default timeout")
                Spacer()
                Picker("Default timeout", selection: Binding(get: { p.timeout }, set: { store.send(.set("timeout", $0)) })) {
                    ForEach(Array(Set([60, 300, 900, 1800, 3600, 7200, 14400, p.timeout])).sorted(), id: \.self) { n in
                        Text(Duration.seconds(n).formatted(.units(allowed: [.hours, .minutes, .seconds], width: .wide))).tag(n)
                    }
                }.labelsHidden().fixedSize()
            }
            Text("dspatch \(s.version)  ·  \(s.machine.cpu) cores  ·  \(s.machine.memory) GiB")
                .font(.caption).foregroundStyle(.secondary)
        }
        .toggleStyle(.switch).controlSize(.small)
    }
}
