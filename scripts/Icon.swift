import AppKit

// The three stacked planes match the menu bar glyph.
let directory = URL(fileURLWithPath: CommandLine.arguments[1])
for size in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let pixels = size * scale
        let image = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels,
            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
            colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        let context = NSGraphicsContext(bitmapImageRep: image)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = context
        context.cgContext.scaleBy(x: CGFloat(pixels) / 1024, y: CGFloat(pixels) / 1024)
        let rect = NSRect(x: 100, y: 100, width: 824, height: 824)
        let tile = NSBezierPath(roundedRect: rect, xRadius: 188, yRadius: 188)
        NSGradient(colors: [
            NSColor(srgbRed: 0.14, green: 0.82, blue: 1, alpha: 1),
            NSColor(srgbRed: 0.02, green: 0.39, blue: 0.98, alpha: 1),
            NSColor(srgbRed: 0.15, green: 0.12, blue: 0.69, alpha: 1)
        ])!.draw(in: tile, angle: -70)
        for i in 0..<3 {
            NSGraphicsContext.saveGraphicsState()
            context.cgContext.translateBy(x: 512, y: CGFloat(365 + 147 * i))
            context.cgContext.scaleBy(x: 1, y: 0.56)
            context.cgContext.rotate(by: .pi / 4)
            let plane = NSBezierPath(roundedRect: NSRect(x: -214, y: -214, width: 428, height: 428),
                                     xRadius: 55, yRadius: 55)
            NSGradient(starting: .white.withAlphaComponent(0.58 + CGFloat(i) * 0.21),
                       ending: .white.withAlphaComponent(0.24 + CGFloat(i) * 0.33))!.draw(in: plane, angle: -135)
            NSColor.white.withAlphaComponent(0.6).setStroke()
            plane.lineWidth = 6
            plane.stroke()
            NSGraphicsContext.restoreGraphicsState()
        }
        NSGraphicsContext.restoreGraphicsState()
        let suffix = scale == 2 ? "@2x" : ""
        let path = directory.appendingPathComponent("icon_\(size)x\(size)\(suffix).png")
        try image.representation(using: .png, properties: [:])!.write(to: path)
    }
}
