import Carbon.HIToolbox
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
    private var openedApp: String?
    private var caseFixedText: String?

    /// The app the last open_app brought forward (nil if none since the last call). The loop
    /// tells the model, because its window may be on another display that is not captured.
    private func setOpenedApp(_ name: String) {
        lock.lock(); defer { lock.unlock() }
        openedApp = name
    }
    /// The text whose case was restored since the last call (nil if none).
    func takeCaseFixedText() -> String? {
        lock.lock(); defer { lock.unlock() }
        let text = caseFixedText; caseFixedText = nil
        return text
    }
    private func setCaseFixedText(_ text: String) {
        lock.lock(); defer { lock.unlock() }
        caseFixedText = text
    }
    func takeOpenedApp() -> String? {
        lock.lock(); defer { lock.unlock() }
        let name = openedApp; openedApp = nil
        return name
    }

    public struct ExecutionError: Error, CustomStringConvertible {
        public let description: String
        public init(_ description: String) { self.description = description }
    }

    public init(config: Config) {
        self.config = config
    }

    // MARK: Takeover support

    /// Every event this executor creates carries the marker, so the Esc tap,
    /// the shortcut tap, the mouse-takeover monitor and the panel can tell
    /// the agent's own input from the user's.
    private static func makeSource() -> CGEventSource? {
        let source = CGEventSource(stateID: .combinedSessionState)
        source?.userData = SyntheticEvent.marker
        return source
    }

    private var lastPostedAt = Date.distantPast
    private var lastWarpPoint = CGPoint(x: -1, y: -1)

    private func markPosted(warpedTo point: CGPoint? = nil) {
        lock.lock()
        lastPostedAt = Date()
        if let point { lastWarpPoint = point }
        lock.unlock()
    }

    /// True only for the mouse move our own cursor warp caused: shortly after
    /// the warp AND at the warp's destination. Anywhere else it is the user.
    public func isOwnWarpMove(at location: CGPoint?) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard Date().timeIntervalSince(lastPostedAt) < 0.06, let location else { return false }
        return abs(location.x - lastWarpPoint.x) < 3 && abs(location.y - lastWarpPoint.y) < 3
    }

    /// True if this executor fired an event in the last `seconds`, so a mouse
    /// move seen then is ours and not the user taking over.
    public func postedRecently(within seconds: TimeInterval) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return Date().timeIntervalSince(lastPostedAt) < seconds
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
    /// Called before an action the model marked irreversible (live runs only).
    /// Returns false when the user cancelled during the countdown.
    public var confirmHandler: (@Sendable (String) async -> Bool)?

    /// Called with the model's 0..1000 point right as a pointer action (click, double or right
    /// click) is performed, after every guard and confirm countdown has passed. The HUD's agent
    /// cursor follows this, so it never shows a click the guards refused or the person cancelled
    /// (in preview mode it also shows clicks that are only logged).
    public var pointerHandler: (@Sendable ([Double]) -> Void)?

    /// Asked before every live action; false means stop the batch now (the
    /// Esc-twice stop was lost). Set by the agent loop.
    /// Called with (whether the previous action was one of our own inputs, so the
    /// screen is expected to have changed; whether this is the re-check after a confirmation).
    /// The third value is the action's target point (0..1000), when it has one.
    public var mayContinue: (@Sendable (Bool, Bool, [Double]?) async -> Bool)?

    public func execute(_ actions: [AgentAction]) async {
        for (index, action) in actions.enumerated() {
            if isCancelled || Task.isCancelled { return }
            // A wait is passive: a screen change during it is NOT our own doing.
            let followsOwnInput = index > 0 && actions[index - 1].kind != .wait
            if config.live, let mayContinue, !(await mayContinue(followsOwnInput, false, action.point2D)) { return }
            // A Stop or takeover can arrive while that check was suspended.
            if isCancelled || Task.isCancelled { return }
            // A present `confirm` always means "ask first", even when blank. Return in a chat or
            // mail app sends, so it always asks, whatever the model said.
            var confirmReason = action.confirm
            if confirmReason == nil, config.live, action.kind == .keyPress,
               let key = action.key, Self.keyCombo(for: key)?.code == 36,
               let bundle = NSWorkspace.shared.frontmostApplication?.bundleIdentifier,
               ActionLog.messagingBundleIDs.contains(bundle) {
                confirmReason = "Send this message"
            }
            if config.live, let raw = confirmReason, let confirmHandler {
                let reason = raw.trimmingCharacters(in: .whitespacesAndNewlines)
                guard await confirmHandler(reason.isEmpty ? "Do an irreversible step" : reason),
                      !isCancelled, !Task.isCancelled else { return }
                // Three seconds passed: the whole guard applies again before the step fires.
                if let mayContinue, !(await mayContinue(followsOwnInput, true, action.point2D)) { return }
                if isCancelled || Task.isCancelled { return }
            }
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
        ActionLog.record(action, live: config.live,
                         app: NSWorkspace.shared.frontmostApplication?.localizedName ?? "?")

        switch action.kind {
        case .click:
            if let point = mappedPoint(action.point2D) {
                if let p = action.point2D { pointerHandler?(p) }
                await fireClick(button: .left, at: point, count: 1)
            }
        case .doubleClick:
            if let point = mappedPoint(action.point2D) {
                if let p = action.point2D { pointerHandler?(p) }
                await fireClick(button: .left, at: point, count: 2)
            }
        case .rightClick:
            if let point = mappedPoint(action.point2D) {
                if let p = action.point2D { pointerHandler?(p) }
                await fireClick(button: .right, at: point, count: 1)
            }
        case .type:
            if let text = action.text, !text.isEmpty {
                await typeAndKeepCase(text)
            }
        case .keyPress:
            if let key = action.key, let combo = Self.keyCombo(for: key) { fireKey(keycode: combo.code, flags: combo.flags) }
        case .scroll:
            scroll(amount: action.amount ?? 0)
        case .openApp:
            await openApp(named: action.text ?? "")
        case .wait:
            let seconds = min(max(action.duration ?? 0.5, 0.05), 10.0)
            // Sleeps are cancellation-aware: the kill switch must cut a wait
            // short, not let it run out its full duration.
            try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
        }
    }

    /// Launches an app directly (no Spotlight typing): finds "<name>.app" in the usual folders,
    /// or the default browser for "browser", and brings it to the front.
    private func openApp(named raw: String) async {
        let name = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, name.count < 80, !name.contains("/") else { return }
        guard config.live else { log(AgentAction(kind: .openApp), "open_app \(name)"); return }
        let url = Self.appURL(named: name)
        guard let url else { ActionLog.note("OPEN_APP \"\(name)\" not found"); return }
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.activates = true
        let launched: NSRunningApplication? = await withCheckedContinuation { (done: CheckedContinuation<NSRunningApplication?, Never>) in
            NSWorkspace.shared.openApplication(at: url, configuration: configuration) { app, error in
                done.resume(returning: error == nil ? app : nil)
            }
        }
        guard let launched else { ActionLog.note("OPEN_APP \"\(name)\" failed to open"); return }
        setOpenedApp(url.deletingPathExtension().lastPathComponent)
        try? await Task.sleep(nanoseconds: 700_000_000)   // let the window come up
        // A Stop or takeover during the wait must not still move a window.
        guard !isCancelled, !Task.isCancelled else { return }
        Self.bringWindowToMainDisplay(of: launched)
    }

    /// Apps such as Notes autocapitalize the first letter a moment AFTER it is typed. The model
    /// then retypes the text and makes a mess. Watch the focused text field briefly; if what was
    /// just typed now differs from the request only in letter case, put the exact text back.
    /// Safety: only for non-secure fields, only when the field grew by exactly the typed length
    /// (so nothing else was edited), and only the typed range is ever replaced.
    private func typeAndKeepCase(_ text: String) async {
        let watch = config.live && AXIsProcessTrusted() && !IsSecureEventInputEnabled()
            && (text.unicodeScalars.first.map { CharacterSet.lowercaseLetters.contains($0) } ?? false)
            && text.utf16.count <= 2000
        let before = watch ? Self.focusedSnapshot() : nil
        typeText(text)
        guard watch else { return }
        guard let before else { ActionLog.note("CASE_CHECK skipped: \(Self.focusDiagnosis())"); return }
        var last = "no check ran"
        // The app changes the case about a second AFTER typing, so keep watching even while
        // the text still looks right.
        for _ in 0..<6 {
            try? await Task.sleep(nanoseconds: 200_000_000)
            if isCancelled || Task.isCancelled { return }
            let result = Self.repairTypedCase(text, before: before)
            if result == "fixed" { ActionLog.note("CASE_FIX restored the typed text's exact case"); setCaseFixedText(text); return }
            last = result
        }
        if last != "exact" { ActionLog.note("CASE_CHECK gave up: \(last)") }
    }

    private static func focusedField() -> AXUIElement? {
        let system = AXUIElementCreateSystemWide()
        var focused: CFTypeRef?
        guard AXUIElementCopyAttributeValue(system, kAXFocusedUIElementAttribute as CFString, &focused) == .success,
              let focused, CFGetTypeID(focused) == AXUIElementGetTypeID() else { return nil }
        let element = focused as! AXUIElement
        AXUIElementSetMessagingTimeout(element, 1)
        for attribute in [kAXRoleAttribute, kAXSubroleAttribute] {
            var ref: CFTypeRef?
            if AXUIElementCopyAttributeValue(element, attribute as CFString, &ref) == .success,
               (ref as? String) == "AXSecureTextField" { return nil }
        }
        return element
    }

    /// Why the focused field could not be read (for the log): AX error codes and the element's role.
    private static func focusDiagnosis() -> String {
        let system = AXUIElementCreateSystemWide()
        var focused: CFTypeRef?
        let e1 = AXUIElementCopyAttributeValue(system, kAXFocusedUIElementAttribute as CFString, &focused)
        guard e1 == .success, let focused, CFGetTypeID(focused) == AXUIElementGetTypeID() else { return "focused element error \(e1.rawValue)" }
        let element = focused as! AXUIElement
        var role: CFTypeRef?; var sub: CFTypeRef?; var value: CFTypeRef?
        _ = AXUIElementCopyAttributeValue(element, kAXRoleAttribute as CFString, &role)
        _ = AXUIElementCopyAttributeValue(element, kAXSubroleAttribute as CFString, &sub)
        let e2 = AXUIElementCopyAttributeValue(element, kAXValueAttribute as CFString, &value)
        return "role=\(role as? String ?? "?") subrole=\(sub as? String ?? "-") valueError=\(e2.rawValue) valueIsString=\(value is String)"
    }

    /// The field's whole text: AXValue, or (for views such as Notes' body that do not expose it)
    /// the character count plus the string-for-range query. nil when neither works.
    private static func fieldText(_ element: AXUIElement) -> String? {
        var valueRef: CFTypeRef?
        let status = AXUIElementCopyAttributeValue(element, kAXValueAttribute as CFString, &valueRef)
        if status == .success, let value = valueRef as? String { return value }
        var countRef: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, kAXNumberOfCharactersAttribute as CFString, &countRef) == .success,
              let count = (countRef as? NSNumber)?.intValue else { return status == .noValue ? "" : nil }
        if count == 0 { return "" }
        var range = CFRange(location: 0, length: count)
        guard let rangeValue = AXValueCreate(.cfRange, &range) else { return nil }
        var textRef: CFTypeRef?
        guard AXUIElementCopyParameterizedAttributeValue(element, kAXStringForRangeParameterizedAttribute as CFString, rangeValue, &textRef) == .success,
              let text = textRef as? String else { return nil }
        return text
    }

    /// The focused field's text and collapsed caret position (UTF-16) right before typing.
    private static func focusedSnapshot() -> (text: String, caret: Int)? {
        guard let element = focusedField(), let text = fieldText(element) else { return nil }
        var rangeRef: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, kAXSelectedTextRangeAttribute as CFString, &rangeRef) == .success,
              let rangeRef, CFGetTypeID(rangeRef) == AXValueGetTypeID() else { return nil }
        var caret = CFRange()
        guard AXValueGetValue(rangeRef as! AXValue, .cfRange, &caret), caret.length == 0,
              caret.location >= 0, caret.location <= text.utf16.count else { return nil }
        return (text, caret.location)
    }

    /// "fixed", "exact" (already right), or the reason nothing was changed. Repairs only when the
    /// field is exactly the snapshot with the typed text inserted at the snapshot's caret, the
    /// inserted run differing from the request only in letter case: nothing else can be touched,
    /// even if the user moved the caret or edited the field meanwhile.
    private static func repairTypedCase(_ text: String, before: (text: String, caret: Int)) -> String {
        guard let element = focusedField() else { return "no readable focused field" }
        guard let value = fieldText(element) else { return "no value" }
        let old = Array(before.text.utf16)
        let now = Array(value.utf16)
        let len = text.utf16.count
        guard now.count == old.count + len else {
            var pid: pid_t = 0
            AXUIElementGetPid(element, &pid)
            let front = NSWorkspace.shared.frontmostApplication
            let owner = NSRunningApplication(processIdentifier: pid)?.localizedName ?? "pid \(pid)"
            return "field changed by \(now.count - old.count), typed \(len); focused field belongs to \(owner), front app is \(front?.localizedName ?? "?"), same=\(pid == front?.processIdentifier)"
        }
        let c0 = before.caret
        guard Array(now[..<c0]) == Array(old[..<c0]), Array(now[(c0 + len)...]) == Array(old[c0...]) else { return "text outside the typed range changed" }
        let typed = String(decoding: now[c0..<(c0 + len)], as: UTF16.self)
        if typed == text { return "exact" }
        guard typed.lowercased() == text.lowercased() else { return "differs by more than case" }
        // Remember where the caret is now, select exactly the typed run, confirm the selection took,
        // replace it, and put the caret back.
        var currentRef: CFTypeRef?
        var current = CFRange(location: c0 + len, length: 0)
        if AXUIElementCopyAttributeValue(element, kAXSelectedTextRangeAttribute as CFString, &currentRef) == .success,
           let currentRef, CFGetTypeID(currentRef) == AXValueGetTypeID() {
            _ = AXValueGetValue(currentRef as! AXValue, .cfRange, &current)
        }
        var select = CFRange(location: c0, length: len)
        guard let selectValue = AXValueCreate(.cfRange, &select),
              AXUIElementSetAttributeValue(element, kAXSelectedTextRangeAttribute as CFString, selectValue) == .success else { return "field refused the selection" }
        var checkRef: CFTypeRef?
        var check = CFRange()
        guard AXUIElementCopyAttributeValue(element, kAXSelectedTextRangeAttribute as CFString, &checkRef) == .success,
              let checkRef, CFGetTypeID(checkRef) == AXValueGetTypeID(),
              AXValueGetValue(checkRef as! AXValue, .cfRange, &check),
              check.location == c0, check.length == len else { return "selection did not take" }
        var selectedRef: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, kAXSelectedTextAttribute as CFString, &selectedRef) == .success,
              (selectedRef as? String) == typed else { return "selected text is not the typed run" }
        guard AXUIElementSetAttributeValue(element, kAXSelectedTextAttribute as CFString, text as CFString) == .success else { return "field refused the edit" }
        if current.location + current.length <= now.count, let back = AXValueCreate(.cfRange, &current) {
            _ = AXUIElementSetAttributeValue(element, kAXSelectedTextRangeAttribute as CFString, back)
        }
        return "fixed"
    }

    /// The agent only sees one display (the one the pill is on). If the app's front window is somewhere else (a
    /// second monitor), move that one window onto the main display so the model can see it.
    @discardableResult
    static func bringWindowToMainDisplay(of app: NSRunningApplication, why: String = "OPEN_APP") -> Bool {
        guard AXIsProcessTrusted() else { return false }
        let axApp = AXUIElementCreateApplication(app.processIdentifier)
        AXUIElementSetMessagingTimeout(axApp, 1)
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(axApp, kAXFocusedWindowAttribute as CFString, &value) == .success
                || AXUIElementCopyAttributeValue(axApp, kAXMainWindowAttribute as CFString, &value) == .success,
              let window = value, CFGetTypeID(window) == AXUIElementGetTypeID() else { return false }
        let win = window as! AXUIElement
        AXUIElementSetMessagingTimeout(win, 1)   // a timeout set on one element covers only that element
        var posRef: CFTypeRef?
        guard AXUIElementCopyAttributeValue(win, kAXPositionAttribute as CFString, &posRef) == .success,
              let posRef, CFGetTypeID(posRef) == AXValueGetTypeID() else { return false }
        var pos = CGPoint.zero
        guard AXValueGetValue(posRef as! AXValue, .cgPoint, &pos) else { return false }
        var size = CGSize(width: 80, height: 80)
        var sizeRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(win, kAXSizeAttribute as CFString, &sizeRef) == .success,
           let sizeRef, CFGetTypeID(sizeRef) == AXValueGetTypeID() {
            var read = CGSize.zero
            if AXValueGetValue(sizeRef as! AXValue, .cgSize, &read) { size = read }
        }
        let main = CGDisplayBounds(TargetDisplay.id)
        // Judged by the window's centre, so a window mostly on the main display stays put.
        if main.contains(CGPoint(x: pos.x + size.width / 2, y: pos.y + size.height / 2)) { return false }
        var target = CGPoint(x: main.minX + 80, y: main.minY + 80)
        guard let newPos = AXValueCreate(.cgPoint, &target) else { return false }
        if AXUIElementSetAttributeValue(win, kAXPositionAttribute as CFString, newPos) == .success {
            ActionLog.note("\(why) moved \(app.localizedName ?? "the app")'s window to the watched display")
            return true
        }
        return false
    }

    /// Identity of the front app's focused window (process and window hash), to tell whether a batch
    /// switched windows. Blocking AX calls: run it off the main actor.
    struct FrontWindowID: Sendable, Equatable {
        var pid: pid_t
        var hash: UInt
    }

    static func frontWindowID() -> FrontWindowID? {
        guard AXIsProcessTrusted(), let app = NSWorkspace.shared.frontmostApplication,
              app.processIdentifier != ProcessInfo.processInfo.processIdentifier else { return nil }
        let axApp = AXUIElementCreateApplication(app.processIdentifier)
        AXUIElementSetMessagingTimeout(axApp, 1)
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(axApp, kAXFocusedWindowAttribute as CFString, &value) == .success,
              let window = value, CFGetTypeID(window) == AXUIElementGetTypeID() else {
            return FrontWindowID(pid: app.processIdentifier, hash: 0)
        }
        return FrontWindowID(pid: app.processIdentifier, hash: CFHash(window))
    }

    /// After a batch: the agent only sees the main display, so when the batch switched windows (the
    /// app's Window menu, the Dock, cmd+tab) and the one now in front sits on another display, pull
    /// it onto the main display. Does nothing when the front window is the same as before the batch,
    /// so a window the person keeps on another display is left alone. Blocking: run off the main actor.
    @discardableResult
    static func bringFrontWindowToMainDisplay(ifChangedFrom before: FrontWindowID?) -> Bool {
        guard let now = frontWindowID(), now != before,
              let app = NSWorkspace.shared.frontmostApplication, app.processIdentifier == now.pid else { return false }
        return bringWindowToMainDisplay(of: app, why: "WINDOW_SWITCH")
    }

    static func appURL(named name: String) -> URL? {
        let lower = name.lowercased()
        if ["browser", "web browser", "the browser", "internet"].contains(lower),
           let probe = URL(string: "https://example.com"),
           let app = NSWorkspace.shared.urlForApplication(toOpen: probe) { return app }
        let fm = FileManager.default
        let home = fm.homeDirectoryForCurrentUser.path
        let folders = ["/Applications", "/System/Applications", "/System/Applications/Utilities",
                       "/Applications/Utilities", home + "/Applications"]
        let wanted = lower.hasSuffix(".app") ? String(lower.dropLast(4)) : lower
        for folder in folders {
            guard let items = try? fm.contentsOfDirectory(atPath: folder) else { continue }
            if let hit = items.first(where: { $0.lowercased() == wanted + ".app" }) {
                return URL(fileURLWithPath: folder + "/" + hit)
            }
        }
        // A loose match ("chrome" -> Google Chrome) must be unique across ALL folders, and must
        // start the name or one of its words, so "calc" never launches "Syncalc Pro" by accident.
        var hits: [String] = []
        for folder in folders {
            guard let items = try? fm.contentsOfDirectory(atPath: folder) else { continue }
            for item in items where item.hasSuffix(".app") {
                let base = String(item.dropLast(4)).lowercased()
                if base.hasPrefix(wanted) || base.split(separator: " ").contains(where: { $0.hasPrefix(wanted) }) {
                    hits.append(folder + "/" + item)
                }
            }
        }
        if hits.count == 1 { return URL(fileURLWithPath: hits[0]) }
        return nil
    }

    private func incrementPending() {
        lock.lock(); pendingCount += 1; lock.unlock()
    }

    private func decrementPending() {
        lock.lock(); pendingCount -= 1; lock.unlock()
    }

    /// Normalized 0..1000 coordinates (0,0 top-left) -> CoreGraphics global
    /// points, which is the space `CGEvent` and `CGWarpMouseCursorPosition`
    /// use: origin at the main display's top-left with y increasing downward.
    ///
    /// `CGDisplayBounds` is already in that space, so no flip is needed and
    /// this stays correct on any display geometry. Using `NSScreen` here was
    /// wrong twice over: its y origin is bottom-left, and `NSScreen.main`
    /// means "screen with the key window", which is not necessarily the
    /// display being captured.
    private func mappedPoint(_ point: [Double]?) -> CGPoint? {
        guard let point, point.count == 2 else { return nil }
        let bounds = CGDisplayBounds(TargetDisplay.id)
        guard bounds.width > 0, bounds.height > 0 else { return nil }
        let normalizedX = CGFloat(min(max(point[0], 0), 1000) / 1000.0)
        let normalizedY = CGFloat(min(max(point[1], 0), 1000) / 1000.0)
        // 1000 maps to the far edge, which is one pixel past the display.
        // Clamp to the last addressable point so edge targets stay valid.
        let x = min(bounds.maxX - 1, bounds.minX + (bounds.width * normalizedX))
        let y = min(bounds.maxY - 1, bounds.minY + (bounds.height * normalizedY))
        return CGPoint(x: x, y: y)
    }

    private func log(_ action: AgentAction, _ detail: String) {
        let mode = config.live ? "LIVE" : "DRY-RUN"
        print("[action] \(mode) \(action.kind.rawValue)\(detail.isEmpty ? "" : " — \(detail)")")
    }

    private func fireClick(button: CGMouseButton, at point: CGPoint, count: Int) async {
        guard config.live else {
            log(AgentAction(kind: count == 2 ? .doubleClick : (button == .right ? .rightClick : .click),
                            point2D: nil), "at (\(Int(point.x)), \(Int(point.y)))")
            return
        }
        let source = Self.makeSource()
        CGWarpMouseCursorPosition(point); markPosted(warpedTo: point)
        for clickIndex in 0..<count {
            // A kill switch during a double click must not send the second
            // click.
            if Task.isCancelled || isCancelled { return }
            guard let down = CGEvent(mouseEventSource: source, mouseType: button == .right ? .rightMouseDown : .leftMouseDown,
                                     mouseCursorPosition: point, mouseButton: button),
                  let up = CGEvent(mouseEventSource: source, mouseType: button == .right ? .rightMouseUp : .leftMouseUp,
                                   mouseCursorPosition: point, mouseButton: button) else { continue }
            // Apps distinguish a double click from two single clicks by the
            // click-state field, so set it explicitly.
            let clickState = Int64(clickIndex + 1)
            down.setIntegerValueField(.mouseEventClickState, value: clickState)
            up.setIntegerValueField(.mouseEventClickState, value: clickState)
            down.post(tap: .cghidEventTap)
            try? await Task.sleep(nanoseconds: 20_000_000)
            up.post(tap: .cghidEventTap)
            try? await Task.sleep(nanoseconds: 40_000_000)
        }
    }

    private func typeText(_ text: String) {
        guard config.live else { log(AgentAction(kind: .type), "\"\(text.prefix(40))\""); return }
        let source = Self.makeSource()
        // Short text goes out one character (grapheme cluster) per event, which apps take far more
        // reliably than 20 units at once; an emoji or a letter with combining marks stays in one
        // event. Long text goes in chunks of whole characters up to 20 UTF-16 units (one keyboard
        // event carries at most about 20) so it does not take many seconds.
        let maxUnits = text.utf16.count > 400 ? 20 : 1
        var chunks: [[UInt16]] = []
        var current: [UInt16] = []
        for character in text {
            let units = Array(String(character).utf16)
            if !current.isEmpty, current.count + units.count > maxUnits {
                chunks.append(current); current = []
            }
            if units.count > 20 {   // one oversized cluster: split it, nothing else to do
                for start in stride(from: 0, to: units.count, by: 20) { chunks.append(Array(units[start..<min(start + 20, units.count)])) }
            } else {
                current += units
            }
        }
        if !current.isEmpty { chunks.append(current) }
        for chunk in chunks {
            // A takeover or Stop mid-text must stop the typing, not just the next action.
            if isCancelled || Task.isCancelled { return }
            guard let down = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: true),
                  let up = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: false) else { return }
            chunk.withUnsafeBufferPointer { buffer in
                down.keyboardSetUnicodeString(stringLength: buffer.count, unicodeString: buffer.baseAddress)
                up.keyboardSetUnicodeString(stringLength: buffer.count, unicodeString: buffer.baseAddress)
            }
            down.post(tap: .cghidEventTap)
            up.post(tap: .cghidEventTap)
            usleep(4_000)   // let the receiving app take each piece
        }
    }

    private func fireKey(keycode: CGKeyCode, flags: CGEventFlags = []) {
        guard config.live else {
            log(AgentAction(kind: .keyPress), "keycode \(keycode) flags \(flags.rawValue)")
            return
        }
        let source = Self.makeSource()
        guard let down = CGEvent(keyboardEventSource: source, virtualKey: keycode, keyDown: true),
              let up = CGEvent(keyboardEventSource: source, virtualKey: keycode, keyDown: false) else { return }
        down.flags = flags
        up.flags = flags
        down.post(tap: .cghidEventTap)
        up.post(tap: .cghidEventTap)
    }

    private func scroll(amount: Double) {
        guard config.live else {
            log(AgentAction(kind: .scroll), "amount \(amount)")
            return
        }
        let source = Self.makeSource()
        // The prompt tells the model that positive scrolls down, but a
        // positive CGEvent wheel1 scrolls up, so the sign is inverted here.
        // Clamp before narrowing: Int32(_:) traps on out-of-range input.
        let lines = Int32(min(max(-amount, -1_000), 1_000))
        guard let event = CGEvent(scrollWheelEvent2Source: source, units: .line,
                                  wheelCount: 1, wheel1: lines, wheel2: 0, wheel3: 0) else { return }
        event.post(tap: .cghidEventTap)
    }

    /// A key name, optionally with modifiers: "return", "cmd+space", "cmd+shift+n", "ctrl+tab".
    static func keyCombo(for name: String) -> (code: CGKeyCode, flags: CGEventFlags)? {
        let parts = name.lowercased().split(separator: "+", omittingEmptySubsequences: false)
            .map { $0.trimmingCharacters(in: .whitespaces) }
        guard let last = parts.last, !last.isEmpty, let code = keycode(for: last) else { return nil }
        var flags: CGEventFlags = []
        for modifier in parts.dropLast() {
            switch modifier {
            case "cmd", "command", "⌘": flags.insert(.maskCommand)
            case "shift": flags.insert(.maskShift)
            case "option", "opt", "alt": flags.insert(.maskAlternate)
            case "ctrl", "control": flags.insert(.maskControl)
            default: return nil
            }
        }
        return (code, flags)
    }

    /// Maps the prompt's key names to virtual keycodes.
    static func keycode(for name: String) -> CGKeyCode? {
        let letters: [Character: CGKeyCode] = [
            "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11,
            "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "o": 31, "u": 32, "i": 34, "p": 35,
            "l": 37, "j": 38, "k": 40, "n": 45, "m": 46]
        if name.count == 1, let ch = name.lowercased().first, let code = letters[ch] { return code }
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

/// Marks input the agent posted itself.
enum SyntheticEvent {
    static let marker: Int64 = 0x5153_4B59   // "QSKY"
    static func isOurs(_ event: CGEvent?) -> Bool {
        guard let event else { return false }
        return event.getIntegerValueField(.eventSourceUserData) == marker
            || event.getIntegerValueField(.eventSourceUnixProcessID) == Int64(ProcessInfo.processInfo.processIdentifier)
    }
}
