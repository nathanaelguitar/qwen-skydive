import AppKit
import Foundation

/// The text box; reports when it gets the keys so the pill can show it is ready for typing.
@MainActor
final class PanelField: NSTextField {
    var onFocusChange: (Bool) -> Void = { _ in }
    override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        if ok { onFocusChange(true) }
        return ok
    }
}

/// The visual part of the panel, separate from the window so it can be
/// rendered offscreen for a visual check. 312x68: a 280x36 pill plus room for
/// the glow.
@MainActor
final class PanelView: NSView {
    static let size = NSSize(width: 312, height: 68)
    static let pillHeight: CGFloat = 36

    let field = PanelField()
    let micButton = NSButton()
    let stopButton = NSButton()
    let pauseButton = NSButton()
    let closeButton = NSButton()
    private let pill = NSView()
    private let dot = NSView()
    private var accent = NSColor.systemBlue
    /// The "working" colour: a clear blue, brighter than the system cyan it replaced.
    static let activeBlue = NSColor(calibratedRed: 0.26, green: 0.55, blue: 1.0, alpha: 1)
    private var accented = false
    private var focused = false

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.masksToBounds = false

        pill.frame = NSRect(x: 16, y: 16, width: 280, height: Self.pillHeight)
        pill.wantsLayer = true
        if let layer = pill.layer {
            layer.backgroundColor = NSColor(white: 0.09, alpha: 0.94).cgColor
            layer.cornerRadius = Self.pillHeight / 2
            layer.borderWidth = 1
            layer.borderColor = NSColor.white.withAlphaComponent(0.14).cgColor
            layer.shadowColor = NSColor.black.cgColor
            layer.shadowOpacity = 0.4
            layer.shadowRadius = 14
            layer.shadowOffset = CGSize(width: 0, height: -4)
        }
        addSubview(pill)

        dot.frame = NSRect(x: 14, y: 14, width: 8, height: 8)
        dot.wantsLayer = true
        dot.layer?.cornerRadius = 4
        pill.addSubview(dot)

        field.frame = NSRect(x: 30, y: 7, width: 100, height: 22)
        field.isBordered = false
        field.drawsBackground = false
        field.focusRingType = .none
        field.font = .systemFont(ofSize: 13, weight: .regular)
        field.textColor = .white
        field.lineBreakMode = .byTruncatingTail
        field.cell?.usesSingleLineMode = true
        pill.addSubview(field)

        configure(micButton, symbol: "mic.fill", tint: NSColor.white.withAlphaComponent(0.8), x: 224)
        configure(closeButton, symbol: "xmark", tint: NSColor.white.withAlphaComponent(0.55), x: 254, size: 20)
        configure(stopButton, symbol: "stop.fill", tint: .black, x: 252)
        stopButton.wantsLayer = true
        stopButton.layer?.backgroundColor = NSColor.white.cgColor
        stopButton.layer?.cornerRadius = 12
        stopButton.isHidden = true
        configure(pauseButton, symbol: "pause.fill", tint: .black, x: 196)
        pauseButton.wantsLayer = true
        pauseButton.layer?.backgroundColor = NSColor.white.cgColor
        pauseButton.layer?.cornerRadius = 12
        pauseButton.isHidden = true

        previewTag.frame = NSRect(x: 134, y: 10, width: 56, height: 16)
        previewTag.isEditable = false
        previewTag.isBordered = false
        previewTag.drawsBackground = false
        previewTag.alignment = .center
        previewTag.font = .systemFont(ofSize: 9, weight: .semibold)
        previewTag.textColor = NSColor.white.withAlphaComponent(0.55)
        previewTag.stringValue = "PREVIEW"
        previewTag.wantsLayer = true
        previewTag.layer?.cornerRadius = 8
        previewTag.layer?.borderWidth = 1
        previewTag.layer?.borderColor = NSColor.white.withAlphaComponent(0.2).cgColor
        pill.addSubview(previewTag)

