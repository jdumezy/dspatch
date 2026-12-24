import SwiftUI

enum Instrument: String, CaseIterable {
    case cpu = "cpu.fill"
    case memory = "memorychip"
    case gpu = "display"
    case parallel = "square.grid.2x2.fill"
    case disk = "internaldrive.fill"
    case network = "network"
    case jobs = "terminal.fill"
    case benchmark = "gauge.with.dots.needle.67percent"
    case waiting = "clock.fill"

    private var colors: (light: UInt32, dark: UInt32) {
        switch self {
        case .cpu: (0x0876DC, 0x54B3FF)
        case .memory: (0x008574, 0x44D4BD)
        case .gpu, .benchmark: (0x7051CD, 0xAA98FF)
        case .parallel: (0x4964C6, 0x91ACFF)
        case .disk: (0x4863B8, 0x99AEFF)
        case .network: (0x007A99, 0x44CCE4)
        case .jobs: (0x395170, 0x9FB5CF)
        case .waiting: (0xAD630B, 0xFFC36C)
        }
    }

    var tint: Color { Self.palette[self]! }

    private static let palette = Dictionary(uniqueKeysWithValues: allCases.map { ($0, $0.makeColor()) })

    private func makeColor() -> Color {
        let pair = colors
        return Color(nsColor: NSColor(name: nil) { appearance in
            let hex = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? pair.dark : pair.light
            return NSColor(srgbRed: CGFloat(hex >> 16) / 255, green: CGFloat(hex >> 8 & 255) / 255,
                           blue: CGFloat(hex & 255) / 255, alpha: 1)
        })
    }
}

struct Badge: View {
    let instrument: Instrument
    var size: CGFloat = 24

    var body: some View {
        let tile = RoundedRectangle(cornerRadius: size * 0.275, style: .continuous)
        Image(systemName: instrument.rawValue)
            .font(.system(size: size * 0.56, weight: .medium))
            .symbolRenderingMode(.hierarchical)
            .foregroundStyle(.white)
            .frame(width: size, height: size)
            .background(instrument.tint.gradient, in: tile)
            .background(.black, in: tile)
            .overlay(tile.fill(LinearGradient(colors: [.white.opacity(0.18), .clear, .black.opacity(0.12)],
                                              startPoint: .top, endPoint: .bottom)))
            .overlay(tile.strokeBorder(.white.opacity(0.28), lineWidth: 0.6))
            .shadow(color: .black.opacity(0.09), radius: 1, y: 1)
            .accessibilityHidden(true)
    }
}

struct CoreMeter: NSViewRepresentable {
    let value: Double
    let color: Instrument
    let animate: Bool

    final class Bar: NSView {
        let fill = CALayer()
        var fraction: Double = 0

        override func layout() {
            super.layout()
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            fill.frame = CGRect(x: 0, y: 0, width: bounds.width * fraction, height: bounds.height)
            fill.cornerRadius = min(fill.bounds.width, bounds.height) / 2
            layer?.cornerRadius = bounds.height / 2
            CATransaction.commit()
        }
    }

    func makeNSView(context: Context) -> Bar {
        let bar = Bar()
        bar.wantsLayer = true
        bar.fill.anchorPoint = CGPoint(x: 0, y: 0.5)
        bar.layer?.addSublayer(bar.fill)
        return bar
    }

    func updateNSView(_ bar: Bar, context: Context) {
        let scheme = context.environment.colorScheme
        let appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
        appearance?.performAsCurrentDrawingAppearance {
            bar.layer?.backgroundColor = NSColor.quaternaryLabelColor.cgColor
            bar.fill.backgroundColor = NSColor(color.tint).cgColor
        }
        let width = bar.bounds.width * value
        let old = bar.fill.bounds.width
        bar.fraction = value
        bar.needsLayout = true
        if animate && abs(width - old) >= 1 {
            let animation = CABasicAnimation(keyPath: "bounds.size.width")
            animation.fromValue = old
            animation.toValue = width
            animation.duration = 0.3
            animation.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            bar.fill.add(animation, forKey: "level")
        }
    }
}
