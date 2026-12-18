import AVFoundation
import ApplicationServices
import CoreGraphics
import Foundation
import Speech

// MARK: - Permission model

/// Every TCC permission qwen-skydive can ask for. The order here is also the
/// order the onboarding window lists them and requests them.
public enum PermissionKind: String, CaseIterable, Sendable {
    case screenRecording
    case accessibility
    case inputMonitoring
    case microphone
    case speechRecognition

    public var title: String {
        switch self {
        case .screenRecording: return "Screen Recording"
        case .accessibility: return "Accessibility"
        case .inputMonitoring: return "Input Monitoring"
        case .microphone: return "Microphone"
        case .speechRecognition: return "Speech Recognition"
        }
    }

    public var detail: String {
        switch self {
        case .screenRecording:
            return "Let qwen-skydive see your screen while it is working."
        case .accessibility:
            return "--live needs this to click and type when you ask."
        case .inputMonitoring:
            return "--live needs this so Esc Esc can stop it from anywhere."
        case .microphone:
            return "--voice listens for a spoken steering command."
        case .speechRecognition:
            return "--voice transcribes what you say on this Mac."
        }
    }

    public var symbolName: String {
        switch self {
        case .screenRecording: return "rectangle.dashed.badge.record"
        case .accessibility: return "cursorarrow.click.2"
        case .inputMonitoring: return "keyboard"
        case .microphone: return "mic.fill"
        case .speechRecognition: return "waveform"
        }
    }

    public var settingsURL: URL {
        let pane: String
        switch self {
        case .screenRecording: pane = "Privacy_ScreenCapture"
        case .accessibility: pane = "Privacy_Accessibility"
        case .inputMonitoring: pane = "Privacy_ListenEvent"
        case .microphone: pane = "Privacy_Microphone"
        case .speechRecognition: pane = "Privacy_SpeechRecognition"
        }
        return URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)")!
    }
}

public enum PermissionStatus: Equatable, Sendable {
    case granted
    case denied
    case notDetermined
    case restricted

    public var isGranted: Bool { self == .granted }

    public var label: String {
        switch self {
        case .granted: return "Granted"
        case .denied: return "Not granted"
        case .notDetermined: return "Needed"
        case .restricted: return "Restricted"
        }
    }
}

public struct PermissionSnapshot: Equatable, Sendable {
    public var screenRecording: PermissionStatus
    public var accessibility: PermissionStatus
    public var inputMonitoring: PermissionStatus
    public var microphone: PermissionStatus
    public var speechRecognition: PermissionStatus

    public init(screenRecording: PermissionStatus = .denied,
                accessibility: PermissionStatus = .denied,
                inputMonitoring: PermissionStatus = .denied,
                microphone: PermissionStatus = .denied,
                speechRecognition: PermissionStatus = .denied) {
        self.screenRecording = screenRecording
        self.accessibility = accessibility
        self.inputMonitoring = inputMonitoring
        self.microphone = microphone
        self.speechRecognition = speechRecognition
    }

    public subscript(kind: PermissionKind) -> PermissionStatus {
        get {
            switch kind {
            case .screenRecording: return screenRecording
            case .accessibility: return accessibility
            case .inputMonitoring: return inputMonitoring
            case .microphone: return microphone
            case .speechRecognition: return speechRecognition
            }
        }
        set {
            switch kind {
            case .screenRecording: screenRecording = newValue
            case .accessibility: accessibility = newValue
            case .inputMonitoring: inputMonitoring = newValue
            case .microphone: microphone = newValue
            case .speechRecognition: speechRecognition = newValue
            }
        }
    }
}

// MARK: - Policy (pure, testable)

public struct OnboardingConstraints: Equatable, Sendable {
    public var live: Bool
    public var voice: Bool

    public init(live: Bool, voice: Bool) {
        self.live = live
        self.voice = voice
    }
}

public struct OnboardingEvaluation: Equatable, Sendable {
    public var required: [PermissionKind]
    public var voiceRequirements: [PermissionKind]
    public var missingRequired: [PermissionKind]
    public var missingVoice: [PermissionKind]
    /// Screen Recording was off when this process started and is on now.
    /// ScreenCaptureKit only sees the new grant after a relaunch.
    public var screenGrantedAfterLaunch: Bool

    public var hasAllRequired: Bool { missingRequired.isEmpty }
    public var voiceReady: Bool { missingVoice.isEmpty }

    /// The onboarding window is needed until every required permission is on
    /// and either voice is off/ready or the user skipped it.
    public var needsWindow: Bool {
        if !hasAllRequired { return true }
        if screenGrantedAfterLaunch { return true }
        if !voiceRequirements.isEmpty && !voiceReady { return true }
        return false
    }
}

public enum OnboardingPolicy {
    /// Permissions a run cannot start without. Screen Recording is always
    /// required, even for a dry run — without it there is nothing to show the
    /// model. Live mode additionally needs Accessibility to fire events and
    /// Input Monitoring to install the double-Esc kill switch.
    public static func required(_ constraints: OnboardingConstraints) -> [PermissionKind] {
        var kinds: [PermissionKind] = [.screenRecording]
        if constraints.live {
            kinds += [.accessibility, .inputMonitoring]
        }
        return kinds
    }

