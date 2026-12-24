import SwiftUI

typealias TraceKey = KeyPath<ActivitySample, Double?>

struct TraceWindow {
    static let maxGap = 3.5
    let samples: [ActivitySample]
    let end: Double
    let span: Double
    let limit: Double

    init(_ history: [ActivitySample], range: Int, keys: [TraceKey], ceiling: Double?) {
        let now = history.last?.time ?? 0
        let start = now - Double(range)
        let visible = history.filter { $0.time >= start - Self.maxGap }
        samples = visible
        end = now
        span = min(Double(range), max(10, now - (visible.first?.time ?? now)))
        limit = ceiling ?? max(1, keys.compactMap { key in visible.compactMap { $0[keyPath: key] }.max() }.max() ?? 1) * 1.1
    }

    func follows(_ previous: Self) -> Bool {
        samples.dropLast().last?.time == previous.end && end > previous.end && end - previous.end <= Self.maxGap
    }

    func x(_ time: Double, width: Double) -> Double {
        3 + (width - 6) * (1 - (end - time) / span)
    }
}

struct TraceMotion {
    let frame: TraceWindow
    let previous: TraceWindow?
    let points: [ActivitySample]
    let start: Double
    let duration: Double

    init(_ frame: TraceWindow, from old: TraceWindow?, start: Double, duration: Double) {
        self.frame = frame
        self.start = start
        self.duration = duration
        previous = old.flatMap { duration > 0 && frame.follows($0) ? $0 : nil }
        // Keep the outgoing edge until it has scrolled past the clip.
        points = previous.map { $0.samples + frame.samples.suffix(1) } ?? frame.samples
    }

    func hit(at pointer: Double, width: Double, now: Double) -> (sample: ActivitySample?, next: Double?) {
        guard width > 6 else { return (nil, nil) }
        let progress = previous == nil ? 1 : min(1, max(0, (now - start) / duration))
        let radius = 1.5 * (width - 6) / frame.span + 3
        var distance = Double.infinity
        var nearest: ActivitySample?
        var next: Double?
        var last: (from: Double, to: Double)?

        // Only wake the tooltip at a midpoint or the edge of a gap.
        func crossing(_ from: Double, _ to: Double) {
            guard from != to else { return }
            let t = (pointer - from) / (to - from)
            if t > progress && t <= 1 {
                next = min(next ?? .infinity, start + t * duration)
            }
        }

        for sample in points {
            let to = frame.x(sample.time, width: width)
            let from = previous.map { $0.x(min($0.end, sample.time), width: width) } ?? to
            let delta = abs(pointer - (from + progress * (to - from)))
            if delta <= distance {
                nearest = sample
                distance = delta
            }
            if progress < 1 {
                if let last {
                    if max(from - last.from, to - last.to) > 2 * radius {
                        crossing(last.from + radius, last.to + radius)
                        crossing(from - radius, to - radius)
                    }
                    crossing((last.from + from) / 2, (last.to + to) / 2)
                } else {
                    crossing(from - radius, to - radius)
                }
                last = (from, to)
            }
        }
        return (distance <= radius ? nearest : nil, next)
    }
}

private struct Curve {
    let line = CGMutablePath()
    let area = CGMutablePath()
    var tip: CGPoint?
    var peak = 0.0

    init(_ window: TraceWindow, points: [ActivitySample], key: TraceKey, size: CGSize) {
        var first: CGPoint?
        var last: CGPoint?
        var previous = 0.0
        func closeArea() {
            if let first, let last {
                area.addLine(to: CGPoint(x: last.x, y: 0))
                area.addLine(to: CGPoint(x: first.x, y: 0))
                area.closeSubpath()
            }
        }
        for sample in points {
            // Collapse the incoming segment onto the old tip for matching path commands.
            let reading = sample.time > window.end ? window.samples.last ?? sample : sample
            guard let value = reading[keyPath: key] else {
                closeArea()
                first = nil
                last = nil
                continue
            }
            let point = CGPoint(x: window.x(reading.time, width: size.width),
                                y: 3 + (size.height - 6) * min(1, value / window.limit))
            if let last, sample.time - previous <= TraceWindow.maxGap {
                let dx = (point.x - last.x) / 3
                let a = CGPoint(x: last.x + dx, y: last.y)
                let b = CGPoint(x: point.x - dx, y: point.y)
                line.addCurve(to: point, control1: a, control2: b)
                area.addCurve(to: point, control1: a, control2: b)
            } else {
                closeArea()
                first = point
                line.move(to: point)
                area.move(to: point)
            }
            last = point
            previous = sample.time
            peak = max(peak, point.y)
        }
        closeArea()
        tip = last
    }
}

