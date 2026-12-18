import AppKit
import Foundation

// MARK: - Permission row

/// One horizontal row: icon, title + explanation, live status, and a button
/// that opens the exact System Settings pane for that permission.
@MainActor
private final class PermissionRowView: NSView {
    let kind: PermissionKind
    private let statusLabel = NSTextField(labelWithString: "")
    private let settingsButton = NSButton(title: "Open System Settings", target: nil, action: nil)

    init(kind: PermissionKind) {
        self.kind = kind
        super.init(frame: .zero)
        wantsLayer = true
        translatesAutoresizingMaskIntoConstraints = false

        let iconView = NSImageView()
        iconView.translatesAutoresizingMaskIntoConstraints = false
        if let symbol = NSImage(systemSymbolName: kind.symbolName, accessibilityDescription: kind.title) {
            let config = NSImage.SymbolConfiguration(pointSize: 18, weight: .medium)
            iconView.image = symbol.withSymbolConfiguration(config)
        }
        iconView.contentTintColor = .secondaryLabelColor
        iconView.setContentHuggingPriority(.required, for: .horizontal)

        let titleLabel = NSTextField(labelWithString: kind.title)
        titleLabel.font = .systemFont(ofSize: 13, weight: .semibold)
        titleLabel.textColor = .labelColor

        let detailLabel = NSTextField(wrappingLabelWithString: kind.detail)
        detailLabel.font = .systemFont(ofSize: 11, weight: .regular)
        detailLabel.textColor = .secondaryLabelColor
        detailLabel.maximumNumberOfLines = 2
        detailLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        detailLabel.setContentHuggingPriority(.defaultLow, for: .horizontal)

        let textStack = NSStackView(views: [titleLabel, detailLabel])
        textStack.orientation = .vertical
        textStack.alignment = .leading
        textStack.spacing = 2
        textStack.translatesAutoresizingMaskIntoConstraints = false
        textStack.setContentHuggingPriority(.defaultLow, for: .horizontal)

        statusLabel.font = .systemFont(ofSize: 11, weight: .semibold)
        statusLabel.alignment = .right
        statusLabel.setContentHuggingPriority(.required, for: .horizontal)
        statusLabel.setContentCompressionResistancePriority(.required, for: .horizontal)

        settingsButton.bezelStyle = .rounded
        settingsButton.controlSize = .small
        settingsButton.font = .systemFont(ofSize: 11)
        settingsButton.target = self
        settingsButton.action = #selector(openSettings)
        settingsButton.setContentHuggingPriority(.required, for: .horizontal)
        settingsButton.setContentCompressionResistancePriority(.required, for: .horizontal)

        let rightStack = NSStackView(views: [statusLabel, settingsButton])
        rightStack.orientation = .vertical
        rightStack.alignment = .trailing
        rightStack.spacing = 4
        rightStack.translatesAutoresizingMaskIntoConstraints = false

        let row = NSStackView(views: [iconView, textStack, rightStack])
        row.orientation = .horizontal
        row.alignment = .centerY
        row.spacing = 12
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)

        NSLayoutConstraint.activate([
            iconView.widthAnchor.constraint(equalToConstant: 26),
            iconView.heightAnchor.constraint(equalToConstant: 26),
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 14),
            row.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
            row.topAnchor.constraint(equalTo: topAnchor, constant: 10),
            row.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -10),
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {
        layer?.backgroundColor = NSColor.controlBackgroundColor.cgColor
        layer?.borderColor = NSColor.separatorColor.cgColor
        layer?.borderWidth = 1
        layer?.cornerRadius = 10
    }

    func update(status: PermissionStatus) {
        statusLabel.stringValue = status.label
        switch status {
        case .granted:
            statusLabel.textColor = .systemGreen
        case .notDetermined:
            statusLabel.textColor = .systemOrange
        case .denied, .restricted:
            statusLabel.textColor = .systemRed
        }
        settingsButton.isHidden = status.isGranted
    }

    @objc private func openSettings() {
        NSWorkspace.shared.open(kind.settingsURL)
    }
}

// MARK: - Onboarding window

/// First-run permission window. It shows one row per permission this run
/// needs, requests each permission in turn, rechecks the live TCC state on a
/// short timer, and finishes the moment everything required is granted.
@MainActor
public final class OnboardingWindowController: NSObject, NSWindowDelegate {
    public enum Outcome: Sendable {
        /// Permissions are in place. `restartRequired` is true when Screen
        /// Recording was granted after this process launched, so a relaunch
        /// is needed before capture works. `voice` is false if the user chose
        /// "Continue without voice".
        case ready(voice: Bool, restartRequired: Bool)
        case cancelled
    }