    public static func voiceRequirements(_ constraints: OnboardingConstraints) -> [PermissionKind] {
        constraints.voice ? [.microphone, .speechRecognition] : []
    }

    public static func evaluate(launch: PermissionSnapshot,
                                current: PermissionSnapshot,
                                constraints: OnboardingConstraints) -> OnboardingEvaluation {
        let required = required(constraints)
        let voice = voiceRequirements(constraints)
        return OnboardingEvaluation(
            required: required,
            voiceRequirements: voice,
            missingRequired: required.filter { !current[$0].isGranted },
            missingVoice: voice.filter { !current[$0].isGranted },
            screenGrantedAfterLaunch: launch.screenRecording != .granted
                && current.screenRecording == .granted
        )
    }
}

// MARK: - Live system permissions

/// Reads and requests the real macOS TCC permissions. No stored state, so it
/// can be passed around freely; all calls hit the system preflight/request
/// functions directly.
public struct SystemPermissions: Sendable {
    public init() {}

    public func status(_ kind: PermissionKind) -> PermissionStatus {
        switch kind {
        case .screenRecording:
            return CGPreflightScreenCaptureAccess() ? .granted : .denied
        case .accessibility:
            return AXIsProcessTrusted() ? .granted : .denied
        case .inputMonitoring:
            return CGPreflightListenEventAccess() ? .granted : .denied
        case .microphone:
            switch AVCaptureDevice.authorizationStatus(for: .audio) {
            case .authorized: return .granted
            case .denied: return .denied
            case .restricted: return .restricted
            case .notDetermined: return .notDetermined
            @unknown default: return .denied
            }
        case .speechRecognition:
            switch SFSpeechRecognizer.authorizationStatus() {
            case .authorized: return .granted
            case .denied: return .denied
            case .restricted: return .restricted
            case .notDetermined: return .notDetermined
            @unknown default: return .denied
            }
        }
    }

    public func snapshot() -> PermissionSnapshot {
        var snapshot = PermissionSnapshot()
        for kind in PermissionKind.allCases {
            snapshot[kind] = status(kind)
        }
        return snapshot
    }

    /// Asks macOS for a permission. For Screen Recording this also registers
    /// the app in System Settings -> Screen Recording, so the toggle exists
    /// before the user opens the pane.
    public func request(_ kind: PermissionKind) {
        switch kind {
        case .screenRecording:
            _ = CGRequestScreenCaptureAccess()
        case .accessibility:
            // The exported constant is a mutable global and Swift 6 rejects
            // reading it; its documented value is this string.
            _ = AXIsProcessTrustedWithOptions(["AXTrustedCheckOptionPrompt": true] as CFDictionary)
        case .inputMonitoring:
            _ = CGRequestListenEventAccess()
        case .microphone:
            AVCaptureDevice.requestAccess(for: .audio) { _ in }
        case .speechRecognition:
            SFSpeechRecognizer.requestAuthorization { _ in }
        }
    }
}

// MARK: - Relaunch

/// Relaunches this exact executable with the same arguments once the current
/// process has exited. A fresh process is the only reliable way for macOS to
/// pick up a Screen Recording grant.
public enum Relaunch {
    public static func executableURL() -> URL {
        if let exe = Bundle.main.executableURL {
            return exe
        }
        return URL(fileURLWithPath: CommandLine.arguments[0]).standardizedFileURL
    }

    /// Arguments for the relaunched process: the original arguments in
    /// order, minus `--voice` when voice was skipped.
    public static func relaunchArguments(from arguments: [String], skipVoice: Bool) -> [String] {
        guard skipVoice else { return arguments }
        return arguments.filter { $0 != "--voice" }
    }

    /// Starts a detached helper that waits for this process to exit and then
    /// execs the same binary with the same arguments and environment.
    /// Removes `--voice` when `skipVoice` is true.
    public static func restart(skipVoice: Bool) {
        let executable = executableURL()
        let args = relaunchArguments(from: Array(CommandLine.arguments.dropFirst()),
                                     skipVoice: skipVoice)
        let pid = ProcessInfo.processInfo.processIdentifier
        // Positional parameters only: the goal text and API key are never
        // interpolated into shell code.
        let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.1; done; shift; exec \"$@\""
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/bin/sh")
        proc.arguments = ["-c", script, "qwen-skydive-relaunch", String(pid), executable.path] + args
        proc.environment = ProcessInfo.processInfo.environment
        proc.currentDirectoryURL = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
        proc.standardInput = FileHandle.standardInput
        proc.standardOutput = FileHandle.standardOutput
        proc.standardError = FileHandle.standardError
        do {
            try proc.run()
        } catch {
            FileHandle.standardError.write(Data("skydive: could not relaunch — \(error)\n".utf8))
            exit(1)
        }
        exit(0)
    }
}