        setPlaceholder("Talk or type")
        setIdle()
    }

    private let previewTag = NSTextField(labelWithString: "")

    func setLive(_ live: Bool) {
        previewTag.isHidden = live
        // Without the PREVIEW tag the text gets its room.
        field.frame.size.width = live ? 160 : 100
    }
    func setPaused(_ paused: Bool) {
        pauseButton.image = NSImage(systemSymbolName: paused ? "play.fill" : "pause.fill", accessibilityDescription: paused ? "Resume" : "Pause")?
            .withSymbolConfiguration(.init(pointSize: 11, weight: .semibold))
    }

    /// Resting look: a neutral dot and hairline border; a soft blue glow while the box has the keys
    /// (the person pressed the shortcut and can type).
    func setIdle() {
        accented = false
        dot.layer?.backgroundColor = NSColor.white.withAlphaComponent(0.38).cgColor
        dot.layer?.shadowOpacity = 0
        dot.layer?.removeAllAnimations()
        pill.layer?.removeAnimation(forKey: "glow")
        applyRestOrFocus()
    }

    /// Soft glow while the text box is ready for typing and nothing is running.
    func setFocused(_ on: Bool) {
        focused = on
        if !accented { applyRestOrFocus() }
    }

    private func applyRestOrFocus() {
        if focused {
            let blue = Self.activeBlue
            pill.layer?.borderColor = blue.withAlphaComponent(0.8).cgColor
            pill.layer?.shadowColor = blue.cgColor
            pill.layer?.shadowOpacity = 0.55
            pill.layer?.shadowRadius = 12
            pill.layer?.shadowOffset = .zero
        } else {
            pill.layer?.borderColor = NSColor.white.withAlphaComponent(0.14).cgColor
            pill.layer?.shadowColor = NSColor.black.cgColor
            pill.layer?.shadowOpacity = 0.4
            pill.layer?.shadowRadius = 14
            pill.layer?.shadowOffset = CGSize(width: 0, height: -4)
        }
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    private func configure(_ button: NSButton, symbol: String, tint: NSColor, x: CGFloat, size: CGFloat = 24) {
        button.frame = NSRect(x: x, y: (Self.pillHeight - size) / 2, width: size, height: size)
        button.isBordered = false
        button.bezelStyle = .regularSquare
        button.imagePosition = .imageOnly
        button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: symbol)?
            .withSymbolConfiguration(.init(pointSize: 11, weight: .semibold))
        button.contentTintColor = tint
        pill.addSubview(button)
    }

    func setPlaceholder(_ text: String) {
        field.placeholderAttributedString = NSAttributedString(
            string: text,
            attributes: [.foregroundColor: NSColor.white.withAlphaComponent(0.5),
                         .font: NSFont.systemFont(ofSize: 13, weight: .regular)])
    }

    func setAccent(_ color: NSColor) {
        accent = color
        dot.layer?.backgroundColor = color.cgColor
        dot.layer?.shadowColor = color.cgColor
        dot.layer?.shadowOpacity = 0.9
        dot.layer?.shadowRadius = 5
        dot.layer?.shadowOffset = .zero
        accented = true
        let working = color == Self.activeBlue
        pill.layer?.borderColor = color.withAlphaComponent(working ? 1.0 : 0.85).cgColor
        pill.layer?.shadowColor = color.cgColor
        pill.layer?.shadowOpacity = working ? 0.95 : 0.5
        pill.layer?.shadowRadius = working ? 16 : 12
        pill.layer?.shadowOffset = .zero
        pill.layer?.removeAnimation(forKey: "glow")
        if working {
            // A slow breathing glow around the rounded edge while the agent works.
            let breathe = CABasicAnimation(keyPath: "shadowRadius")
            breathe.fromValue = 9
            breathe.toValue = 20
            breathe.duration = 1.1
            breathe.autoreverses = true
            breathe.repeatCount = .infinity
            breathe.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            pill.layer?.add(breathe, forKey: "glow")
        }
        dot.layer?.removeAllAnimations()
        let pulse = CABasicAnimation(keyPath: "opacity")
        pulse.fromValue = 1
        pulse.toValue = 0.35
        pulse.duration = 0.9
        pulse.autoreverses = true
        pulse.repeatCount = .infinity
        if working { dot.layer?.add(pulse, forKey: "pulse") }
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
    private var live: Bool

    /// Screen y of the pill's bottom edge, for placing the speech bubble.
    var pillBottomY: CGFloat {
        panel.frame.minY + 16
    }

    /// After a display change: back where the person left the pill if that spot is still on a screen,
    /// otherwise the top centre of the main display. Not saved as a new choice.
    func repositionOnPrimary() {
        movingProgrammatically = true
        defer { movingProgrammatically = false }
        if !restoreSavedPosition() {
            let area = (NSScreen.screens.first ?? NSScreen.main)?.visibleFrame
                ?? NSRect(x: 0, y: 0, width: 1440, height: 860)
            panel.setFrameOrigin(NSPoint(x: area.midX - PanelView.size.width / 2,
                                         y: area.maxY - PanelView.size.height + 4))
        }
        syncTargetDisplay()
    }

    /// The pill itself, in screen coordinates (the panel is a little larger than the pill).
    var pillFrame: NSRect {
        NSRect(x: panel.frame.minX + 16, y: panel.frame.minY + 16, width: 280, height: 36)
    }

    /// The agent watches the display the pill is on. Not changed while a task runs.
    private func syncTargetDisplay() {
        guard !isRunning else { return }
        let c = NSPoint(x: panel.frame.midX, y: panel.frame.midY)
        if let screen = TargetDisplay.screen(containing: c) { TargetDisplay.set(TargetDisplay.displayID(of: screen)) }
    }

    /// Usable area (no menu bar or Dock) of the screen the pill is on.
    var pillArea: NSRect {
        let c = NSPoint(x: panel.frame.midX, y: panel.frame.midY)
        return (TargetDisplay.screen(containing: c) ?? NSScreen.screens.first ?? NSScreen.main)?.visibleFrame
            ?? NSRect(x: 0, y: 0, width: 1440, height: 860)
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
        // Stay up when another app is activated: hiding without hide() would
        // skip the mic shutdown and leave listening with no indicator.
        panel.hidesOnDeactivate = false
        panel.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary]
        // Drag the pill anywhere by its background; text field and buttons keep their own clicks.
        panel.isMovableByWindowBackground = true
        panel.contentView = view
        self.panel = panel
        super.init()
        view.field.delegate = self
        view.field.onFocusChange = { [weak self] on in
            guard let self else { return }
            // The field editor is installed just after becomeFirstResponder returns.
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.view.setFocused(on && self.panel.isKeyWindow && self.view.field.currentEditor() != nil)
            }
        }
        view.micButton.target = self
        view.micButton.action = #selector(micTapped)
        view.stopButton.target = self
        view.stopButton.action = #selector(stopTapped)
        view.pauseButton.target = self
        view.pauseButton.action = #selector(pauseTapped)
        view.closeButton.target = self
        view.closeButton.action = #selector(closeTapped)
        setRunning(false)
        restoreSavedPosition()
        let center = NotificationCenter.default
        center.addObserver(forName: NSWindow.didMoveNotification, object: panel, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.panelMoved() }
        }
        center.addObserver(forName: NSWindow.didBecomeKeyNotification, object: panel, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                // Glow only when typing would land: the field has the keys, not just the panel.
                DispatchQueue.main.async { [weak self] in
                    guard let self else { return }
                    self.view.setFocused(self.panel.isKeyWindow && self.view.field.currentEditor() != nil)
                }
            }
        }
        center.addObserver(forName: NSWindow.didResignKeyNotification, object: panel, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.view.setFocused(false) }
        }
    }

    // MARK: Dragging

    /// Called after the person (or a display change) moved the pill, so the speech bubble can follow.
    var onMoved: () -> Void = {}
    private static let originKey = "panelOrigin"

    var pillCenterX: CGFloat { panel.frame.midX }

    /// True while the app itself moves the pill (display change, restore, clamp): not a choice to save.
    private var movingProgrammatically = false

    private var settleWork: DispatchWorkItem?

    private func panelMoved() {
        guard !movingProgrammatically else { return }
        // The pill can go anywhere on any screen, even straddling two while it is dragged. The agent
        // follows the screen the pill's centre is on; a moment after the drag stops, the pill is
        // settled fully inside that screen.
        syncTargetDisplay()
        UserDefaults.standard.set([Double(panel.frame.origin.x), Double(panel.frame.origin.y)], forKey: Self.originKey)
        onMoved()
        settleWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated { self?.settleInsideScreen() }
        }
        settleWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35, execute: work)
    }

    private func settleInsideScreen() {
        let f = panel.frame
        let area = pillArea
        let x = min(max(f.minX, area.minX), area.maxX - f.width)
        let y = min(max(f.minY, area.minY - 16), area.maxY - f.height + 4)
        guard abs(x - f.minX) > 0.5 || abs(y - f.minY) > 0.5 else { return }
        movingProgrammatically = true
        panel.setFrameOrigin(NSPoint(x: x, y: y))
        movingProgrammatically = false
        UserDefaults.standard.set([Double(x), Double(y)], forKey: Self.originKey)
        onMoved()
    }

    /// Puts the pill back where the person last left it, if that spot is still on a screen.
    @discardableResult
    private func restoreSavedPosition() -> Bool {
        guard let saved = UserDefaults.standard.array(forKey: Self.originKey) as? [Double], saved.count == 2,
              saved[0].isFinite, saved[1].isFinite else { return false }
        let frame = NSRect(x: saved[0], y: saved[1], width: PanelView.size.width, height: PanelView.size.height)
        guard NSScreen.screens.contains(where: { $0.visibleFrame.insetBy(dx: 20, dy: 20).intersects(frame) }),
              let screen = TargetDisplay.screen(containing: NSPoint(x: frame.midX, y: frame.midY)) else { return false }
        let area = screen.visibleFrame
        let wasMoving = movingProgrammatically
        movingProgrammatically = true
        panel.setFrameOrigin(NSPoint(x: min(max(frame.minX, area.minX), area.maxX - frame.width),
                                     y: min(max(frame.minY, area.minY - 16), area.maxY - frame.height + 4)))
        movingProgrammatically = wasMoving
        syncTargetDisplay()
        return true
    }

    var isVisible: Bool { panel.isVisible }

    /// Called when the pill appears or goes away, so the reply beside it does too.
    var onVisibilityChange: (Bool) -> Void = { _ in }

    func show() {
        panel.orderFrontRegardless()
        onVisibilityChange(true)
        // During a live run the agent types: the panel must not take the keys.
        if isRunning && live { return }
        panel.makeKey()
        panel.makeFirstResponder(view.field)
    }

    /// Shown without taking the keys: used at launch (including open-at-login),
    /// so stray typing in another app can never become a task.
    func showQuietly() {
        panel.orderFrontRegardless()
        onVisibilityChange(true)
    }

    /// Called whenever the panel is dismissed: a goal still waiting on a server check is dropped.
    var onDismiss: () -> Void = {}
    func hide() {
        panel.orderOut(nil)
        onVisibilityChange(false)
        onDismiss()
        // A hidden panel must not keep listening.
        if micOn { setMic(false); onMic(false) }
    }

    /// Stops being the key window while staying on screen, so keystrokes the
    /// agent types go to the app it is driving and not into this field.
    var isMicOn: Bool { micOn }

    /// Forgets text typed under the previous preview/live setting.
    func clearDraft() { view.field.stringValue = "" }
    var draft: String { view.field.stringValue.trimmingCharacters(in: .whitespacesAndNewlines) }
    /// Puts text back in the field (a submit that was held back keeps what was typed).
    func restoreDraft(_ text: String) { view.field.stringValue = text }

    func controlTextDidEndEditing(_ obj: Notification) { view.setFocused(false) }

    func releaseFocus() {
        panel.makeFirstResponder(nil)
        view.setFocused(false)
        panel.orderOut(nil)
        panel.orderFrontRegardless()
    }

    func toggle() {
        // Visible but not focused (after launch or a task): the shortcut should
        // focus it, not hide it.
        if isVisible && panel.isKeyWindow { hide() } else { show() }
    }

    func setRunning(_ running: Bool) {
        isRunning = running
        if !running { syncTargetDisplay() }
        // While the agent can click, the panel must not catch its clicks (it
        // is invisible to the model): let every mouse event through and stop
        // with Esc twice, the shortcut, or the menu bar.
        let passThrough = running && live
        panel.ignoresMouseEvents = passThrough
        view.stopButton.isHidden = !running || passThrough
        view.pauseButton.isHidden = !running || passThrough
        // Nothing else shows during a click-through run, so the status text gets the room.
        view.field.frame.size.width = passThrough ? 190 : (live ? 160 : 100)
        if !running { view.setPaused(false) }
        // The mic button cannot be reached safely either (a click would fall
        // through to the app below), so it is hidden too.
        // Kept visible (red) while listening, so recording is never hidden.
        view.micButton.isHidden = passThrough && !micOn
        // Under click-through it is a recording indicator, not a button.
        view.micButton.isEnabled = !passThrough
        view.closeButton.isHidden = running
        if running { releaseFocus() }
        view.setPlaceholder(passThrough ? (micOn ? "Listening… Esc twice to stop" : "Working… Esc twice to stop")
                                        : (running ? "Type to steer" : "Talk or type"))
        view.setLive(live)
        if running { view.setAccent(PanelView.activeBlue) } else { view.setIdle() }
    }

    func setLive(_ value: Bool) {
        live = value
        view.setLive(value)
    }

    private var revertWork: DispatchWorkItem?

    /// Mirrors the agent's state: dot color and the placeholder line.
    func setStatus(_ status: String) {
        switch status {
        case "acting":
            view.setAccent(PanelView.activeBlue)
            view.setPlaceholder(live ? "Working… Esc twice to stop" : "Working… type to steer")
        case "done": view.setAccent(.systemGreen); view.setPlaceholder("Done")
        case "need_input": view.setAccent(.systemOrange); view.setPlaceholder("Needs your input")
        case "paused": view.setAccent(.systemYellow); view.setPlaceholder("Paused — you have control")
        case "starting": view.setAccent(PanelView.activeBlue); view.setPlaceholder("Connecting…")
        default: break
        }
        // A finished or blocked state fades back to the quiet resting look.
        revertWork?.cancel()
        if !isRunning, status == "done" || status == "need_input" {
            let work = DispatchWorkItem { [weak self] in
                guard let self, !self.isRunning else { return }
                self.view.setPlaceholder("Talk or type")
                self.view.setIdle()
            }
            revertWork = work
            DispatchQueue.main.asyncAfter(deadline: .now() + 6, execute: work)
        }
    }

    func setMic(_ on: Bool) {
        micOn = on
        view.setMicOn(on)
        if isRunning && live { view.micButton.isHidden = !on }
    }

    @objc private func micTapped() {
        micOn.toggle()
        view.setMicOn(micOn)
        onMic(micOn)
    }

    @objc private func stopTapped() { onStop() }
    @objc private func pauseTapped() { onPause() }
    var onPause: () -> Void = {}
    func setPaused(_ paused: Bool) { view.setPaused(paused) }

    @objc private func closeTapped() { hide() }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        if selector == #selector(NSResponder.insertNewline(_:)) {
            // A Return the agent itself typed (it clicked into this field by
            // mistake) must not become steering text.
            if SyntheticEvent.isOurs(NSApp.currentEvent?.cgEvent) {
                view.field.stringValue = ""
                releaseFocus()
                return true
            }
            let text = view.field.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { return true }
            view.field.stringValue = ""
            releaseFocus()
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