private final class Ink {
    let stroke = CAShapeLayer()
    let gradient = CAGradientLayer()
    let mask = CAShapeLayer()
    let dot = CALayer()

    init(in parent: CALayer) {
        stroke.fillColor = nil
        stroke.lineWidth = 1.75
        stroke.lineCap = .round
        stroke.lineJoin = .round
        gradient.mask = mask
        dot.bounds.size = CGSize(width: 5, height: 5)
        dot.cornerRadius = 2.5
        dot.shadowRadius = 0
        dot.shadowOffset = .zero
        dot.shadowOpacity = 0.2
        dot.shadowPath = CGPath(ellipseIn: dot.bounds.insetBy(dx: -2, dy: -2), transform: nil)
        for layer in [gradient, stroke, dot] { parent.addSublayer(layer) }
    }

    func draw(_ curve: Curve, from old: Curve?, color: CGColor, size: CGSize, motion: TraceMotion) {
        let rect = CGRect(origin: .zero, size: size)
        gradient.frame = rect
        mask.frame = rect
        stroke.frame = rect
        gradient.colors = [color.copy(alpha: 0.015)!, color.copy(alpha: 0.26)!]
        gradient.startPoint = .zero
        gradient.endPoint = CGPoint(x: 0, y: (curve.peak + 6) / size.height)
        mask.path = curve.area
        stroke.strokeColor = color
        stroke.path = curve.line
        dot.backgroundColor = color
        dot.shadowColor = color
        dot.isHidden = curve.tip == nil
        dot.position = curve.tip ?? .zero
        for layer in [stroke, gradient, mask, dot] { layer.removeAllAnimations() }
        guard let old, let start = old.tip, let end = curve.tip else { return }
        func tween(_ layer: CALayer, _ key: String, _ a: Any, _ b: Any) {
            let animation = CABasicAnimation(keyPath: key)
            animation.fromValue = a
            animation.toValue = b
            animation.beginTime = motion.start
            animation.duration = motion.duration
            animation.timingFunction = CAMediaTimingFunction(name: .linear)
            layer.add(animation, forKey: key)
        }
        tween(stroke, "path", old.line, curve.line)
        tween(mask, "path", old.area, curve.area)
        tween(dot, "position", start, end)
        tween(gradient, "endPoint", CGPoint(x: 0, y: (old.peak + 6) / size.height), gradient.endPoint)
    }
}

private struct Plot: NSViewRepresentable {
    let frame: TraceWindow
    let series: [(TraceKey, Color)]
    let duration: Double
    let pointer: Double?
    @Binding var selection: ActivitySample?

    final class Chart: NSView {
        var motion: TraceMotion?
        var hover: Task<Void, Never>?

        var current: Plot?
        var ink: [Ink] = []
        var lastSize: CGSize = .zero
        var scheme: ColorScheme = .light

        override func layout() {
            super.layout()
            if lastSize != bounds.size { render(from: nil) }
        }

        func render(from previous: TraceWindow?) {
            guard let current, bounds.width > 6, bounds.height > 6 else { return }
            let frame = current.frame
            let continuous = lastSize == bounds.size && current.series.allSatisfy { key, _ in
                previous?.samples.last?[keyPath: key] != nil && frame.samples.last?[keyPath: key] != nil
            }
            let motion = TraceMotion(frame, from: continuous ? previous : nil,
                                     start: CACurrentMediaTime(), duration: current.duration)
            self.motion = motion
            lastSize = bounds.size
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            let appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
            appearance?.performAsCurrentDrawingAppearance {
                for (paint, (key, color)) in zip(ink, current.series) {
                    let old = motion.previous.map { Curve($0, points: motion.points, key: key, size: bounds.size) }
                    let curve = Curve(frame, points: motion.points, key: key, size: bounds.size)
                    paint.draw(curve, from: old, color: NSColor(color).cgColor, size: bounds.size, motion: motion)
                }
            }
            CATransaction.commit()
            track()
        }

