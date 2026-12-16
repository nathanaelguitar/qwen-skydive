import AppKit
import Foundation

/// Transparent, click-through HUD: target reticles at the model's
/// `point_2d` coordinates, a status badge, and token/latency telemetry.
/// The window never takes focus and never eats a click.
@MainActor
public final class OverlayHUD {
    private let window: NSWindow
    private let canvas: HUDCanvas
    private var hideWorkItem: DispatchWorkItem?

    public init() {
        // AppKit orders `screens` with the primary display first, which is the
        // same display CGMainDisplayID names and the executor clicks on.
        // `NSScreen.main` means "screen with the key window" and can be a
        // different monitor.
        let screen = NSScreen.screens.first ?? NSScreen.main
        let frame = screen?.frame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        canvas = HUDCanvas(frame: frame)
        window = NSWindow(contentRect: frame,
                          styleMask: .borderless,
                          backing: .buffered,
                          defer: true)
        window.isOpaque = false
        window.backgroundColor = .clear
        window.hasShadow = false
        window.level = .floating
        window.ignoresMouseEvents = true
        window.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary]
        window.contentView = canvas
        window.orderFrontRegardless()
    }

    /// Draws rings at normalized 0..1000 points plus the status badge and
    /// telemetry line; the overlay auto-hides after `seconds` (default 4).
    public func present(status: String,
                        points: [[Double]],
                        telemetry: String,
                        seconds: Double = 4.0) {
        canvas.update(status: status, points: points, telemetry: telemetry)
        canvas.needsDisplay = true
        hideWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in self?.canvas.clear() }
        hideWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: work)
    }

    /// Clears immediately (kill switch, task end).
    public func clear() {
        hideWorkItem?.cancel()
        canvas.clear()
        canvas.needsDisplay = true
    }
}

/// Draws the reticles, badge and telemetry with CoreGraphics.
@MainActor
private final class HUDCanvas: NSView {
    private var status = ""
    private var points: [[Double]] = []
    private var telemetry = ""

    func update(status: String, points: [[Double]], telemetry: String) {
        self.status = status
        self.points = points
        self.telemetry = telemetry
    }

    func clear() {
        status = ""
        points = []
        telemetry = ""
    }

    override var isFlipped: Bool { false }

    override func draw(_ dirtyRect: NSRect) {
        guard !status.isEmpty || !points.isEmpty || !telemetry.isEmpty else { return }
        let context = NSGraphicsContext.current?.cgContext

        // Reticle rings at each point_2d (normalized 0..1000, top-left origin).
        context?.setStrokeColor(NSColor.systemCyan.withAlphaComponent(0.9).cgColor)
        context?.setLineWidth(2)
        for point in points {
            guard point.count == 2 else { continue }
            let x = bounds.minX + bounds.width * CGFloat(min(max(point[0], 0), 1000) / 1000.0)
            let y = bounds.minY + bounds.height * (1.0 - CGFloat(min(max(point[1], 0), 1000) / 1000.0))
            let radius: CGFloat = 18
            context?.strokeEllipse(in: CGRect(x: x - radius, y: y - radius,
                                              width: radius * 2, height: radius * 2))
            context?.move(to: CGPoint(x: x - radius * 1.6, y: y))
            context?.addLine(to: CGPoint(x: x + radius * 1.6, y: y))
            context?.move(to: CGPoint(x: x, y: y - radius * 1.6))
            context?.addLine(to: CGPoint(x: x, y: y + radius * 1.6))
            context?.strokePath()
        }

        // Status badge, top-left.
        let badge = NSRect(x: 24, y: bounds.height - 64, width: 340, height: 40)
        let badgePath = NSBezierPath(roundedRect: badge, xRadius: 10, yRadius: 10)
        NSColor.black.withAlphaComponent(0.65).setFill()
        badgePath.fill()
        let badgeStyle = NSMutableParagraphStyle()
        badgeStyle.alignment = .center
        let badgeAttributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedSystemFont(ofSize: 16, weight: .semibold),
            .foregroundColor: NSColor.white,
            .paragraphStyle: badgeStyle,
        ]
        NSString(string: "SKYDIVE • \(status)").draw(in: badge, withAttributes: badgeAttributes)

        // Telemetry line under the badge.
        if !telemetry.isEmpty {
            let telemetryRect = NSRect(x: 24, y: bounds.height - 92, width: 640, height: 24)
            let telemetryAttributes: [NSAttributedString.Key: Any] = [
                .font: NSFont.monospacedSystemFont(ofSize: 12, weight: .regular),
                .foregroundColor: NSColor.white.withAlphaComponent(0.85),
            ]
            NSString(string: telemetry).draw(in: telemetryRect, withAttributes: telemetryAttributes)
        }
    }
}
