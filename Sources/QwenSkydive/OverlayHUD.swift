import AppKit
import Foundation
import QuartzCore

/// Transparent, click-through HUD: target reticles at the model's
/// `point_2d` coordinates, a status badge, and token/latency telemetry.
/// The window never takes focus and never eats a click.
@MainActor
public final class OverlayHUD {
    private let window: NSWindow
    private let canvas: HUDCanvas
    private var hideWorkItem: DispatchWorkItem?
    private var generation = 0

    /// The pill's centre in screen coordinates: the HUD covers the screen the pill is on.
    private var pillPoint: NSPoint?

    /// Follows the pill's screen after a display was changed or unplugged.
    public func refreshScreen() { applyScreen() }

    private func applyScreen() {
        let screen = pillPoint.flatMap { TargetDisplay.screen(containing: $0) } ?? NSScreen.screens.first ?? NSScreen.main
        window.setFrame(screen?.frame ?? NSRect(x: 0, y: 0, width: 1440, height: 900), display: true)
        updateVisibleArea(on: screen)
    }

    /// The part of the HUD canvas not covered by the menu bar and Dock, in canvas coordinates.
    private func updateVisibleArea(on screen: NSScreen?) {
        guard let screen else { canvas.visibleArea = nil; return }
        let v = screen.visibleFrame
        canvas.visibleArea = NSRect(x: v.minX - window.frame.minX, y: v.minY - window.frame.minY,
                                    width: v.width, height: v.height)
    }

    /// In panel mode the control panel is the status UI, so the HUD draws no
    /// pill and anchors the speech bubble under the panel's bottom edge.
    public func usePanel(bottomY: CGFloat, centerX: CGFloat? = nil) {
        canvas.panelMode = true
        pillPoint = NSPoint(x: centerX ?? window.frame.midX, y: bottomY + 18)
        applyScreen()
        canvas.bubbleAnchorY = bottomY - window.frame.minY
        canvas.bubbleAnchorX = centerX.map { $0 - window.frame.minX }
        canvas.needsDisplay = true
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
        scheduleHide(generation: mine, seconds: seconds)
    }

