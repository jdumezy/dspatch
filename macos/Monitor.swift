import SwiftUI

private actor Sampler {
    private var meter = SystemMeter()
    private let connection = Connection()

    func next() async throws -> (Snapshot, ActivitySample, [Int: [Worker]]) {
        let state = try await connection.send(.monitor)
        try Task.checkCancellation()
        let (sample, workers) = meter.read(state.jobs)
        return (state, sample, workers)
    }
}

@MainActor @Observable
final class Activity {
    let hardware = Hardware()
    var range = 60
    var state: Snapshot?
    var samples: [ActivitySample] = []
    var workers: [Int: [Worker]] = [:]
    var error: String?
    var paused = false { didSet { update() } }
    var visible = false { didSet { update() } }
    private var task: Task<Void, Never>?

    var sampleInterval: TimeInterval {
        let slow = ProcessInfo.processInfo.isLowPowerModeEnabled ||
            state?.active.contains(where: { $0.bench }) == true
        return slow ? 2.5 : 1.5
    }

    static func nextDeadline(from deadline: ContinuousClock.Instant, interval: Double,
                             now: ContinuousClock.Instant) -> ContinuousClock.Instant {
        let step = Duration.seconds(interval)
        let next = deadline + step
        return next > now ? next : now + step
    }

    private func update() {
        guard visible && !paused else {
            task?.cancel()
            task = nil
            return
        }
        guard task == nil else { return }
        task = Task { [weak self] in
            let sampler = Sampler()
            let clock = ContinuousClock()
            var deadline = clock.now
            while !Task.isCancelled {
                if clock.now - deadline > .milliseconds(16) { deadline = clock.now }
                do {
                    let (status, sample, workers) = try await sampler.next()
                    guard let self, !Task.isCancelled else { return }
                    self.state = status
                    self.workers = workers
                    self.samples.append(sample)
                    self.samples.removeAll { sample.time - $0.time > 300 + TraceWindow.maxGap }
                    self.error = nil
                } catch {
                    if Task.isCancelled { return }
                    self?.error = error.localizedDescription
                }
                guard let interval = self?.sampleInterval else { return }
                deadline = Self.nextDeadline(from: deadline, interval: interval, now: clock.now)
                try? await clock.sleep(until: deadline, tolerance: .milliseconds(2))
            }
        }
    }
}

@MainActor
final class MonitorWindow: NSObject, NSWindowDelegate, NSToolbarDelegate {
    static let shared = MonitorWindow()
    private var window: NSWindow?
    private var activity: Activity?

    func toggle() {
        if let window {
            if window.isMiniaturized { window.deminiaturize(nil) }
            else if window.occlusionState.contains(.visible) {
                window.close()
                return
            }
            window.makeKeyAndOrderFront(nil)
        } else {
            let activity = Activity()
            let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 970, height: 740),
                                  styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
                                  backing: .buffered, defer: false)
            window.title = "dspatch Activity"
            window.toolbarStyle = .unified
            window.titlebarSeparatorStyle = .none
            self.activity = activity
            let toolbar = NSToolbar(identifier: "Activity")
            toolbar.displayMode = .iconOnly
            toolbar.delegate = self
            window.toolbar = toolbar
            window.subtitle = activity.hardware.chip
            window.isOpaque = false
            window.backgroundColor = .clear
            window.isReleasedWhenClosed = false
            window.contentMinSize = NSSize(width: 800, height: 580)
            window.center()
            window.setFrameAutosaveName("dspatchActivity")
            let host = NSHostingView(rootView: MonitorView(activity: activity))
            host.sizingOptions = []
            window.contentView = host
            window.delegate = self
            self.window = window
            window.makeKeyAndOrderFront(nil)
            activity.visible = window.occlusionState.contains(.visible)
        }
        NSApp.activate()
    }

    private let live = NSToolbarItem.Identifier("sampling")
    private let range = NSToolbarItem.Identifier("range")
    private let pause = NSToolbarItem.Identifier("pause")

    func toolbarAllowedItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        [.flexibleSpace, live, range, pause]
    }

    func toolbarDefaultItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        toolbarAllowedItemIdentifiers(toolbar)
    }

    func toolbar(_ toolbar: NSToolbar, itemForItemIdentifier id: NSToolbarItem.Identifier,
                 willBeInsertedIntoToolbar flag: Bool) -> NSToolbarItem? {
        guard let activity else { return nil }
        switch id {
        case live:
            let item = NSToolbarItem(itemIdentifier: id)
            let label = NSHostingView(rootView: SamplingStatus(activity: activity))
            item.view = label
            item.isBordered = false
            item.label = "Sampling status"
            return item
        case range:
            let item = NSToolbarItem(itemIdentifier: id)
            item.view = NSHostingView(rootView: HistoryRange(activity: activity))
            item.isBordered = false
            item.label = "History"
            item.toolTip = "Visible history"
            return item
        case pause:
            let item = NSToolbarItem(itemIdentifier: id)
            item.target = self
            item.action = #selector(toggleSampling)
            updateButton(item)
            return item
        default: return nil
        }
    }

    @objc private func toggleSampling(_ sender: NSToolbarItem) {
        activity?.paused.toggle()
        updateButton(sender)
    }

    private func updateButton(_ item: NSToolbarItem) {
        let paused = activity?.paused == true
        item.label = paused ? "Resume sampling" : "Pause sampling"
        item.toolTip = item.label
        item.image = NSImage(systemSymbolName: paused ? "play.fill" : "pause.fill", accessibilityDescription: item.label)
    }

    func windowDidChangeOcclusionState(_ notification: Notification) {
        activity?.visible = window?.occlusionState.contains(.visible) == true
    }

    func windowWillClose(_ notification: Notification) {
        activity?.visible = false
        window?.delegate = nil
        window = nil
        activity = nil
    }
}

