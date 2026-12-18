import AppKit
import CoreGraphics
import Foundation

/// Decides whether a press of the fn (🌐) key counts as a tap: pressed and
/// released alone, quickly, with no other key or modifier in between.
struct FnTapDetector {
    private var downAt: TimeInterval?
    private var dirty = false
    static let maxTapDuration: TimeInterval = 0.5

    /// Feed every flagsChanged event. Returns true when a tap just completed.
    mutating func flagsChanged(fnDown: Bool, otherModifiers: Bool, at time: TimeInterval) -> Bool {
        if fnDown {
            if downAt == nil { downAt = time; dirty = false }
            if otherModifiers { dirty = true }
            return false
        }
        guard let start = downAt else { return false }
        downAt = nil
        return !dirty && time - start < Self.maxTapDuration
    }

    /// Any ordinary key pressed while fn is held means a combo, not a tap.
    mutating func keyPressed() {
        if downAt != nil { dirty = true }
    }
}

/// Global shortcut that summons the panel. Uses an active event tap so
/// ⌘Space / ⌃Space can be swallowed instead of also reaching another app;
/// falls back to a listen-only tap (works for fn) when Accessibility is missing.
@MainActor
final class HotkeyMonitor {
    var choice: HotkeyChoice = .fn
    var onTrigger: () -> Void = {}

    nonisolated(unsafe) private var tap: CFMachPort?
    nonisolated(unsafe) private var source: CFRunLoopSource?
    private var fn = FnTapDetector()
    private(set) var isActive = false
    private var installedActive = false

    /// Installs the tap if permissions allow; safe to call repeatedly.
    @discardableResult
    func start() -> Bool {
        if let tap, !CGEvent.tapIsEnabled(tap: tap), CGPreflightListenEventAccess() {
            stop()   // macOS disabled or invalidated it (permission revoked and restored): rebuild
        }
        if tap != nil {
            // A listen-only tap cannot swallow ⌘Space / ⌃Space: rebuild it as
            // soon as Accessibility arrives.
            guard !installedActive, AXIsProcessTrusted() else { return isActive }
            stop()
        }
        guard CGPreflightListenEventAccess() else { return false }
        let mask = (1 << CGEventType.keyDown.rawValue) | (1 << CGEventType.flagsChanged.rawValue)
        let callback: CGEventTapCallBack = { _, type, event, info in
            guard let info else { return Unmanaged.passUnretained(event) }
            let monitor = Unmanaged<HotkeyMonitor>.fromOpaque(info).takeUnretainedValue()
            let swallow = MainActor.assumeIsolated { monitor.handle(type: type, event: event) }
            return swallow ? nil : Unmanaged.passUnretained(event)
        }
        // Prefer an active tap (can swallow ⌘Space); fall back to listen-only.
        var options: CGEventTapOptions = .defaultTap
        var made: CFMachPort?
        if AXIsProcessTrusted() {
            made = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .headInsertEventTap,
                                     options: .defaultTap, eventsOfInterest: CGEventMask(mask),
                                     callback: callback,
                                     userInfo: Unmanaged.passUnretained(self).toOpaque())
        }
        if made == nil {
            options = .listenOnly
            made = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .headInsertEventTap,
                                     options: .listenOnly, eventsOfInterest: CGEventMask(mask),
                                     callback: callback,
                                     userInfo: Unmanaged.passUnretained(self).toOpaque())
        }
        guard let created = made else { return false }
        tap = created
        installedActive = (options == .defaultTap)
        source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, created, 0)
        CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
        CGEvent.tapEnable(tap: created, enable: true)
        isActive = true
        return true
    }

    func stop() {
        if let tap { CGEvent.tapEnable(tap: tap, enable: false) }
        if let source { CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes) }
        tap = nil
        source = nil
        isActive = false
    }

    /// Returns true to swallow the event.
    private func handle(type: CGEventType, event: CGEvent) -> Bool {
        // Keys the agent types itself must never trigger the shortcut.
        if SyntheticEvent.isOurs(event) { return false }
        switch type {
        case .tapDisabledByTimeout, .tapDisabledByUserInput:
            if let tap { CGEvent.tapEnable(tap: tap, enable: true) }
            return false
        case .flagsChanged:
            let flags = event.flags
            let other = flags.intersection([.maskCommand, .maskControl, .maskAlternate, .maskShift]).rawValue != 0
            let fired = fn.flagsChanged(fnDown: flags.contains(.maskSecondaryFn), otherModifiers: other,
                                        at: ProcessInfo.processInfo.systemUptime)
            if fired && choice == .fn { onTrigger() }
            return false
        case .keyDown:
            fn.keyPressed()
            guard event.getIntegerValueField(.keyboardEventKeycode) == 49 else { return false }
            let mods = event.flags.intersection([.maskCommand, .maskControl, .maskAlternate, .maskShift])
            let hit = (choice == .cmdSpace && mods == .maskCommand) || (choice == .ctrlSpace && mods == .maskControl)
            // A held shortcut repeats: swallow the repeats too, but fire only once.
            let isRepeat = event.getIntegerValueField(.keyboardEventAutorepeat) != 0
            if hit && !isRepeat { onTrigger() }
            return hit && installedActive
        default:
            return false
        }
    }

}
