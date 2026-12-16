import AppKit
import CoreGraphics
import Foundation

/// Maps Qwen4's normalized `point_2d` (0..1000 on both axes) onto the main
/// display and injects mouse/keyboard events through CGEvent. Defaults to
/// dry-run: coordinates and actions are logged and drawn, never fired,
/// unless the run was started with `--live`.
public final class ActionExecutor: @unchecked Sendable {
    private let config: Config
    private let lock = NSLock()
    private var pendingCount = 0
    private var cancelled = false

    public struct ExecutionError: Error, CustomStringConvertible {
        public let description: String
        public init(_ description: String) { self.description = description }
    }

    public init(config: Config) {
        self.config = config
    }

    // MARK: Kill-switch support

    /// Cancels queued work; safe to call from any thread (the interrupt tap).
    public func flushAndCancel() {
        lock.lock()
        cancelled = true
        pendingCount = 0
        lock.unlock()
    }

    /// Re-arms the executor after a cancel (used when a run restarts).
    public func rearm() {
        lock.lock()
        cancelled = false
        lock.unlock()
    }

    // MARK: Execution

    /// Runs one batch of actions in order. Returns after the last action
    /// finishes or as soon as a cancel arrives.
    public func execute(_ actions: [AgentAction]) async {
        for action in actions {
            if isCancelled { return }
            await run(action)
        }
    }

    private var isCancelled: Bool {
        lock.lock(); defer { lock.unlock() }
        return cancelled
    }

    private func run(_ action: AgentAction) async {
        incrementPending()
        defer { decrementPending() }

        switch action.kind {
        case .click:
            if let point = mappedPoint(action.point2D) { fireClick(button: .left, at: point, count: 1) }
        case .doubleClick:
            if let point = mappedPoint(action.point2D) { fireClick(button: .left, at: point, count: 2) }
        case .rightClick:
            if let point = mappedPoint(action.point2D) { fireClick(button: .right, at: point, count: 1) }
        case .type:
            if let text = action.text, !text.isEmpty { typeText(text) }
        case .keyPress:
            if let key = action.key, let keycode = Self.keycode(for: key) { fireKey(keycode: keycode) }
        case .scroll:
            scroll(amount: action.amount ?? 0)
        case .wait:
            let seconds = min(max(action.duration ?? 0.5, 0.05), 10.0)
            try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
        }
    }

    private func incrementPending() {
        lock.lock(); pendingCount += 1; lock.unlock()
    }

    private func decrementPending() {
        lock.lock(); pendingCount -= 1; lock.unlock()
    }

    /// Normalized 0..1000 coordinates -> main-display pixels (top-left origin).
    private func mappedPoint(_ point: [Double]?) -> CGPoint? {
        guard let point, point.count == 2 else { return nil }
        guard let screen = NSScreen.main else { return nil }
        let frame = screen.frame
        let x = frame.minX + (frame.width * CGFloat(min(max(point[0], 0), 1000) / 1000.0))
        let y = frame.minY + (frame.height * (1.0 - CGFloat(min(max(point[1], 0), 1000) / 1000.0)))
        return CGPoint(x: x, y: y)
    }

    private func log(_ action: AgentAction, _ detail: String) {
        let mode = config.live ? "LIVE" : "DRY-RUN"
        print("[action] \(mode) \(action.kind.rawValue)\(detail.isEmpty ? "" : " — \(detail)")")
    }

    private func fireClick(button: CGMouseButton, at point: CGPoint, count: Int) {
        guard config.live else {
            log(AgentAction(kind: count == 2 ? .doubleClick : (button == .right ? .rightClick : .click),
                            point2D: nil), "at (\(Int(point.x)), \(Int(point.y)))")
            return
        }
        let source = CGEventSource(stateID: .combinedSessionState)
        CGWarpMouseCursorPosition(point)
        for _ in 0..<count {
            guard let down = CGEvent(mouseEventSource: source, mouseType: button == .right ? .rightMouseDown : .leftMouseDown,
                                     mouseCursorPosition: point, mouseButton: button),
                  let up = CGEvent(mouseEventSource: source, mouseType: button == .right ? .rightMouseUp : .leftMouseUp,
                                   mouseCursorPosition: point, mouseButton: button) else { continue }
            down.post(tap: .cghidEventTap)
            up.post(tap: .cghidEventTap)
            usleep(60_000)
        }
    }

    private func typeText(_ text: String) {
        guard config.live else { log(AgentAction(kind: .type), "\"\(text.prefix(40))\""); return }
        let source = CGEventSource(stateID: .combinedSessionState)
        let utf16 = Array(text.utf16)
        guard let down = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: true),
              let up = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: false) else { return }
        utf16.withUnsafeBufferPointer { buffer in
            down.keyboardSetUnicodeString(stringLength: buffer.count, unicodeString: buffer.baseAddress)
            up.keyboardSetUnicodeString(stringLength: buffer.count, unicodeString: buffer.baseAddress)
        }
        down.post(tap: .cghidEventTap)
        up.post(tap: .cghidEventTap)
    }

    private func fireKey(keycode: CGKeyCode) {
        guard config.live else {
            log(AgentAction(kind: .keyPress), "keycode \(keycode)")
            return
        }
        let source = CGEventSource(stateID: .combinedSessionState)
        guard let down = CGEvent(keyboardEventSource: source, virtualKey: keycode, keyDown: true),
              let up = CGEvent(keyboardEventSource: source, virtualKey: keycode, keyDown: false) else { return }
        down.post(tap: .cghidEventTap)
        up.post(tap: .cghidEventTap)
    }

    private func scroll(amount: Double) {
        guard config.live else {
            log(AgentAction(kind: .scroll), "amount \(amount)")
            return
        }
        let source = CGEventSource(stateID: .combinedSessionState)
        guard let event = CGEvent(scrollWheelEvent2Source: source, units: .line,
                                  wheelCount: 1, wheel1: Int32(amount), wheel2: 0, wheel3: 0) else { return }
        event.post(tap: .cghidEventTap)
    }

    /// Maps the prompt's key names to virtual keycodes.
    static func keycode(for name: String) -> CGKeyCode? {
        switch name.lowercased() {
        case "return", "enter": return 36
        case "tab": return 48
        case "space": return 49
        case "escape", "esc": return 53
        case "backspace", "delete": return 51
        case "up": return 126
        case "down": return 125
        case "left": return 123
        case "right": return 124
        case "home": return 115
        case "end": return 119
        case "pageup": return 116
        case "pagedown": return 121
        default: return nil
        }
    }
}