private struct HistoryRange: View {
    let activity: Activity
    @Namespace private var selection
    @Environment(\.accessibilityReduceMotion) private var reduced

    var body: some View {
        HStack(spacing: 0) {
            ForEach([1, 5], id: \.self) { minutes in
                let selected = activity.range == minutes * 60
                Button {
                    activity.range = minutes * 60
                } label: {
                    Text("\(minutes) min")
                        .font(.callout.weight(.medium))
                        .frame(width: 56, height: 24)
                        .foregroundStyle(selected ? .primary : .secondary)
                        .contentShape(.capsule)
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(selected ? .isSelected : [])
                .background {
                    if selected {
                        Capsule().fill(.primary.opacity(0.13))
                            .matchedGeometryEffect(id: "selection", in: selection)
                    }
                }
            }
        }
        .padding(3).background(.quaternary.opacity(0.65), in: .capsule)
        .fixedSize()
        .animation(reduced ? nil : .snappy(duration: 0.22), value: activity.range)
    }
}

private struct SamplingStatus: View {
    let activity: Activity

    var body: some View {
        HStack(spacing: 6) {
            Circle().fill(activity.error != nil ? .red : activity.paused ? .orange : .green)
                .frame(width: 7, height: 7)
            Text(activity.error != nil ? "Disconnected" : activity.paused ? "Paused" : "Live")
                .font(.callout.weight(.medium)).foregroundStyle(.secondary)
        }.fixedSize().padding(.horizontal, 6)
    }
}

func bytesText(_ bytes: Double?, rate: Bool = false) -> String {
    guard var value = bytes else { return "–" }
    let units = rate ? ["B", "KB", "MB", "GB", "TB"] : ["B", "KiB", "MiB", "GiB", "TiB"]
    let scale = rate ? 1000.0 : 1024.0
    var i = 0
    while value >= scale && i < units.count - 1 { i += 1; value /= scale }
    return String(format: value < 100 && i > 0 ? "%.1f" : "%.0f", value) + " " + units[i] + (rate ? "/s" : "")
}

func percent(_ value: Double?) -> String {
    value.map { "\(Int(($0 * 100).rounded()))%" } ?? "–"
}

private extension View {
    func surface() -> some View {
        self.padding(16)
            .background(.background.opacity(0.64), in: .rect(cornerRadius: 18))
            .background(LinearGradient(colors: [.white.opacity(0.085), .clear], startPoint: .top, endPoint: .bottom),
                        in: .rect(cornerRadius: 18))
            .overlay(RoundedRectangle(cornerRadius: 18).strokeBorder(.primary.opacity(0.065)))
    }
}

struct MonitorView: View {
    @Bindable var activity: Activity
    @Environment(\.accessibilityReduceMotion) private var reduced
    private var animate: Bool { !reduced && !ProcessInfo.processInfo.isLowPowerModeEnabled }
    private var last: ActivitySample? { activity.samples.last }
    var body: some View {
        VStack(spacing: 13) {
            if let error = activity.error {
                Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.orange).lineLimit(1)
            }
            ScrollView {
                VStack(spacing: 13) {
                    HStack(spacing: 13) {
                        cpu
                        VStack(spacing: 13) { memory; gpu }
                    }.frame(height: 270)
                    HStack(spacing: 13) {
                        transfer("Disk", .disk, "Read", "Write", \.disk.incoming, \.disk.outgoing, Instrument.cpu.tint, Instrument.gpu.tint)
                        transfer("Network", .network, "Down", "Up", \.network.incoming, \.network.outgoing, Instrument.memory.tint, Instrument.parallel.tint)
                    }.frame(height: 99)
                    Workloads(activity: activity).surface()
                }
            }.scrollBounceBehavior(.basedOnSize)
        }
        .monospacedDigit()
        .animation(animate ? .smooth(duration: 0.2) : nil, value: activity.range)
        .padding(.horizontal, 18).padding(.bottom, 15).padding(.top, 6)
        .background {
            ZStack {
                Rectangle().fill(.thinMaterial)
                RadialGradient(colors: [Instrument.cpu.tint.opacity(0.105), .clear], center: .topLeading, startRadius: 0, endRadius: 520)
                RadialGradient(colors: [Instrument.gpu.tint.opacity(0.09), .clear], center: .bottomTrailing, startRadius: 0, endRadius: 490)
            }.ignoresSafeArea()
        }
    }

