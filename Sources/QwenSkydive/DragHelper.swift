import AppKit
import Foundation

/// The app icon you drag into a System Settings privacy list.
@MainActor
private final class DragIconView: NSView, NSDraggingSource {
    private let icon = NSApp.applicationIconImage

    override func draw(_ dirtyRect: NSRect) {
        icon?.draw(in: bounds)
    }

    override var mouseDownCanMoveWindow: Bool { false }
    override var isOpaque: Bool { false }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func mouseDown(with event: NSEvent) {
        let item = NSDraggingItem(pasteboardWriter: Bundle.main.bundleURL as NSURL)
        item.setDraggingFrame(bounds, contents: icon)
        beginDraggingSession(with: [item], event: event, source: self)
    }

    nonisolated func draggingSession(_ session: NSDraggingSession,
                                     sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
        .copy
    }

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .openHand)
    }
}

/// A small floating card that sits under the System Settings window with the
/// app icon on it, so granting a permission is "drag this into the list" and
/// not a hunt through menus. It follows the Settings window, turns into a
/// check mark when the permission lands, and goes away on its own.
@MainActor
final class DragHelper {
    static let shared = DragHelper()

    private var panel: NSPanel?
    private var label: NSTextField?
    private var timer: Timer?
    private var permission: Permission?
    private var missingTicks = 0
    private var finished = false

    private static let size = NSSize(width: 440, height: 84)

    func show(for permission: Permission) {
        hide()
        self.permission = permission
        missingTicks = 0
        finished = false

        let panel = NSPanel(contentRect: NSRect(origin: .zero, size: Self.size),
                            styleMask: [.borderless, .nonactivatingPanel],
                            backing: .buffered, defer: false)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.level = .floating
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        panel.isMovableByWindowBackground = true

        let card = NSView(frame: NSRect(origin: .zero, size: Self.size))
        card.wantsLayer = true
        card.layer?.backgroundColor = NSColor(white: 0.1, alpha: 0.97).cgColor
        card.layer?.cornerRadius = 22
        card.layer?.borderWidth = 1
        card.layer?.borderColor = NSColor.white.withAlphaComponent(0.14).cgColor

        let icon = DragIconView(frame: NSRect(x: 18, y: 14, width: 56, height: 56))
        card.addSubview(icon)

        let text = NSTextField(wrappingLabelWithString: "")
        text.frame = NSRect(x: 90, y: 12, width: 330, height: 60)
        text.isEditable = false
        text.isBordered = false
        text.drawsBackground = false
        text.textColor = .white
        text.font = .systemFont(ofSize: 14, weight: .regular)
        card.addSubview(text)
        label = text
        setText(for: permission)

        panel.contentView = card
        self.panel = panel
        reposition()
        panel.orderFrontRegardless()

        timer = Timer.scheduledTimer(withTimeInterval: 0.4, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
    }

    func hide() {
        timer?.invalidate()
        timer = nil
        panel?.orderOut(nil)
        panel = nil
        permission = nil
    }

    private func setText(for permission: Permission) {
        let what: String
        switch permission {
        case .screenRecording: what = "Screen Recording"
        case .accessibility: what = "Accessibility"
        case .inputMonitoring: what = "Input Monitoring"
        case .microphone: what = "the Microphone"
        }
        let s = NSMutableAttributedString(string: "Drag ", attributes: [.foregroundColor: NSColor.white])
        s.append(NSAttributedString(string: "Qwen Skydive", attributes: [
            .font: NSFont.systemFont(ofSize: 14, weight: .semibold), .foregroundColor: NSColor.white]))
        s.append(NSAttributedString(string: " up into the list to allow \(what). Then switch it on.",
                                    attributes: [.foregroundColor: NSColor.white.withAlphaComponent(0.8)]))
        label?.attributedStringValue = s
    }

    private func tick() {
        guard let permission, !finished else { return }
        if permission.granted {
            finished = true
            label?.attributedStringValue = NSAttributedString(
                string: "✓  \(permission.title) is on.",
                attributes: [.font: NSFont.systemFont(ofSize: 15, weight: .semibold),
                             .foregroundColor: NSColor.systemGreen])
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.4) { [weak self] in self?.hide() }
            return
        }
        // Gone for ~2 s means the user closed System Settings.
        if settingsFrame() == nil {
            missingTicks += 1
            if missingTicks > 5 { hide() }
            return
        }
        missingTicks = 0
        reposition()
    }

    /// System Settings' main window in AppKit screen coordinates.
    private func settingsFrame() -> NSRect? {
        guard let list = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[String: Any]],
              let primary = NSScreen.screens.first else { return nil }
        var best: NSRect?
        for w in list where (w[kCGWindowOwnerName as String] as? String) == "System Settings"
            && (w[kCGWindowLayer as String] as? Int) == 0 {
            guard let b = w[kCGWindowBounds as String] as? [String: CGFloat],
                  let x = b["X"], let y = b["Y"], let width = b["Width"], let height = b["Height"],
                  width > 300, height > 300 else { continue }
            let rect = NSRect(x: x, y: primary.frame.height - y - height, width: width, height: height)
            if best == nil || rect.width * rect.height > best!.width * best!.height { best = rect }
        }
        return best
    }

    private func reposition() {
        guard let panel else { return }
        let screen = NSScreen.screens.first(where: { $0.frame.contains(NSPoint(x: panel.frame.midX, y: panel.frame.midY)) })
            ?? NSScreen.screens.first
        let visible = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        var origin: NSPoint
        if let s = settingsFrame() {
            origin = NSPoint(x: s.midX - Self.size.width / 2, y: s.minY - Self.size.height - 10)
            // No room under the window: tuck it inside, along the bottom.
            if origin.y < visible.minY { origin.y = s.minY + 16 }
        } else {
            origin = NSPoint(x: visible.midX - Self.size.width / 2, y: visible.minY + 40)
        }
        origin.x = min(max(origin.x, visible.minX + 8), visible.maxX - Self.size.width - 8)
        panel.setFrameOrigin(origin)
    }
}
