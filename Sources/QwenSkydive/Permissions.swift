import AVFoundation
import AppKit
import ApplicationServices
import CoreGraphics

/// The macOS permissions the app needs, with the same flow ChatGPT uses:
/// ask once with the system prompt, then send the user to the right
/// System Settings pane if it was already declined.
enum Permission: String, CaseIterable, Identifiable {
    case screenRecording, accessibility, inputMonitoring, microphone

    var id: String { rawValue }

    var title: String {
        switch self {
        case .screenRecording: return "Screen Recording"
        case .accessibility: return "Accessibility"
        case .inputMonitoring: return "Input Monitoring"
        case .microphone: return "Microphone"
        }
    }

    var why: String {
        switch self {
        case .screenRecording: return "So it can watch your screen as video."
        case .accessibility: return "So it can click and type for you."
        case .inputMonitoring: return "So Esc twice and your shortcut work from any app."
        case .microphone: return "Optional. Lets you talk to it instead of typing."
        }
    }

    var symbol: String {
        switch self {
        case .screenRecording: return "rectangle.on.rectangle"
        case .accessibility: return "cursorarrow.click.2"
        case .inputMonitoring: return "keyboard"
        case .microphone: return "mic"
        }
    }

    var required: Bool { self != .microphone }

    private var pane: String {
        switch self {
        case .screenRecording: return "Privacy_ScreenCapture"
        case .accessibility: return "Privacy_Accessibility"
        case .inputMonitoring: return "Privacy_ListenEvent"
        case .microphone: return "Privacy_Microphone"
        }
    }

    var granted: Bool {
        switch self {
        case .screenRecording: return CGPreflightScreenCaptureAccess()
        case .accessibility: return AXIsProcessTrusted()
        case .inputMonitoring: return CGPreflightListenEventAccess()
        case .microphone: return AVCaptureDevice.authorizationStatus(for: .audio) == .authorized
        }
    }

    /// Same flow as ChatGPT's Skydive: open the right System Settings pane
    /// and float a card with the app icon to drag into the list. Microphone
    /// has no such list, so it keeps the normal system prompt.
    @MainActor func request() {
        switch self {
        case .microphone:
            if AVCaptureDevice.authorizationStatus(for: .audio) == .notDetermined {
                AVCaptureDevice.requestAccess(for: .audio) { _ in }
            } else {
                openSettings()
            }
        default:
            openSettings()
            DragHelper.shared.show(for: self)
        }
    }

    func openSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)") {
            NSWorkspace.shared.open(url)
        }
    }

    static var allRequiredGranted: Bool {
        allCases.filter(\.required).allSatisfy(\.granted)
    }
}
