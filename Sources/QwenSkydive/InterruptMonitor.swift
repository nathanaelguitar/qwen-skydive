import AppKit
import CoreGraphics
import Foundation

/// Watches for the kill switch: two Esc presses within 400 ms anywhere on
/// the system. On a double-Esc it calls `onInterrupt` once (main thread),
/// which cancels in-flight work and flushes queued actions.
///
/// The global tap needs Accessibility permission. Without it the monitor
/// degrades gracefully: it reports that the kill switch is inactive and
/// the run continues (Esc still reaches the focused app normally).
@MainActor
public final class InterruptMonitor {
    // Touched from the main run loop and from deinit (nonisolated), so the
    // isolation checker is told these are main-thread-only by construction.
    nonisolated(unsafe) private var eventTap: CFMachPort?
    /// True only while the tap exists and the system has it switched on.
    public var isTapEnabled: Bool { eventTap.map { CGEvent.tapIsEnabled(tap: $0) } ?? false }
    nonisolated(unsafe) private var runLoopSource: CFRunLoopSource?
    nonisolated(unsafe) private var lastEscDate = Date.distantPast
    private var onInterrupt: () -> Void = {}
    nonisolated(unsafe) public private(set) var isActive = false

    public init() {}

    /// Installs the interrupt callback after construction, so owners can
    /// wire it without capturing `self` mid-initialization.
    public func setInterruptHandler(_ handler: @escaping () -> Void) {
        onInterrupt = handler
    }

    deinit {
        if let eventTap { CGEvent.tapEnable(tap: eventTap, enable: false) }
    }

    /// Installs the global tap. Returns false when Accessibility permission
    /// is missing or the tap could not be created.
    @discardableResult
    public func start() -> Bool {
        guard eventTap == nil else { return isActive }
        // `CGEvent.tapCreate` blocks until the Input Monitoring prompt is
        // answered, which hangs startup with no output when nobody is at the
        // screen. Ask the cheap preflight question first and report instead.
        guard CGPreflightListenEventAccess() else {
            FileHandle.standardError.write(Data(
                """
                skydive: kill switch unavailable — Input Monitoring permission is not granted.
                Enable it in System Settings -> Privacy & Security -> Input Monitoring \
                (or Accessibility for this binary), then restart.\n
                """.utf8))
            return false
        }
        let mask = (1 << CGEventType.keyDown.rawValue)
        let callback: CGEventTapCallBack = { _, type, event, userInfo in
            guard userInfo != nil else { return Unmanaged.passUnretained(event) }
            let monitor = Unmanaged<InterruptMonitor>.fromOpaque(userInfo!).takeUnretainedValue()
            if type == .keyDown {
                // kCGKeyboardEventKeycode (raw 9); the enum's Swift members
                // are not exposed in this SDK, so the raw value is used.
                // Esc presses the agent itself posted are not the user.
                if SyntheticEvent.isOurs(event) {
                    return Unmanaged.passUnretained(event)
                }
                let keycode = event.getIntegerValueField(CGEventField(rawValue: 9)!)
                if keycode == 53 {   // Esc
                    Task { @MainActor in monitor.handleEsc() }
                }
            }
            if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
                Task { @MainActor in monitor.reenableTap() }
            }
            return Unmanaged.passUnretained(event)
        }
        guard let tap = CGEvent.tapCreate(
            tap: .cgSessionEventTap,
            place: .headInsertEventTap,
            options: .listenOnly,
            eventsOfInterest: CGEventMask(mask),
            callback: callback,
            userInfo: Unmanaged.passUnretained(self).toOpaque()
        ) else {
            FileHandle.standardError.write(Data(
                """
                skydive: could not install the global Esc tap — grant Accessibility \
                permission (System Settings -> Privacy & Security -> Accessibility) \
                and restart for the kill switch. Continuing without it.\n
                """.utf8))
            return false
        }
        eventTap = tap
        let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0)
        runLoopSource = source
        CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
        CGEvent.tapEnable(tap: tap, enable: true)
        isActive = true
        return true
    }

    public func stop() {
        guard let eventTap else { return }
        CGEvent.tapEnable(tap: eventTap, enable: false)
        if let runLoopSource {
            CFRunLoopRemoveSource(CFRunLoopGetMain(), runLoopSource, .commonModes)
        }
        self.eventTap = nil
        self.runLoopSource = nil
        isActive = false
    }

    private func reenableTap() {
        guard let eventTap else { return }
        CGEvent.tapEnable(tap: eventTap, enable: true)
    }

    /// Double-Esc detection: a second Esc within 400 ms of the first fires
    /// the interrupt exactly once. Only called for Esc keydowns.
    private func handleEsc() {
        let now = Date()
        if now.timeIntervalSince(lastEscDate) <= 0.4 {
            lastEscDate = .distantPast
            onInterrupt()
        } else {
            lastEscDate = now
        }
    }
}