    private let constraints: OnboardingConstraints
    private let launch: PermissionSnapshot
    private let permissions: SystemPermissions
    private var voiceEnabled: Bool
    private var finished = false
    private var pollTask: Task<Void, Never>?
    private var requested: Set<PermissionKind> = []
    private var pendingRequest: PermissionKind?
    private var pendingStatusAtRequest: PermissionStatus = .notDetermined
    private var pendingStartedAt = Date.distantPast
    private var lastRequestAt = Date.distantPast
    private var rows: [PermissionKind: PermissionRowView] = [:]
    private var onFinish: ((Outcome) -> Void)?
    private var window: NSWindow?
    private let stateLabel = NSTextField(wrappingLabelWithString: "")
    private let skipVoiceButton = NSButton(title: "Continue without voice", target: nil, action: nil)
    private let quitButton = NSButton(title: "Quit", target: nil, action: nil)

    public init(constraints: OnboardingConstraints,
                launch: PermissionSnapshot,
                permissions: SystemPermissions = SystemPermissions()) {
        self.constraints = constraints
        self.launch = launch
        self.permissions = permissions
        self.voiceEnabled = constraints.voice
        super.init()
    }

    /// Builds and shows the window, then returns when the user has granted
    /// everything (or closed the window).
    public func present(in app: NSApplication) async -> Outcome {
        let window = buildWindow()
        self.window = window
        window.center()
        app.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)

        return await withCheckedContinuation { continuation in
            onFinish = { outcome in continuation.resume(returning: outcome) }
            tick()
            pollTask = Task { @MainActor [weak self] in
                while !Task.isCancelled {
                    try? await Task.sleep(nanoseconds: 700_000_000)
                    guard let self, !self.finished else { return }
                    self.tick()
                }
            }
        }
    }

    // MARK: State

    private var activeConstraints: OnboardingConstraints {
        OnboardingConstraints(live: constraints.live, voice: voiceEnabled)
    }

    private func tick() {
        guard !finished else { return }
        let current = permissions.snapshot()
        let evaluation = OnboardingPolicy.evaluate(launch: launch, current: current, constraints: activeConstraints)

        for (kind, row) in rows {
            row.update(status: current[kind])
        }

        // Ask macOS for the next missing permission, one at a time. A pending
        // system prompt is answered by the user, not by a timer, so wait until
        // its status changes; the 10 s cap is only a fallback for a dialog
        // that was dismissed without an answer. Screen Recording comes first
        // because it is always required.
        if let pending = pendingRequest {
            let resolved = current[pending] != pendingStatusAtRequest
                || Date().timeIntervalSince(pendingStartedAt) >= 10
            if resolved { pendingRequest = nil }
        }
        let missing = (evaluation.required + evaluation.voiceRequirements)
            .filter { !current[$0].isGranted }
        if pendingRequest == nil, let next = nextRequest(missing: missing),
           Date().timeIntervalSince(lastRequestAt) >= 0.5 {
            requested.insert(next)
            pendingRequest = next
            pendingStatusAtRequest = current[next]
            pendingStartedAt = Date()
            lastRequestAt = Date()
            permissions.request(next)
        }

        // Update footer copy.
        if evaluation.screenGrantedAfterLaunch && evaluation.hasAllRequired
            && evaluation.missingVoice.isEmpty {
            stateLabel.stringValue = "Permissions updated. Restarting…"
        } else if evaluation.screenGrantedAfterLaunch && evaluation.hasAllRequired {
            stateLabel.stringValue = "Screen Recording is on. Allow voice above, or continue without voice."
        } else if evaluation.screenGrantedAfterLaunch {
            let names = evaluation.missingRequired.map(\.title).joined(separator: ", ")
            stateLabel.stringValue = "Screen Recording is on. Waiting for: \(names)."
        } else if !evaluation.hasAllRequired {
            let names = evaluation.missingRequired.map(\.title).joined(separator: ", ")
            stateLabel.stringValue = "Waiting for: \(names). This window checks on its own."
        } else if !evaluation.missingVoice.isEmpty {
            stateLabel.stringValue = "Voice is optional. Allow it above, or continue without voice."
        } else {
            stateLabel.stringValue = "Permissions are ready."
        }
        skipVoiceButton.isHidden = !(evaluation.hasAllRequired && !evaluation.missingVoice.isEmpty)

        // Finish automatically once everything needed for this run is on.
        if evaluation.hasAllRequired && evaluation.missingVoice.isEmpty {
            finish(.ready(voice: voiceEnabled, restartRequired: evaluation.screenGrantedAfterLaunch))
            return
        }
    }

    private func nextRequest(missing: [PermissionKind]) -> PermissionKind? {
        guard !missing.isEmpty else { return nil }
        // Screen Recording first: without it there is no preview at all.
        if !permissions.status(.screenRecording).isGranted {
            return requested.contains(.screenRecording) ? nil : .screenRecording
        }
        return missing.first { !requested.contains($0) }
    }

    private func finish(_ outcome: Outcome) {
        guard !finished else { return }
        finished = true
        pollTask?.cancel()
        pollTask = nil
        window?.orderOut(nil)
        let handler = onFinish
        onFinish = nil
        handler?(outcome)
    }

    // MARK: Actions

    @objc private func skipVoice() {
        voiceEnabled = false
        for kind in OnboardingPolicy.voiceRequirements(constraints) {
            rows[kind]?.isHidden = true
        }
        tick()
    }

    @objc private func quit() {
        finish(.cancelled)
    }

    public func windowShouldClose(_ sender: NSWindow) -> Bool {
        finish(.cancelled)
        return true
    }

    // MARK: Layout

    private func buildWindow() -> NSWindow {
        let kinds = OnboardingPolicy.required(constraints)
            + OnboardingPolicy.voiceRequirements(constraints)
        let height = max(420, 210 + CGFloat(kinds.count) * 76)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 600, height: height),
                              styleMask: [.titled, .closable],
                              backing: .buffered,
                              defer: false)
        window.title = "qwen-skydive"
        window.isReleasedWhenClosed = false
        window.delegate = self

        let content = NSView()
        window.contentView = content

        let heading = NSTextField(labelWithString: "Let qwen-skydive work")
        heading.font = .systemFont(ofSize: 22, weight: .bold)
        heading.textColor = .labelColor

        let subheading = NSTextField(wrappingLabelWithString:
            "Grant the permissions below in System Settings. This window checks as you go and continues on its own.")
        subheading.font = .systemFont(ofSize: 12, weight: .regular)
        subheading.textColor = .secondaryLabelColor
        subheading.maximumNumberOfLines = 2
        subheading.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.translatesAutoresizingMaskIntoConstraints = false
        content.addSubview(stack)

        stack.addArrangedSubview(heading)
        stack.addArrangedSubview(subheading)
        subheading.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true

        for kind in kinds {
            let row = PermissionRowView(kind: kind)
            rows[kind] = row
            stack.addArrangedSubview(row)
            row.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        }

        // Push footer to the bottom.
        let spacer = NSView()
        spacer.setContentHuggingPriority(.defaultLow, for: .vertical)
        spacer.setContentCompressionResistancePriority(.defaultLow, for: .vertical)
        stack.addArrangedSubview(spacer)

        stateLabel.font = .systemFont(ofSize: 12, weight: .regular)
        stateLabel.textColor = .secondaryLabelColor
        stateLabel.maximumNumberOfLines = 2
        stateLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        stack.addArrangedSubview(stateLabel)
        stateLabel.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true

        skipVoiceButton.bezelStyle = .rounded
        skipVoiceButton.target = self
        skipVoiceButton.action = #selector(skipVoice)
        skipVoiceButton.isHidden = true

        quitButton.bezelStyle = .rounded
        quitButton.target = self
        quitButton.action = #selector(quit)

        let buttons = NSStackView(views: [skipVoiceButton, quitButton])
        buttons.orientation = .horizontal
        buttons.spacing = 8
        buttons.alignment = .centerY
        buttons.translatesAutoresizingMaskIntoConstraints = false
        stack.addArrangedSubview(buttons)

        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 26),
            stack.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -26),
            stack.topAnchor.constraint(equalTo: content.topAnchor, constant: 24),
            stack.bottomAnchor.constraint(equalTo: content.bottomAnchor, constant: -20),
        ])

        return window
    }
}

