import AppKit
import Foundation

/// The display the agent watches and acts on: the one the control pill is on. With no pill (command-line
/// runs) or before it has been placed, that is the main display. Safe to read from any thread.
enum TargetDisplay {
    private final class Box: @unchecked Sendable {
        let lock = NSLock()
        var stored: CGDirectDisplayID?
    }
    private static let box = Box()

    static var id: CGDirectDisplayID {
        box.lock.lock(); defer { box.lock.unlock() }
        if let id = box.stored, CGDisplayIsActive(id) != 0 { return id }
        return CGMainDisplayID()
    }

    static func set(_ id: CGDirectDisplayID?) {
        box.lock.lock(); box.stored = id; box.lock.unlock()
    }

    /// The screen a point is on, or the nearest one when it is outside every screen.
    @MainActor
    static func screen(containing point: NSPoint) -> NSScreen? {
        let screens = NSScreen.screens
        if let hit = screens.first(where: { $0.frame.contains(point) }) { return hit }
        func distance(_ s: NSScreen) -> CGFloat {
            let f = s.frame
            let dx = max(f.minX - point.x, 0, point.x - f.maxX)
            let dy = max(f.minY - point.y, 0, point.y - f.maxY)
            return dx * dx + dy * dy
        }
        return screens.min(by: { distance($0) < distance($1) })
    }

    @MainActor
    static func displayID(of screen: NSScreen) -> CGDirectDisplayID? {
        (screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value
    }
}