    private func heading(_ title: String, _ instrument: Instrument, _ value: String) -> some View {
        HStack(spacing: 7) {
            Badge(instrument: instrument, size: 25)
            Text(title).font(.headline)
            Spacer()
            Text(value).font(.system(size: 20, weight: .semibold, design: .rounded))
        }
    }

    private var cpu: some View {
        VStack(spacing: 10) {
            heading("CPU", .cpu, percent(last?.cpu))
            Trace(activity: activity, series: [(\.cpu, Instrument.cpu.tint)]).id(activity.range)
            let values = last?.cores ?? []
            let labels = activity.hardware.labels
            let kinds = Set(values.indices.map { labels[$0] ?? "Core" }).sorted()
            ForEach(kinds, id: \.self) { kind in
                let cores = values.indices.filter { (labels[$0] ?? "Core") == kind }
                HStack(spacing: 4) {
                    Text(kind).font(.caption).foregroundStyle(.secondary).frame(width: 77, alignment: .leading)
                    ForEach(cores, id: \.self) { id in
                        let value = values[id]
                        let color: Instrument = kind == "Super" ? .parallel : kind == "Efficiency" ? .memory : .cpu
                        CoreMeter(value: value, color: color, animate: animate)
                            .frame(height: 9)
                            .help("\(kind) core \(id + 1) · \(percent(value))")
                            .accessibilityLabel("Core \(id + 1), \(percent(value))")
                    }
                    Text(percent(cores.map { values[$0] }.reduce(0,+) / Double(cores.count)))
                        .font(.caption).frame(width: 37, alignment: .trailing)
                }
            }
        }.frame(maxWidth: .infinity, maxHeight: .infinity).surface()
    }

    private var memory: some View {
        VStack(spacing: 6) {
            let total = activity.hardware.memory
            heading("Memory", .memory, "\(bytesText(last?.memory)) / \(bytesText(total))")
            Trace(activity: activity, series: [(\.memory, Instrument.memory.tint)], ceiling: total).id(activity.range).frame(minHeight: 40)
            HStack {
                Text("Compressed \(bytesText(last?.compressed))")
                Spacer()
                Text("Swap \(bytesText(last?.swap))")
                Spacer()
                let pressure = activity.state?.pressure ?? "unknown"
                Text(pressure.capitalized).foregroundStyle(pressure == "normal" ? Color.green : pressure == "critical" ? .red : .orange)
                    .help("Memory pressure")
            }.font(.caption).foregroundStyle(.secondary)
        }.frame(maxWidth: .infinity).surface()
    }

    private var gpu: some View {
        VStack(spacing: 6) {
            heading("GPU", .gpu, percent(last?.gpu))
            Trace(activity: activity, series: [(\.gpu, Instrument.gpu.tint)]).id(activity.range)
        }.frame(maxWidth: .infinity).surface()
    }

    private func transfer(_ title: String, _ icon: Instrument, _ a: String, _ b: String,
                          _ first: KeyPath<ActivitySample, Double?>, _ second: KeyPath<ActivitySample, Double?>,
                          _ primary: Color, _ secondary: Color) -> some View {
        HStack(spacing: 15) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 7) {
                    Badge(instrument: icon)
                    Text(title).font(.headline)
                }
                ForEach([a, b], id: \.self) { key in
                    HStack(spacing: 5) {
                        Circle().fill(key == a ? primary : secondary).frame(width: 6, height: 6)
                        Text(key).foregroundStyle(.secondary)
                        Spacer()
                        Text(bytesText(last?[keyPath: key == a ? first : second], rate: true))
                    }.font(.caption)
                }
            }.frame(width: 140)
            Trace(activity: activity, series: [(first, primary), (second, secondary)], ceiling: nil).id(activity.range)
        }.frame(maxWidth: .infinity).surface()
    }
}