// MARK: - Gate

/// Runs the permission check before an agent run starts. When anything is
/// missing it shows the onboarding window; once everything is granted it
/// hands back the options to run with (voice may have been skipped).
@MainActor
enum PermissionGate {
    enum Result: Sendable {
        case proceed(CLIOptions)
        case exit(Int32)
    }

    static func prepare(options: CLIOptions, app: NSApplication) async -> Result {
        let constraints = OnboardingConstraints(live: options.live, voice: options.voice)
        let permissions = SystemPermissions()
        let launch = permissions.snapshot()
        let evaluation = OnboardingPolicy.evaluate(launch: launch, current: launch, constraints: constraints)

        if !evaluation.needsWindow {
            if options.permissionsOnly {
                print("skydive: all required permissions are granted.")
                return .exit(0)
            }
            return .proceed(options)
        }

        app.setActivationPolicy(.regular)
        let controller = OnboardingWindowController(constraints: constraints,
                                                     launch: launch,
                                                     permissions: permissions)
        let outcome = await controller.present(in: app)
        switch outcome {
        case .cancelled:
            print("skydive: permission setup cancelled.")
            return .exit(1)
        case .ready(let voice, let restartRequired):
            if options.permissionsOnly {
                print("skydive: permissions are ready.")
                return .exit(0)
            }
            if restartRequired {
                // Screen Recording only takes effect in a fresh process.
                Relaunch.restart(skipVoice: !voice)
                return .exit(0)
            }
            app.setActivationPolicy(.accessory)
            var updated = options
            updated.voice = voice
            if options.voice && !voice {
                print("skydive: continuing without voice steering.")
            }
            return .proceed(updated)
        }
    }
}