    /// Fades everything out after `seconds`, unless a newer present()/cursor move took over.
    private func scheduleHide(generation mine: Int, seconds: Double) {
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.35
                self.canvas.animator().alphaValue = 0
            }, completionHandler: { [weak self] in
                MainActor.assumeIsolated {
                    // A newer present() during the fade owns the canvas now.
                    guard let self, self.generation == mine else { return }
                    self.canvas.clear(); self.canvas.hideCursor(immediately: true); self.canvas.needsDisplay = true
                }
            })
        }
        hideWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: work)
    }

    /// Moves the agent's own cursor to a point the executor is acting on right now (called from
    /// the executor as each click is performed or, in preview, only logged; never from the plan).
    public func moveCursor(toNormalized points: [[Double]], ripples: Bool) {
        // A click can land after this batch's HUD already faded (a wait, long typing): bring the
        // canvas back and re-arm the fade, or the cursor would move on an invisible canvas.
        generation += 1
        hideWorkItem?.cancel()
        canvas.alphaValue = 1
        canvas.glideCursor(toNormalized: points, ripples: ripples)
        scheduleHide(generation: generation, seconds: 4.0)
    }

    /// Clears immediately (kill switch, task end).
    public func clear() {
        hideWorkItem?.cancel()
        generation += 1
        canvas.alphaValue = 1
        canvas.clear()
        canvas.hideCursor(immediately: true)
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
    var bubbleAnchorX: CGFloat?
    var visibleArea: NSRect?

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

    // MARK: Agent cursor
    // The agent's own pointer: a cyan arrow that glides to each target and ripples where it
    // clicks, so it is never mistaken for the person's mouse (the real pointer still moves,
    // and stays visible so the person can grab it to take over).
    private let cursorLayer = CAShapeLayer()
    private var cursorTip: CGPoint?
    private var cursorReady = false
    private var rippleLayers: [CAShapeLayer] = []

    private func prepareCursor() {
        guard !cursorReady else { return }
        cursorReady = true
        wantsLayer = true
        // Arrow with its tip at the top-left of the layer (layer space is y-up).
        let arrow = CGMutablePath()
        arrow.move(to: CGPoint(x: 1, y: 27))
        arrow.addLine(to: CGPoint(x: 1, y: 6))
        arrow.addLine(to: CGPoint(x: 6.5, y: 11))
        arrow.addLine(to: CGPoint(x: 10, y: 3))
        arrow.addLine(to: CGPoint(x: 14, y: 5))
        arrow.addLine(to: CGPoint(x: 10.5, y: 13))
        arrow.addLine(to: CGPoint(x: 18, y: 13))
        arrow.closeSubpath()
        cursorLayer.path = arrow
        cursorLayer.bounds = CGRect(x: 0, y: 0, width: 20, height: 28)
        cursorLayer.anchorPoint = CGPoint(x: 1.0 / 20.0, y: 27.0 / 28.0)   // the tip is the hotspot
        cursorLayer.fillColor = NSColor.systemCyan.cgColor
        cursorLayer.strokeColor = NSColor.white.cgColor
        cursorLayer.lineWidth = 1.6
        cursorLayer.lineJoin = .round
        cursorLayer.shadowColor = NSColor.black.cgColor
        cursorLayer.shadowOpacity = 0.4
        cursorLayer.shadowRadius = 4
        cursorLayer.shadowOffset = CGSize(width: 0, height: -2)
        cursorLayer.contentsScale = window?.backingScaleFactor ?? 2
        cursorLayer.opacity = 0
        cursorLayer.zPosition = 10
        layer?.addSublayer(cursorLayer)
    }

    private func screenPoint(_ point: [Double]) -> CGPoint? {
        guard point.count == 2, point[0].isFinite, point[1].isFinite else { return nil }
        let x = bounds.minX + bounds.width * CGFloat(min(max(point[0], 0), 1000) / 1000.0)
        let y = bounds.minY + bounds.height * (1.0 - CGFloat(min(max(point[1], 0), 1000) / 1000.0))
        return CGPoint(x: x, y: y)
    }

    /// Glides the agent cursor through the model's points (0..1000 grid), spending equal time on
    /// each leg, and ripples as it arrives at each one.
    func glideCursor(toNormalized normalized: [[Double]], ripples: Bool) {
        let targets = normalized.compactMap(screenPoint)
        guard let last = targets.last else { return }
        prepareCursor()
        let start = cursorTip ?? targets[0]
        let appearing = cursorTip == nil || cursorLayer.opacity < 0.5
        let leg = 0.25
        let total = max(0.35, leg * Double(targets.count))
        let glide = CAKeyframeAnimation(keyPath: "position")
        glide.values = ([start] + targets).map { NSValue(point: $0) }
        glide.duration = total
        glide.calculationMode = .linear
        glide.timingFunctions = targets.map { _ in CAMediaTimingFunction(name: .easeInEaseOut) }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        cursorLayer.removeAllAnimations()
        cursorLayer.position = last
        cursorLayer.opacity = 1
        CATransaction.commit()
        cursorLayer.add(glide, forKey: "glide")
        if appearing {
            let fade = CABasicAnimation(keyPath: "opacity")
            fade.fromValue = 0; fade.toValue = 1; fade.duration = 0.15
            cursorLayer.add(fade, forKey: "fadeIn")
        }
        cursorTip = last
        guard ripples else { return }
        let each = total / Double(targets.count)
        for (i, t) in targets.enumerated() { ripple(at: t, after: each * Double(i + 1)) }
    }

    private func ripple(at point: CGPoint, after delay: Double) {
        let ring = CAShapeLayer()
        ring.path = CGPath(ellipseIn: CGRect(x: -8, y: -8, width: 16, height: 16), transform: nil)
        ring.position = point
        ring.fillColor = NSColor.systemCyan.withAlphaComponent(0.25).cgColor
        ring.strokeColor = NSColor.systemCyan.cgColor
        ring.lineWidth = 2
        ring.opacity = 0
        ring.zPosition = 9
        ring.contentsScale = window?.backingScaleFactor ?? 2
        layer?.addSublayer(ring)
        rippleLayers.append(ring)
        let grow = CABasicAnimation(keyPath: "transform.scale")
        grow.fromValue = 0.6; grow.toValue = 3.2
        let fade = CABasicAnimation(keyPath: "opacity")
        fade.fromValue = 0.9; fade.toValue = 0
        let group = CAAnimationGroup()
        group.animations = [grow, fade]
        group.duration = 0.5
        group.beginTime = CACurrentMediaTime() + delay
        group.fillMode = .backwards
        ring.add(group, forKey: "ripple")
        DispatchQueue.main.asyncAfter(deadline: .now() + delay + 0.6) { [weak self] in
            ring.removeFromSuperlayer()
            self?.rippleLayers.removeAll { $0 === ring }
        }
    }

    func hideCursor(immediately: Bool = false) {
        guard cursorReady else { return }
        cursorTip = nil
        for ring in rippleLayers { ring.removeFromSuperlayer() }
        rippleLayers.removeAll()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        cursorLayer.removeAllAnimations()
        cursorLayer.opacity = 0
        CATransaction.commit()
        if !immediately {
            let fade = CABasicAnimation(keyPath: "opacity")
            fade.fromValue = 1; fade.toValue = 0; fade.duration = 0.3
            cursorLayer.add(fade, forKey: "fadeOut")
        }
    }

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
            let region = visibleArea ?? bounds
            var bx = (panelMode ? (bubbleAnchorX ?? bounds.midX) : bounds.midX) - bw / 2
            var by = (panelMode ? bubbleAnchorY : pill.minY) - 14 - bh
            // Dragged near the bottom or the Dock: put the bubble above the pill instead.
            if panelMode, by < region.minY + 8 { by = bubbleAnchorY + 36 + 14 }
            bx = min(max(bx, region.minX + 8), max(region.minX + 8, region.maxX - bw - 8))
            by = min(max(by, region.minY + 8), max(region.minY + 8, region.maxY - bh - 8))
            let bubble = NSRect(x: bx, y: by, width: bw, height: bh)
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
