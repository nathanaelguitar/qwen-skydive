import AppKit
import Foundation

/// The visual part of the panel, separate from the window so it can be
/// rendered offscreen for a visual check. 552x88: a 520x56 pill plus room for
/// the glow.
@MainActor
final class PanelView: NSView {
    static let size = NSSize(width: 552, height: 88)
    static let pillHeight: CGFloat = 56

    let field = NSTextField()
    let micButton = NSButton()
    let stopButton = NSButton()
    let closeButton = NSButton()
    private let pill = NSView()
    private let dot = NSView()
    private var accent = NSColor.systemBlue

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.masksToBounds = false

        pill.frame = NSRect(x: 16, y: 16, width: 520, height: Self.pillHeight)
        pill.wantsLayer = true
        if let layer = pill.layer {
            layer.backgroundColor = NSColor(white: 0.09, alpha: 0.94).cgColor
            layer.cornerRadius = Self.pillHeight / 2
            layer.borderWidth = 1.5
            layer.borderColor = NSColor.systemBlue.withAlphaComponent(0.9).cgColor
            layer.shadowColor = NSColor.systemBlue.cgColor
            layer.shadowOpacity = 0.55
            layer.shadowRadius = 12
            layer.shadowOffset = .zero
        }
        addSubview(pill)

        dot.frame = NSRect(x: 24, y: 22, width: 12, height: 12)
        dot.wantsLayer = true
        dot.layer?.cornerRadius = 6
        pill.addSubview(dot)

        field.frame = NSRect(x: 48, y: 15, width: 300, height: 26)
        field.isBordered = false
        field.drawsBackground = false
        field.focusRingType = .none
        field.font = .systemFont(ofSize: 17, weight: .regular)
        field.textColor = .white
        field.lineBreakMode = .byTruncatingTail
        field.cell?.usesSingleLineMode = true
        pill.addSubview(field)

        configure(micButton, symbol: "mic.fill", tint: NSColor.white.withAlphaComponent(0.8), x: 372)
        configure(closeButton, symbol: "xmark", tint: NSColor.white.withAlphaComponent(0.55), x: 480, size: 28)
        configure(stopButton, symbol: "stop.fill", tint: .black, x: 468)
        stopButton.wantsLayer = true
        stopButton.layer?.backgroundColor = NSColor.white.cgColor
        stopButton.layer?.cornerRadius = 16
        stopButton.isHidden = true

        setPlaceholder("Talk or type")
        setAccent(.systemBlue)
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    private func configure(_ button: NSButton, symbol: String, tint: NSColor, x: CGFloat, size: CGFloat = 32) {
        button.frame = NSRect(x: x, y: (Self.pillHeight - size) / 2, width: size, height: size)
        button.isBordered = false
        button.bezelStyle = .regularSquare
        button.imagePosition = .imageOnly
        button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: symbol)?
            .withSymbolConfiguration(.init(pointSize: 14, weight: .semibold))
        button.contentTintColor = tint
        pill.addSubview(button)
    }

    func setPlaceholder(_ text: String) {
        field.placeholderAttributedString = NSAttributedString(
            string: text,
            attributes: [.foregroundColor: NSColor.white.withAlphaComponent(0.5),
                         .font: NSFont.systemFont(ofSize: 17, weight: .regular)])
    }

    func setAccent(_ color: NSColor) {
        accent = color
        dot.layer?.backgroundColor = color.cgColor
        dot.layer?.shadowColor = color.cgColor
        dot.layer?.shadowOpacity = 0.9
        dot.layer?.shadowRadius = 5
        dot.layer?.shadowOffset = .zero
        pill.layer?.borderColor = color.withAlphaComponent(0.9).cgColor
        pill.layer?.shadowColor = color.cgColor
    }

    func setMicOn(_ on: Bool) {
        micButton.contentTintColor = on ? .systemRed : NSColor.white.withAlphaComponent(0.8)
    }
}

private final class KeyPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
}

/// Skydive-style control panel: a small floating pill at the top center with
/// a "Talk or type" box, a mic toggle, a stop button and a close button.
/// Typing while a session runs steers it.
@MainActor
final class ControlPanel: NSObject, NSTextFieldDelegate {
    var onSubmit: (String) -> Void = { _ in }
    var onStop: () -> Void = {}
    var onMic: (Bool) -> Void = { _ in }

    private let panel: NSPanel
    let view: PanelView
    private var micOn = false
    private(set) var isRunning = false
    private let live: Bool

    /// Screen y of the pill's bottom edge, for placing the speech bubble.
    var pillBottomY: CGFloat {
        panel.frame.minY + 16
    }

    init(live: Bool) {
        self.live = live
        view = PanelView(frame: NSRect(origin: .zero, size: PanelView.size))
        let screen = NSScreen.screens.first ?? NSScreen.main
        let area = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 860)
        let origin = NSPoint(x: area.midX - PanelView.size.width / 2,
                             y: area.maxY - PanelView.size.height + 4)
        let panel = KeyPanel(contentRect: NSRect(origin: origin, size: PanelView.size),
                             styleMask: [.borderless, .nonactivatingPanel],
                             backing: .buffered, defer: true)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = false
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary]
        panel.isMovableByWindowBackground = false
        panel.contentView = view
        self.panel = panel
        super.init()
        view.field.delegate = self
        view.micButton.target = self
        view.micButton.action = #selector(micTapped)
        view.stopButton.target = self
        view.stopButton.action = #selector(stopTapped)
        view.closeButton.target = self
        view.closeButton.action = #selector(closeTapped)
        setRunning(false)
    }

    var isVisible: Bool { panel.isVisible }

    func show() {
        panel.orderFrontRegardless()
        panel.makeKey()
        panel.makeFirstResponder(view.field)
    }

    func hide() {
        panel.orderOut(nil)
    }

    func toggle() {
        isVisible ? hide() : show()
    }

    func setRunning(_ running: Bool) {
        isRunning = running
        view.stopButton.isHidden = !running
        view.closeButton.isHidden = running
        view.setPlaceholder(running ? "Type to steer" : (live ? "Talk or type" : "Talk or type  ·  dry run"))
        view.setAccent(running ? .systemCyan : .systemBlue)
    }

    /// Mirrors the agent's state: dot color and the placeholder line.
    func setStatus(_ status: String) {
        switch status {
        case "acting": view.setAccent(.systemCyan); view.setPlaceholder("Working… type to steer")
        case "done": view.setAccent(.systemGreen); view.setPlaceholder("Done")
        case "need_input": view.setAccent(.systemOrange); view.setPlaceholder("Needs your input")
        case "paused": view.setAccent(.systemYellow); view.setPlaceholder("Paused — you have control")
        case "starting": view.setAccent(.systemCyan); view.setPlaceholder("Connecting…")
        default: break
        }
    }

    func setMic(_ on: Bool) {
        micOn = on
        view.setMicOn(on)
    }

    @objc private func micTapped() {
        micOn.toggle()
        view.setMicOn(micOn)
        onMic(micOn)
    }

    @objc private func stopTapped() { onStop() }

    @objc private func closeTapped() { hide() }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        if selector == #selector(NSResponder.insertNewline(_:)) {
            let text = view.field.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { return true }
            view.field.stringValue = ""
            onSubmit(text)
            return true
        }
        if selector == #selector(NSResponder.cancelOperation(_:)) {
            // Single Esc closes an idle panel; double Esc is the kill switch.
            if !isRunning { hide() }
            return true
        }
        return false
    }
}
