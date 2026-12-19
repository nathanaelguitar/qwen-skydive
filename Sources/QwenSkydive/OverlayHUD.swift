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
    private var generation = 0

    /// In panel mode the control panel is the status UI, so the HUD draws no
    /// pill and anchors the speech bubble under the panel's bottom edge.
    /// Follows the primary display after it was changed or unplugged.
    public func refreshScreen() {
        let screen = NSScreen.screens.first ?? NSScreen.main
        window.setFrame(screen?.frame ?? NSRect(x: 0, y: 0, width: 1440, height: 900), display: true)
    }

    public func usePanel(bottomY: CGFloat) {
        canvas.panelMode = true
        canvas.bubbleAnchorY = bottomY - window.frame.minY
    }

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
                        message: String = "",
                        seconds: Double = 4.0) {
        generation += 1
        let mine = generation
        canvas.update(status: status, points: points, telemetry: telemetry, message: message)
        canvas.needsDisplay = true
        hideWorkItem?.cancel()
        canvas.alphaValue = 1
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.35
                self.canvas.animator().alphaValue = 0
            }, completionHandler: { [weak self] in
                MainActor.assumeIsolated {
                    // A newer present() during the fade owns the canvas now.
                    guard let self, self.generation == mine else { return }
                    self.canvas.clear(); self.canvas.needsDisplay = true
                }
            })
        }
        hideWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: work)
    }

    /// Clears immediately (kill switch, task end).
    public func clear() {
        hideWorkItem?.cancel()
        generation += 1
        canvas.alphaValue = 1
        canvas.clear()
        canvas.needsDisplay = true
    }
}

/// Draws numbered target markers and a top-center status pill with CoreGraphics.
@MainActor
final class HUDCanvas: NSView {
    private var status = ""
    private var points: [[Double]] = []
    private var telemetry = ""
    private var message = ""
    var panelMode = false
    var bubbleAnchorY: CGFloat = 0

    func update(status: String, points: [[Double]], telemetry: String, message: String = "") {
        self.status = status
        self.points = points
        self.telemetry = telemetry
        self.message = message
    }

    func clear() {
        message = ""
        status = ""
        points = []
        telemetry = ""
    }

    override var isFlipped: Bool { false }

    /// Dot color by agent state: acting, done, waiting on the user, idle.
    private func stateColor() -> NSColor {
        switch status {
        case "acting": return .systemCyan
        case "done": return .systemGreen
        case "need_input": return .systemOrange
        default: return NSColor(white: 0.7, alpha: 1)
        }
    }