        func track() {
            hover?.cancel()
            guard let current, let pointer = current.pointer, let motion else { return }
            let width = bounds.width
            hover = Task { @MainActor in
                while !Task.isCancelled {
                    let hit = motion.hit(at: pointer, width: width, now: CACurrentMediaTime())
                    if current.selection?.time != hit.sample?.time { current.selection = hit.sample }
                    guard let next = hit.next else { return }
                    let delay = max(0, next - CACurrentMediaTime()) + 0.001
                    try? await Task.sleep(for: .seconds(delay), tolerance: .milliseconds(2))
                }
            }
        }
    }

    func makeNSView(context: Context) -> Chart {
        let chart = Chart()
        chart.wantsLayer = true
        chart.layer?.masksToBounds = true
        chart.ink = series.map { _ in Ink(in: chart.layer!) }
        return chart
    }

    func updateNSView(_ chart: Chart, context: Context) {
        let old = chart.current
        let scheme = context.environment.colorScheme
        chart.current = self
        if old?.frame.end != frame.end || old?.duration != duration || scheme != chart.scheme {
            chart.scheme = scheme
            chart.render(from: old?.frame)
        } else if old?.pointer != pointer {
            chart.track()
        }
    }

    static func dismantleNSView(_ chart: Chart, coordinator: ()) {
        chart.hover?.cancel()
    }
}

struct Trace: View {
    let activity: Activity
    let series: [(TraceKey, Color)]
    var ceiling: Double? = 1
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var pointer: Double?
    @State private var selection: ActivitySample?

    var body: some View {
        let frame = TraceWindow(activity.samples, range: activity.range, keys: series.map(\.0), ceiling: ceiling)
        let moving = activity.visible && !activity.paused && activity.error == nil && !reduced &&
            !ProcessInfo.processInfo.isLowPowerModeEnabled
        let duration = moving ? activity.sampleInterval : 0
        Plot(frame: frame, series: series, duration: duration, pointer: pointer, selection: $selection)
            .background {
                Canvas { context, size in
                    var grid = Path()
                    for row in 0...4 {
                        let y = 3 + (size.height - 6) * CGFloat(row) / 4
                        grid.move(to: CGPoint(x: 0, y: y))
                        grid.addLine(to: CGPoint(x: size.width, y: y))
                    }
                    context.stroke(grid, with: .color(.secondary.opacity(0.16)), lineWidth: 0.5)
                }
            }
            .overlay {
                if let pointer, let sample = selection {
                    Canvas { context, size in
                        let values = series.map { key, _ in
                            let v = sample[keyPath: key]
                            return ceiling == 1 ? percent(v) : bytesText(v, rate: ceiling == nil)
                        }.joined(separator: "  ·  ")
                        let text = Text("\(Int((frame.end - sample.time).rounded()))s ago   \(values)").font(.caption.monospacedDigit())
                        let label = context.resolve(text)
                        let w = label.measure(in: size).width + 14
                        let box = CGRect(x: min(max(0, pointer - w/2), size.width - w), y: 0, width: w, height: 21)
                        context.fill(Path(CGRect(x: pointer, y: 0, width: 1, height: size.height)), with: .color(.secondary))
                        context.fill(Path(roundedRect: box, cornerRadius: 6), with: .color(Color(nsColor: .windowBackgroundColor)))
                        context.draw(label, at: CGPoint(x: box.midX, y: box.midY))
                    }.allowsHitTesting(false)
                }
            }
            .onContinuousHover { phase in
                switch phase {
                case .active(let point): pointer = point.x
                case .ended:
                    pointer = nil
                    selection = nil
                }
            }
    }
}
