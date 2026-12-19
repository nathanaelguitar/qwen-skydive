// Draws the app icon (1024x1024 PNG): a blue-to-cyan squircle with a white
// paper plane and a target ring. Usage: swift make_icon.swift out.png
import AppKit

let size: CGFloat = 1024
let image = NSImage(size: NSSize(width: size, height: size), flipped: false) { rect in
    let inset: CGFloat = 100
    let body = rect.insetBy(dx: inset, dy: inset)
    let path = NSBezierPath(roundedRect: body, xRadius: 185, yRadius: 185)
    NSGraphicsContext.saveGraphicsState()
    let shadow = NSShadow()
    shadow.shadowColor = NSColor.black.withAlphaComponent(0.35)
    shadow.shadowBlurRadius = 30
    shadow.shadowOffset = NSSize(width: 0, height: -14)
    shadow.set()
    NSColor.black.setFill()
    path.fill()
    NSGraphicsContext.restoreGraphicsState()
    NSGradient(colors: [NSColor(calibratedRed: 0.10, green: 0.30, blue: 0.95, alpha: 1),
                        NSColor(calibratedRed: 0.10, green: 0.78, blue: 0.95, alpha: 1)])!
        .draw(in: path, angle: -50)
    // Soft highlight on the top edge.
    NSGraphicsContext.saveGraphicsState()
    path.addClip()
    NSGradient(colors: [NSColor.white.withAlphaComponent(0.22), NSColor.white.withAlphaComponent(0)])!
        .draw(in: NSRect(x: body.minX, y: body.midY, width: body.width, height: body.height / 2), angle: -90)
    NSGraphicsContext.restoreGraphicsState()
    // Target ring.
    NSColor.white.withAlphaComponent(0.28).setStroke()
    let ring = NSBezierPath(ovalIn: NSRect(x: 290, y: 290, width: 444, height: 444))
    ring.lineWidth = 22
    ring.stroke()
    // Paper plane.
    let config = NSImage.SymbolConfiguration(pointSize: 420, weight: .semibold)
        .applying(.init(paletteColors: [.white]))
    if let plane = NSImage(systemSymbolName: "paperplane.fill", accessibilityDescription: nil)?
        .withSymbolConfiguration(config) {
        let s = plane.size
        plane.draw(in: NSRect(x: (size - s.width) / 2, y: (size - s.height) / 2 + 6, width: s.width, height: s.height))
    }
    return true
}
let rep = NSBitmapImageRep(data: image.tiffRepresentation!)!
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