    override func draw(_ dirtyRect: NSRect) {
        guard !status.isEmpty || !points.isEmpty || !telemetry.isEmpty || !message.isEmpty,
              let context = NSGraphicsContext.current?.cgContext else { return }
        let accent = stateColor()

        // Numbered target markers at each point_2d (0..1000 grid, top-left origin).
        for (index, point) in points.enumerated() where point.count == 2 {
            let x = bounds.minX + bounds.width * CGFloat(min(max(point[0], 0), 1000) / 1000.0)
            let y = bounds.minY + bounds.height * (1.0 - CGFloat(min(max(point[1], 0), 1000) / 1000.0))
            let center = CGPoint(x: x, y: y)
            // Soft glow, outer ring, center dot.
            context.setFillColor(NSColor.systemCyan.withAlphaComponent(0.16).cgColor)
            context.fillEllipse(in: CGRect(x: x - 30, y: y - 30, width: 60, height: 60))
            context.setStrokeColor(NSColor.white.withAlphaComponent(0.95).cgColor)
            context.setLineWidth(3.5)
            context.strokeEllipse(in: CGRect(x: x - 18, y: y - 18, width: 36, height: 36))
            context.setStrokeColor(NSColor.systemCyan.cgColor)
            context.setLineWidth(2)
            context.strokeEllipse(in: CGRect(x: x - 18, y: y - 18, width: 36, height: 36))
            context.setFillColor(NSColor.systemCyan.cgColor)
            context.fillEllipse(in: CGRect(x: center.x - 3.5, y: center.y - 3.5, width: 7, height: 7))
            if points.count > 1 {
                // Step number chip, upper right of the ring.
                let chip = NSRect(x: x + 14, y: y + 14, width: 22, height: 22)
                NSColor.black.withAlphaComponent(0.78).setFill()
                NSBezierPath(ovalIn: chip).fill()
                let style = NSMutableParagraphStyle()
                style.alignment = .center
                NSString(string: "\(index + 1)").draw(
                    in: chip.insetBy(dx: 0, dy: 3),
                    withAttributes: [.font: NSFont.systemFont(ofSize: 12, weight: .bold),
                                     .foregroundColor: NSColor.white,
                                     .paragraphStyle: style])
            }
        }

        // Status pill, top center: state dot, label, telemetry underneath.
        let label = status.isEmpty ? "Skydive" : "Skydive  ·  " + status.replacingOccurrences(of: "_", with: " ")
        let titleAttrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 15, weight: .semibold),
            .foregroundColor: NSColor.white]
        let detailAttrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedSystemFont(ofSize: 11, weight: .regular),
            .foregroundColor: NSColor.white.withAlphaComponent(0.62)]
        let titleSize = NSString(string: label).size(withAttributes: titleAttrs)
        let detailSize = telemetry.isEmpty ? .zero : NSString(string: telemetry).size(withAttributes: detailAttrs)
        let width = max(titleSize.width + 62, detailSize.width + 40, 220)
        let height: CGFloat = telemetry.isEmpty ? 40 : 54
        let pill = NSRect(x: bounds.midX - width / 2, y: bounds.height - height - 22, width: width, height: height)
        if !panelMode {
        let pillPath = NSBezierPath(roundedRect: pill, xRadius: height / 2.6, yRadius: height / 2.6)
        context.saveGState()
        context.setShadow(offset: CGSize(width: 0, height: -4), blur: 18,
                          color: NSColor.black.withAlphaComponent(0.35).cgColor)
        NSColor(white: 0.07, alpha: 0.82).setFill()
        pillPath.fill()
        context.restoreGState()
        NSColor.white.withAlphaComponent(0.14).setStroke()
        pillPath.lineWidth = 1
        pillPath.stroke()

        let titleY = telemetry.isEmpty ? pill.midY - titleSize.height / 2 : pill.maxY - 11 - titleSize.height
        let dot = NSRect(x: pill.minX + 18, y: titleY + titleSize.height / 2 - 5, width: 10, height: 10)
        accent.withAlphaComponent(0.28).setFill()
        NSBezierPath(ovalIn: dot.insetBy(dx: -4, dy: -4)).fill()
        accent.setFill()
        NSBezierPath(ovalIn: dot).fill()
        NSString(string: label).draw(at: NSPoint(x: dot.maxX + 12, y: titleY), withAttributes: titleAttrs)
        if !telemetry.isEmpty {
            NSString(string: telemetry).draw(at: NSPoint(x: pill.minX + 18, y: pill.minY + 8),
                                             withAttributes: detailAttrs)
        }

        }

        // Speech bubble under the pill: the model's one-sentence thought.
        if !message.isEmpty {
            let para = NSMutableParagraphStyle()
            para.alignment = .center
            para.lineBreakMode = .byWordWrapping
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 20, weight: .regular),
                .foregroundColor: NSColor(white: 0.08, alpha: 1),
                .paragraphStyle: para]
            let maxText: CGFloat = 440
            let box = NSString(string: message).boundingRect(
                with: NSSize(width: maxText, height: 400),
                options: [.usesLineFragmentOrigin, .usesFontLeading], attributes: attrs)
            let bw = ceil(box.width) + 44, bh = ceil(box.height) + 32
            let bubble = NSRect(x: bounds.midX - bw / 2, y: (panelMode ? bubbleAnchorY : pill.minY) - 14 - bh, width: bw, height: bh)
            context.saveGState()
            context.setShadow(offset: CGSize(width: 0, height: -5), blur: 22,
                              color: NSColor.black.withAlphaComponent(0.28).cgColor)
            NSColor.white.withAlphaComponent(0.97).setFill()
            NSBezierPath(roundedRect: bubble, xRadius: 26, yRadius: 26).fill()
            context.restoreGState()
            NSString(string: message).draw(
                in: bubble.insetBy(dx: 22, dy: 16), withAttributes: attrs)
        }
    }
}
