import AppKit

/// The agent's reply, shown next to the pill. It stays until the person closes it (the X), replaces it
/// with the next reply, or starts a new task. While the agent is acting it is click-through and has no
/// X, so it can never block a click the agent makes.
@MainActor
final class ReplyBubble: NSObject {
    private let window: NSPanel
    private let box = NSView()
    private let scroll = NSScrollView()
    private let textView = NSTextView()
    private let closeButton = NSButton()
    private(set) var text = ""
    private var interactive = true
    private var panelVisible = true
    private static let width: CGFloat = 380
    private static let padding: CGFloat = 18

    override init() {
        window = NSPanel(contentRect: NSRect(x: 0, y: 0, width: Self.width, height: 60),
                         styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: true)
        super.init()
        window.isOpaque = false
        window.backgroundColor = .clear
        window.hasShadow = true
        window.level = .statusBar
        window.hidesOnDeactivate = false
        window.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary]
        window.contentView = box
        box.wantsLayer = true
        box.layer?.backgroundColor = NSColor(white: 0.98, alpha: 0.97).cgColor
        box.layer?.cornerRadius = 20
        box.layer?.masksToBounds = true

        textView.isEditable = false
        textView.isSelectable = true
        textView.drawsBackground = false
        textView.textColor = NSColor(white: 0.08, alpha: 1)
        textView.font = .systemFont(ofSize: 15)
        textView.textContainerInset = .zero
        textView.textContainer?.lineFragmentPadding = 0
        textView.isVerticallyResizable = true
        textView.isHorizontallyResizable = false
        textView.textContainer?.widthTracksTextView = true
        scroll.documentView = textView
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.scrollerStyle = .overlay
        box.addSubview(scroll)

        closeButton.isBordered = false
        closeButton.imagePosition = .imageOnly
        closeButton.image = NSImage(systemSymbolName: "xmark.circle.fill", accessibilityDescription: "Dismiss reply")
        closeButton.contentTintColor = NSColor(white: 0.45, alpha: 1)
        closeButton.target = self
        closeButton.action = #selector(closeTapped)
        closeButton.setAccessibilityLabel("Dismiss reply")
        box.addSubview(closeButton)
    }

    var isShowing: Bool { window.isVisible }

    /// Shows `text` beside the pill. `interactive` false while the agent is acting.
    func show(_ text: String, interactive: Bool, pill: NSRect, area: NSRect) {
        let clean = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        self.text = clean
        textView.string = clean
        setInteractive(interactive)
        place(pill: pill, area: area)
        if panelVisible { window.orderFrontRegardless() }
    }

    func setInteractive(_ on: Bool) {
        interactive = on
        window.ignoresMouseEvents = !on
        closeButton.isHidden = !on
    }

    /// Re-lays out after the pill moved or the screen changed.
    func place(pill: NSRect, area: NSRect) {
        guard !text.isEmpty else { return }
        let pad = Self.padding
        let textWidth = Self.width - pad - 40
        let maxHeight = max(80, min(420, area.height * 0.6))
        textView.frame = NSRect(x: 0, y: 0, width: textWidth, height: 10)
        if let container = textView.textContainer, let layout = textView.layoutManager {
            container.containerSize = NSSize(width: textWidth, height: .greatestFiniteMagnitude)
            layout.ensureLayout(for: container)
            let used = layout.usedRect(for: container).height
            textView.frame = NSRect(x: 0, y: 0, width: textWidth, height: ceil(used))
        }
        let height = min(maxHeight, max(44, textView.frame.height + 28))
        var frame = NSRect(x: pill.midX - Self.width / 2, y: pill.minY - 14 - height, width: Self.width, height: height)
        if frame.minY < area.minY + 8 { frame.origin.y = pill.maxY + 14 }   // no room below: above the pill
        frame.origin.x = min(max(frame.minX, area.minX + 8), max(area.minX + 8, area.maxX - frame.width - 8))
        frame.origin.y = min(max(frame.minY, area.minY + 8), max(area.minY + 8, area.maxY - frame.height - 8))
        window.setFrame(frame, display: true)
        box.frame = NSRect(origin: .zero, size: frame.size)
        scroll.frame = NSRect(x: pad, y: 14, width: textWidth, height: frame.height - 28)
        closeButton.frame = NSRect(x: frame.width - 34, y: frame.height - 34, width: 24, height: 24)
    }

    /// The pill was hidden or shown (fn): the reply goes and comes back with it.
    func setPanelVisible(_ visible: Bool, pill: NSRect, area: NSRect) {
        panelVisible = visible
        if visible, !text.isEmpty { place(pill: pill, area: area); window.orderFrontRegardless() }
        else { window.orderOut(nil) }
    }

    func dismiss() {
        text = ""
        textView.string = ""
        window.orderOut(nil)
    }

    @objc private func closeTapped() { dismiss() }
}
