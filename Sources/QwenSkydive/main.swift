import AppKit
import Speech
import AVFoundation
import Carbon.HIToolbox
import Foundation

// MARK: - CLI

struct CLIOptions {
    var goal: String
    var endpoint: URL
    var apiKey: String?
    var model: String
    var fps: Double
    var reasoning: ReasoningEffort
    var live: Bool
    var voice: Bool
}

func parseCLI() -> CLIOptions {
    var goal = ""
    var endpoint = ProcessInfo.processInfo.environment["BASALT_ENDPOINT"].flatMap(URL.init(string:))
        ?? Config.defaultEndpoint
    var apiKey = ProcessInfo.processInfo.environment["BASALT_API_KEY"]
    var model = Config.defaultModel
    var fps = 4.0
    var reasoning = ReasoningEffort.none
    var live = false
    var voice = false
    var overridesGiven = false
    var goalGiven = false

    let args = Array(CommandLine.arguments.dropFirst())
    var i = 0
    while i < args.count {
        let arg = args[i]
        // Advance past this argument first; `value()` then steps over the one
        // it consumes. Without this, a flag that takes no value (`--live`,
        // `--voice`) loops forever on the same index.
        i += 1
        func value() -> String? {
            // A following flag means this one was given no value; otherwise
            // `--goal --live` would silently set the goal to "--live".
            guard i < args.count, !args[i].hasPrefix("--") else { return nil }
            i += 1
            return args[i - 1]
        }
        func requiredValue(_ name: String) -> String {
            guard let v = value() else {
                FileHandle.standardError.write(Data(
                    "skydive: \(name) needs a value\n".utf8))
                exit(2)
            }
            return v
        }
        if ["--endpoint", "--model", "--api-key", "--fps", "--reasoning", "--live", "--voice"].contains(arg) { overridesGiven = true }
        switch arg {
        case "--goal":
            goal = requiredValue("--goal")
            goalGiven = true
        case "--endpoint":
            let v = requiredValue("--endpoint")
            // URL(string:) accepts nearly anything, so insist on an http(s)
            // URL with a host: a typo should fail here, not as a request error.
            guard let url = URL(string: v), let scheme = url.scheme?.lowercased(),
                  scheme == "http" || scheme == "https",
                  let host = url.host(), !host.isEmpty else {
                FileHandle.standardError.write(Data(
                    "skydive: --endpoint must be an http(s) URL with a host\n".utf8))
                exit(2)
            }
            endpoint = url
        case "--model":
            model = requiredValue("--model")
        case "--api-key":
            apiKey = requiredValue("--api-key")
        case "--fps":
            let v = requiredValue("--fps")
            guard let parsed = Double(v) else {
                FileHandle.standardError.write(Data("skydive: --fps must be a number\n".utf8))
                exit(2)
            }
            fps = parsed
        case "--reasoning":
            let v = requiredValue("--reasoning")
            guard let parsed = ReasoningEffort(rawValue: v) else {
                FileHandle.standardError.write(Data(
                    "skydive: --reasoning must be none or low (got \(v))\n".utf8))
                exit(2)
            }
            reasoning = parsed
        case "--live":
            live = true
        case "--voice":
            voice = true
        case "--help", "-h":
            printUsage()
            exit(0)
        default:
            FileHandle.standardError.write(Data("skydive: unknown argument \(arg)\n".utf8))
            printUsage()
            exit(2)
        }
    }

    if goalGiven && goal.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
        FileHandle.standardError.write(Data("skydive: --goal was given but is empty.\n".utf8))
        printUsage()
        exit(2)
    }
    if goal.isEmpty && overridesGiven {
        FileHandle.standardError.write(Data(
            "skydive: --endpoint, --model, --api-key, --fps, --reasoning, --live and --voice only apply with --goal. In app mode set them in Settings.\n".utf8))
        exit(2)
    }
    guard (3.0...4.0).contains(fps) else {
        FileHandle.standardError.write(Data("skydive: --fps must be 3...4 (got \(fps))\n".utf8))
        exit(2)
    }
    return CLIOptions(goal: goal, endpoint: endpoint, apiKey: apiKey, model: model,
                      fps: fps, reasoning: reasoning, live: live, voice: voice)
}

func printUsage() {
    print("""
    qwen-skydive — native macOS GUI agent driven by Qwen4-35B-A3B on Basalt.

    usage: qwen-skydive [--goal "<task>"] [options]

    With no --goal it starts as a Skydive-style app: a panel at the top of the
    screen (Ctrl+Space, or the menu bar icon) where you type or talk a task.

      --goal <text>        run one task and exit (omit for the panel)
      --endpoint <url>     Basalt chat-completions URL
                           (env BASALT_ENDPOINT, default http://100.80.87.25:8081/v1/chat/completions)
      --model <name>       served model name (default \(Config.defaultModel))
      --api-key <key>      bearer token (env BASALT_API_KEY; optional on a tailnet)
      --fps <3|4>          clip frame rate (default 4)
      --reasoning <none|low> reasoning effort (default none)
      --live               actually fire CGEvents (default is dry-run)
      --voice              enable voice steering interrupts (asks for mic + speech)
      -h, --help           this help

    Kill switch: press Esc twice within 0.4 s anywhere to cancel in-flight
    work and stop the run.
    """)
}

/// Target for the menu bar item's actions (AppKit needs an NSObject).
@MainActor
final class MenuActions: NSObject {
    var show: () -> Void = {}
    var stop: () -> Void = {}
    var pause: () -> Void = {}
    var quit: () -> Void = {}
    var settings: () -> Void = {}
    @objc func doSettings() { settings() }
    @objc func doShow() { show() }
    @objc func doStop() { stop() }
    @objc func doPause() { pause() }
    @objc func doQuit() { quit() }
    func item(_ title: String, _ action: Selector) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
        item.target = self
        return item
    }
}

/// Clicking the app (Finder, Launchpad, `open`) while it runs sends a "reopen"
/// event. The panel is a menu-bar-style window with no Dock icon, so without
/// this, closing the pill left the app running and impossible to bring back.
@MainActor
final class ReopenDelegate: NSObject, NSApplicationDelegate {
    var onReopen: () -> Void = {}
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        onReopen()
        return false
    }
}
let reopenDelegate = ReopenDelegate()

// MARK: - Agent loop

/// Owns one run: capture -> clip -> request -> actions, until the model
/// says done/need_input, the kill switch fires, or the run is stopped.
@MainActor
final class AgentLoop {
    private var config: Config
    private var client: BasaltClient
    private let recorder: ScreenRecorder
    private var executor: ActionExecutor
    private let hud: OverlayHUD
    private let replyBubble = ReplyBubble()
    private let monitor: InterruptMonitor
    private var voice: VoiceInputManager?
    private var currentRequest: Task<AgentResponse, Error>?
    private var currentActions: Task<Void, Never>?
    private var latencyTelemetry: String?
    private var running = false
    private var interrupted = false
    private let panelMode: Bool
    private var currentGoal: String
    private var panel: ControlPanel?
    private var statusItem: NSStatusItem?
    private var killSwitchOn = false
    private var pausedUntil = Date.distantPast
    private var sessionTask: Task<Void, Never>?
    private var eventMonitors: [Any] = []

    init(options: CLIOptions) throws {
        config = options.goal.isEmpty
            ? Settings.shared.makeConfig(goal: "")
            : Config(
                endpoint: options.endpoint,
                apiKey: options.apiKey,
                model: options.model,
                goal: options.goal,
                fps: options.fps,
                reasoning: options.reasoning,
                live: options.live
            )
        panelMode = options.goal.isEmpty
        currentGoal = options.goal
        client = BasaltClient(config: config)
        recorder = try ScreenRecorder(config: config)
        executor = ActionExecutor(config: config)
        hud = OverlayHUD()
        monitor = InterruptMonitor()
        monitor.setInterruptHandler { [weak self] in self?.interrupt() }
        if options.voice || options.goal.isEmpty {
            let voice = VoiceInputManager { [weak self] phrase, token in
                Task { @MainActor in self?.heard(phrase, token: token) }
            }
            voice.onFailure = { [weak self] in
                guard let self else { return }
                self.panel?.setMic(false)
                // Speech Recognition is a separate permission from the microphone:
                // if it was denied, say so and open the right pane.
                let speech = SFSpeechRecognizer.authorizationStatus()
                // Only the app asks for this; a command-line run just goes on without voice.
                let micDenied = AVAudioApplication.shared.recordPermission == .denied
                if self.panelMode && micDenied && !(speech == .denied || speech == .restricted) {
                    if self.running { self.interrupt() }
                    self.present(status: "need_input", points: [], telemetry: "",
                                 message: "Allow Microphone for Qwen Skydive in System Settings → Privacy & Security, then try the mic again.",
                                 seconds: 8)
                    Permission.microphone.openSettings()
                }
                if self.panelMode && voice.dictationDisabled {
                    if self.running { self.interrupt() }
                    self.present(status: "need_input", points: [], telemetry: "",
                                 message: "Turn on Dictation in System Settings → Keyboard → Dictation, then try the mic again.",
                                 seconds: 8)
                    if let url = URL(string: "x-apple.systempreferences:com.apple.Keyboard-Settings.extension") {
                        NSWorkspace.shared.open(url)
                    }
                }
                if self.panelMode && (speech == .denied || speech == .restricted) {
                    // Opening System Settings moves the foreground app: a running
                    // plan was made for the previous one, so end the run first.
                    if self.running { self.interrupt() }
                    self.present(status: "need_input", points: [], telemetry: "",
                                 message: "Allow Speech Recognition for Qwen Skydive in System Settings → Privacy & Security, then try the mic again.",
                                 seconds: 8)
                    if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_SpeechRecognition") {
                        NSWorkspace.shared.open(url)
                    }
                }
            }
            self.voice = voice
        }
    }

    /// The Esc-twice stop must be armed now, not just once at launch.
    private var killSwitchHealthy: Bool {
        // Secure Event Input (a password field somewhere) hides keystrokes from the
        // tap, so Esc-twice would not work: treat it as the kill switch being lost.
        killSwitchOn && monitor.isActive && monitor.isTapEnabled && CGPreflightListenEventAccess()
            && !IsSecureEventInputEnabled()
    }

    func run() async {
        NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.frontChangedAt = Date() }
        }
        H264ClipEncoder.removeLeftoverClips(olderThan: 600)   // from an earlier crash or quit
        installConfirmHandler()
        let mode = config.live ? "LIVE" : "DRY-RUN (pass --live to act)"
        if panelMode {
            print("skydive: panel mode — \(mode)")
        } else {
            print("skydive: goal \"\(config.goal)\" — \(mode)")
        }
        print("skydive: endpoint \(config.endpoint.absoluteString) model \(config.model)")

        // Display change ends a running session in either mode: the model saw
        // the old primary display, actions would land on another one.
        if !panelMode {
            NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification,
                                                   object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self, self.running, self.mainDisplayChanged() else { return }
                    self.stopReason = "The display changed, so I stopped."
                    self.interrupt()
                }
            }
        }
        if panelMode {
            // Every way of opening Settings (menu bar, ⌘, …) stops a live run first.
            setupWindow.beforeShow = { [weak self] in self?.stopLiveRunForSettings() }
            setupWindow.prepareMenu()
            setUpPanelMode()
            return
        }
        let killSwitchInstalled = monitor.start()
        if !killSwitchInstalled {
            if config.live {
                // Acting without a working stop button is not allowed. Dry run
                // is still useful, so only live mode refuses.
                FileHandle.standardError.write(Data("""
                    skydive: refusing to run --live without the double-Esc kill switch.
                    Grant Input Monitoring or Accessibility permission, then try again;
                    or run without --live to preview the plan.\n
                    """.utf8))
                terminate(status: 2)
                return
            }
            print("skydive: kill switch unavailable (no Accessibility/Input Monitoring). Dry run continues.")
        }
        if config.live && !AXIsProcessTrusted() {
            FileHandle.standardError.write(Data("skydive: --live needs Accessibility permission to post events.\n".utf8))
            terminate(status: 2)
            return
        }
        killSwitchOn = killSwitchInstalled
        if config.live { installTakeoverMonitor() }
        await runSession()
    }

    /// One goal's worth of work: capture, ask, act, until the model says
    /// done or needs input, or the user stops it.
    private func runSession() async {
        if panelMode {
            // The previous session's capture must be fully stopped first.
            await recorderStop?.value
            recorderStop = nil
            if interrupted {
                conclude(status: 0, hudStatus: "done", message: "Stopped.")
                return
            }
            if let problem = Settings.shared.endpointProblem {
                conclude(status: 1, hudStatus: "need_input", message: problem)
                return
            }
            if !Settings.shared.endpointConfirmed {
                conclude(status: 1, hudStatus: "need_input",
                         message: "The model server address changed. Press Test connection in Settings → Model to confirm it.")
                return
            }
            // Pick up whatever the user changed in Settings since last time.
            config = Settings.shared.makeConfig(goal: currentGoal)
            client = BasaltClient(config: config)
            executor = ActionExecutor(config: config)
            installConfirmHandler()
            if config.live != submittedLive || config.endpoint != submittedEndpoint {
                conclude(status: 1, hudStatus: "need_input",
                         message: "Settings changed while I was starting. Try again.")
                return
            }
            if config.live && (setupWindow.isOpen || ownNormalWindowOpen) {
                conclude(status: 1, hudStatus: "need_input",
                         message: "Close Settings first, then I can act on your screen.")
                return
            }
            // Permissions can change during the wait above; live control needs
            // both Accessibility and the working Esc-twice stop.
            if config.live && (!AXIsProcessTrusted() || (!killSwitchHealthy && !IsSecureEventInputEnabled())) {
                conclude(status: 1, hudStatus: "need_input",
                         message: "I can’t act until Accessibility and Input Monitoring are allowed.")
                return
            }
        } else {
            running = true
            interrupted = false
        }
        // Command-line runs record the main display too, or the display-change stop could never fire.
        if runDisplay == nil || !panelMode {
            let mainID = TargetDisplay.id
            runDisplay = (mainID, CGDisplayBounds(mainID))
        }
        failedRequests = 0
        executor.rearm()
        lastStatus = "acting"
        client.seed(goal: currentGoal)
        for phrase in pendingSteering { client.injectSteering(phrase) }
        pendingSteering = []
        sessionReady = true
        present(status: "starting",
                points: [],
                telemetry: killSwitchOn ? "kill switch armed (Esc ×2)" : "kill switch OFF")
        if !panelMode { voice?.start() }

        do {
            try await recorder.start()
        } catch {
            print("skydive: \(error)")
            // Only send the user to the privacy pane when permission is really
            // missing; otherwise show what actually went wrong.
            if CGPreflightScreenCaptureAccess() {
                conclude(status: 1, hudStatus: "need_input",
                         message: "I couldn’t start screen capture (\(error)). Check your display, then try again.")
            } else {
                conclude(status: 1, hudStatus: "need_input",
                         message: "I need Screen Recording permission to see your screen. Allow it in setup, then try again.")
                if panelMode { Permission.screenRecording.request(); showSetup(firstRun: false) }
            }
            return
        }

        while running && !interrupted {
            // Acting without a working Esc-twice stop is not allowed, even if it
            // was lost mid-run (Input Monitoring revoked, tap disabled).
            if killSwitchLost() { break }
            if settingsDrifted() { break }
            _ = captureStalled()
            while userPaused && running && !interrupted { try? await Task.sleep(nanoseconds: 100_000_000) }
            while restartingCapture && running && !interrupted { try? await Task.sleep(nanoseconds: 100_000_000) }
            if Date() < pausedUntil {
                try? await Task.sleep(nanoseconds: 100_000_000)
                continue
            }
            // Read before capturing: a takeover while the clip is being
            // encoded must invalidate that clip.
            let epoch = planEpoch
            plannedFront = NSWorkspace.shared.frontmostApplication?.processIdentifier; plannedAt = Date(); plannedInterruptions = recorder.interruptionCount
            guard recorder.consumeTrigger() else {
                try? await Task.sleep(nanoseconds: 100_000_000)  // 0.1 s
                continue
            }
            // Whenever another app was activated since the last plan (a batch's own click,
            // a dialog, ⌘Tab), wait until a frame with new pixels from after the switch
            // exists before trusting the new front app. No such frame within 2 s means
            // the screen did not change, so the frames already held are current.
            if config.live, frontDroppedAt != nil || (frontChangedAt ?? .distantPast) > frontHandledAt {
                let dropped = frontDroppedAt
                frontDroppedAt = nil
                if let dropped {
                    let wait = 0.9 - Date().timeIntervalSince(dropped)
                    if wait > 0 { try? await Task.sleep(nanoseconds: UInt64(wait * 1_000_000_000)) }
                }
                if interrupted { break }
                // Another app may take over while we wait: always wait for the NEWEST switch.
                // A mismatch noticed without an activation notice (late or missing) counts
                // from the moment it was noticed.
                func switchAnchor() -> Date? {
                    let a = max(frontChangedAt ?? .distantPast, dropped ?? .distantPast)
                    return a == .distantPast ? nil : a
                }
                var waited = 0
                while let changed = switchAnchor(), waited < 20,
                      (recorder.latestFrameDate ?? .distantPast) < changed {
                    try? await Task.sleep(nanoseconds: 100_000_000)
                    waited += 1
                }
                if let changed = switchAnchor(), (recorder.latestFrameDate ?? .distantPast) < changed {
                    // No new pixels since the switch. If ScreenCaptureKit is still sending
                    // "unchanged" notices, the screen really is static and what we hold is
                    // current; if it sent nothing at all, capture has stalled: do not trust it.
                    if (recorder.latestStreamSignalDate ?? .distantPast) < changed {
                        stalledSwitchRetries += 1
                        if stalledSwitchRetries > 3 {
                            stopReason = "Screen capture stopped updating, so I stopped."
                            interrupt()
                            break
                        }
                        frontDroppedAt = Date()
                        continue
                    }
                }
                stalledSwitchRetries = 0
                frontHandledAt = frontChangedAt ?? frontHandledAt
                if interrupted { break }
                plannedFront = NSWorkspace.shared.frontmostApplication?.processIdentifier; plannedAt = Date(); plannedInterruptions = recorder.interruptionCount
            }
            if !recorder.isCaptureAlive {
                stopReason = "Screen capture stopped, so I stopped. Check Screen Recording, then try again."
                interrupt()
                break
            }
            let clip: Data
            do {
                clip = try await recorder.captureClip()
                plannedChanges = recorder.snapshotChangeCount
                capturePlanInvalid = false   // this plan comes from the restarted stream
                clipFailures = 0
            } catch {
                print("skydive: clip failed — \(error)")
                clipFailures += 1
                // Capture that never yields a usable clip must end the run, not spin.
                if clipFailures >= 6 {
                    stopReason = "I can’t get a usable view of the screen, so I stopped. Check Screen Recording, then try again."
                    interrupt()
                    break
                }
                try? await Task.sleep(nanoseconds: 500_000_000)
                continue
            }
            // A kill switch that arrived while the clip was encoding has
            // nothing to cancel yet; without this check the loop would send a
            // fresh request and wait on it.
            if interrupted { break }
            if epoch != planEpoch || Date() < pausedUntil { continue }
            // The shared settings may have moved (another running copy) during the waits and
            // the encode above: check right before the clip leaves this Mac.
            if settingsDrifted() { break }

            let request = Task<AgentResponse, Error> {
                try await client.send(videoBase64: clip.base64EncodedString()) { seconds, tokens in
                    Task { @MainActor in
                        let tokenText = tokens.map { "\($0) tok" } ?? "tok n/a"
                        // Kept so the per-step redraw does not immediately
                        // overwrite the latency line with the thought.
                        self.latencyTelemetry = String(format: "%.1fs • %@", seconds, tokenText)
                        self.present(status: self.lastStatus, points: [],
                                     telemetry: self.latencyTelemetry ?? "")
                    }
                }
            }
            currentRequest = request

            let response: AgentResponse
            do {
                let raw = try await request.value
                // First try runs as sent; only the very same scroll sent again is a wrong-way loop.
                let rawScroll = Self.scrollSignature(raw.actions)
                let sameAgain = rawScroll != nil && rawScroll == lastRawScrollSignature
                lastRawScrollSignature = rawScroll
                let adjusted = sameAgain ? raw.withScrollSignFromWords() : (response: raw, fixed: 0, note: "")
                if adjusted.fixed > 0 { ActionLog.note("SCROLL_SIGN: flipped \(adjusted.fixed) scroll(s) to match what the model said (\(adjusted.note))") }
                response = adjusted.response
            } catch is CancellationError {
                currentRequest = nil
                continue
            } catch {
                currentRequest = nil
                if interrupted { continue }
                print("skydive: request failed — \(error)")
                failedRequests += 1
                if panelMode && failedRequests >= 3 {
                    let host = config.endpoint.host() ?? "the server"
                    let detail = "\(error)"
                    // "request to …" means the connection itself failed; anything
                    // else came from a server that answered.
                    let message = detail.hasPrefix("request to")
                        ? "I can’t reach the model server at \(host). Check that it’s running, then try again."
                        : detail.contains("did not return the JSON schema")
                        ? "I couldn’t get a clear answer from the model. Tell me what to do on your screen and try again."
                        : "The model server at \(host) answered with an error: \(detail.prefix(140)). Check the model name and API key in Settings."
                    finish(status: "need_input", message: message)
                    return
                }
                present(status: "starting", points: [], telemetry: "", message: "Reconnecting to the model server…")
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                continue
            }
            currentRequest = nil
            if interrupted { continue }
            // The user took over while this was being planned: it describes a
            // screen that may be gone. Tell the model, then plan again fresh.
            if epoch != planEpoch {
                client.injectUserText("(The user took control of the Mac. Ignore your last plan and plan again from the new screen.)")
                continue
            }
            failedRequests = 0

            lastStatus = response.status.rawValue
            present(status: response.status.rawValue,
                    points: response.actions.compactMap { $0.point2D },
                    telemetry: latencyTelemetry ?? "",
                    message: response.shown)
            print("[\(response.status.rawValue)] \(response.thought)")
            ActionLog.note("MODEL \(response.status.rawValue) says=\"\(response.shown)\" thought=\"\(response.thought)\" actions=\(response.actions.map { $0.kind.rawValue }.joined(separator: ","))")

            switch response.status {
            case .done:
                // The model sometimes calls a goal done from its own plan rather than from
                // what the screen shows (typed into the wrong tab, autocorrected text).
                // After acting, ask once for a look at the latest frames before accepting.
                if ranBatches > 0 && !doneChecked {
                    doneChecked = true
                    ActionLog.note("VERIFY: done after \(ranBatches) batches, asking for a check")
                    client.injectUserText("(Before finishing: look at the newest frames and check that the goal is really visible on screen, for example the right page or the exact text. If it is, answer done again. If not, keep going or return need_input.)")
                    continue
                }
                print("skydive: goal reported done.")
                finish(status: "done", message: response.shown)
                return
            case .needInput:
                print("skydive: blocked on user input — stopping. Re-run with more context in --goal.")
                finish(status: "need_input", message: response.shown)
                return
            case .acting:
                // The user grabbed the mouse while this answer was in flight:
                // drop it and re-plan from fresh video once they let go.
                if Date() < pausedUntil { continue }
                // Seconds may have passed since the last check (model reply,
                // countdown): re-validate right before acting.
                // Also: if another app came to the front while the model thought (a
                // dialog, a notification), or capture died, the plan is stale.
                if killSwitchLost() || interrupted { break }
                if liveActionBlocked() { if interrupted { break }; continue }
                // Counted only for batches that will really run (after the checks above). The model sometimes cannot tell that a click worked and plans the very same
                // click again and again (the target ring then flashes in place). Let a retry
                // or two through, then refuse and tell it to move on; after six, ask the user.
                if let signature = Self.repeatSignature(response.actions) {
                    if signature == lastActionSignature { repeatedActionCount += 1 }
                    else { lastActionSignature = signature; repeatedActionCount = 1 }
                } else {
                    lastActionSignature = nil; repeatedActionCount = 0
                }
                // Scrolling is exempt from the guard above (long pages need many scrolls), but the
                // same scroll again and again with nothing changing is a stuck run: the model once
                // sent "-5" (up) 80 times while saying "scroll down" on a page that never moved.
                if let scroll = Self.scrollSignature(response.actions) {
                    if scroll == lastScrollSignature { repeatedScrollCount += 1 }
                    else { lastScrollSignature = scroll; repeatedScrollCount = 1 }
                } else {
                    lastScrollSignature = nil; repeatedScrollCount = 0
                }
                if repeatedScrollCount >= 8 {
                    finish(status: "need_input",
                           message: "Scrolling is not moving the page. Tell me what to do next.")
                    return
                }
                if repeatedScrollCount >= 5 {
                    ActionLog.note("REPEAT_SCROLL x\(repeatedScrollCount): same scroll again, not run")
                    client.injectUserText("(You have sent the same scroll \(repeatedScrollCount) times in a row, so it was not run again (if it was moving the page, scroll a different amount). The page may not be moving. Positive amounts scroll DOWN and negative amounts scroll UP. Try something else: click the Next or Continue button, click inside the content first, press space or end, or return need_input.)")
                    continue
                }
                if repeatedActionCount >= 6 {
                    finish(status: "need_input",
                           message: "I keep repeating the same step and nothing changes. Tell me what to do next.")
                    return
                }
                if repeatedActionCount >= 3 {
                    ActionLog.note("REPEAT x\(repeatedActionCount): same actions again, not run")
                    client.injectUserText("(You have sent the exact same actions \(repeatedActionCount) times in a row, so they were not run again. If the clip shows they worked, take the NEXT step toward the goal. If they did not work, try something different, or return need_input.)")
                    continue
                }
                // A run that keeps acting without finishing is fighting something it cannot
                // fix (autocorrect, a dialog). Typing the same text again and again, or a
                // very long run, ends with a question to the user instead of 100 actions.
                ranBatches += 1
                // Each distinct text counts once per batch, and only real words (3+ characters):
                // "1+1+1+1" or four "0" fields are normal.
                for t in Set(response.actions.filter { $0.kind == .type }.map { ($0.text ?? "").lowercased() }) where t.count >= 3 {
                    typedAt[t, default: []].append(ranBatches)
                }
                // The same text typed four times is a loop, but over a long task (many forms, many
                // courses) a word is legitimately typed again: only count the last 40 batches (a
                // sliding window, so a slow loop that retypes it every dozen batches is still caught).
                for key in Array(typedAt.keys) {
                    typedAt[key] = typedAt[key]?.filter { $0 > ranBatches - Self.typedWindow }
                    if typedAt[key]?.isEmpty == true { typedAt[key] = nil }
                }
                let typedRepeats = typedAt.values.map(\.count).max() ?? 0
                if typedRepeats >= 4 {
                    ActionLog.note("NO_PROGRESS: \(ranBatches) batches, typed repeats \(typedRepeats)")
                    finish(status: "need_input",
                           message: "I am going around in circles on this step. Tell me what to do next.")
                    return
                }
                if ranBatches > Self.maxBatchesPerRun {
                    ActionLog.note("BATCH_CAP: \(ranBatches) batches")
                    finish(status: "need_input",
                           message: "I have been at this for a long time and stopped. Tell me whether to keep going.")
                    return
                }
                // The batch runs as its own task so the kill switch can cancel
                // it mid-action instead of only between actions.
                let windowBefore: ActionExecutor.FrontWindowID? = config.live
                    ? await Task.detached { ActionExecutor.frontWindowID() }.value : nil
                // That await is a suspension point: a steering message or takeover that arrived during
                // it supersedes this plan, so drop it like the checks above do.
                if epoch != planEpoch || interrupted { continue }
                let actions = Task { await executor.execute(response.actions) }
                currentActions = actions
                await actions.value
                if let text = executor.takeCaseFixedText(), !actions.isCancelled, !interrupted {
                    client.injectUserText("(The app changed the capitalization of what was typed and I restored exactly \"\(text.prefix(60))\". The text is already in place: do not retype it or create another note or document.)")
                }
                // A window switched to on another display is pulled onto the main one. A switch (Window
                // menu, Dock, cmd+tab) can take a moment to take effect, so look once right away and
                // again after the settle pause; only a batch that really moved something pays extra.
                var movedWindow = false
                if config.live, !actions.isCancelled, !interrupted {
                    movedWindow = await Task.detached { ActionExecutor.bringFrontWindowToMainDisplay(ifChangedFrom: windowBefore) }.value
                }
                // Let the screen show the result before the next clip is cut. Planning from
                // a frame taken just before the app redrew made the model repeat clicks it
                // thought had not worked (a second new note, a second window).
                if !actions.isCancelled, !interrupted { try? await Task.sleep(nanoseconds: 500_000_000) }
                if config.live, !movedWindow, !actions.isCancelled, !interrupted {
                    movedWindow = await Task.detached { ActionExecutor.bringFrontWindowToMainDisplay(ifChangedFrom: windowBefore) }.value
                    if movedWindow, !interrupted { try? await Task.sleep(nanoseconds: 300_000_000) }
                } else if movedWindow, !actions.isCancelled, !interrupted {
                    try? await Task.sleep(nanoseconds: 150_000_000)
                }
                if let app = executor.takeOpenedApp(), !actions.isCancelled, !interrupted {
                    ActionLog.note("OPEN_APP_OK \"\(app)\" is now the front app")
                    client.injectUserText("(open_app worked: \(app) is now the front app. Do not click the Dock and do not open extra windows; look at the next clip.)")
                }
                currentActions = nil
            }
        }

        if let why = stopReason {
            stopReason = nil
            conclude(status: 1, hudStatus: "need_input", message: why)
            return
        }
        finish(status: "done", message: "Stopped.")
    }

    /// Why the loop ended on its own; shown instead of a plain "Stopped.".
    private var stopReason: String?

    /// True (and the run is ended with an explanation) when a live run has
    /// lost its Esc-twice stop.
    private func killSwitchLost() -> Bool {
        guard config.live else { return false }
        if !AXIsProcessTrusted() {
            // Accessibility was revoked mid-run: the agent can no longer act.
            stopReason = "Accessibility was turned off, so I stopped."
            interrupt()
            return true
        }
        guard !killSwitchHealthy else { return false }
        // Secure Input (a password field, Secure Keyboard Entry, the login window) hides keys from
        // every listener, so Esc ×2 cannot work. The owner chose to keep running anyway. The panel
        // itself is click-through during a live run, so to stop: the menu bar item (Stop/Pause/Quit),
        // the fn shortcut (a modifier event, which Secure Input does not hide), or Force Quit.
        if IsSecureEventInputEnabled() { return false }
        stopReason = "Esc ×2 stopped working, so I stopped. Allow Input Monitoring, then try again."
        interrupt()
        return true
    }

    private var lastStatus = "acting"
    private var failedRequests = 0
    /// Bumped whenever the user takes over; a reply planned before that is dropped.
    private var planEpoch = 0
    private var menuTracking = false
    /// Any ordinary window of ours (Settings, About) is on screen; the model cannot see it.
    private var ownNormalWindowOpen: Bool {
        NSApp.windows.contains { $0.isVisible && $0.level == .normal && $0.canBecomeKey }
    }
    private var observedLive = Settings.shared.live
    /// False from submit until the new session's conversation is seeded.
    private var sessionReady = false
    private var pendingSteering: [String] = []
    /// Preview or live as it was when the goal was submitted; never upgraded later.
    private var submittedLive = false
    private var submittedEndpoint: URL?
    private var observedEndpoint: URL? = Settings.shared.endpointURL
    private var plannedFront: pid_t?
    private var plannedAt = Date.distantPast
    private var plannedInterruptions = 0
    private var clipFailures = 0
    private var verifyingServer = false
    private var verifyGeneration = 0
    /// Capture restarts after a long silence: bounded per session.
    private var restartingCapture = false
    private var restartTask: Task<Void, Never>?
    private var capturePlanInvalid = false
    private var captureRestarts = 0
    /// Consecutive plans refused because the screen changed under them.
    private var staleReplans = 0
    /// recorder.significantChangeCount when the plan's clip was captured.
    private var plannedChanges = 0
    /// When a batch was dropped because another app came to the front: planning must
    /// wait for frames of the new screen before it trusts the new front app.
    private var frontDroppedAt: Date?
    private var frontHandledAt = Date.distantPast
    private var stalledSwitchRetries = 0
    /// Last time any app was activated (frontmost app changed).
    private var frontChangedAt: Date?
    /// Held Command/Control/Option/Shift would change what the agent's clicks and keys mean.
    private var modifiersHeld: Bool {
        !NSEvent.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty
    }
    private var recorderStop: Task<Void, Never>?

    /// Wires the "about to do something irreversible" countdown into the executor.
    /// Checked before the batch and before every live action: the plan is only valid
    /// while the kill switch works, the screen it was made from is still being
    /// captured, and the same app is still in front.
    /// The shared preferences moved under a running session (another running copy
    /// turned live off or changed the server): this session was started for the old ones.
    private func settingsDrifted() -> Bool {
        guard panelMode, running, sessionReady else { return false }
        let changed = (config.live && !Settings.shared.live)
            || Settings.shared.endpointURL != config.endpoint
            || Settings.shared.endpointProblem != nil
            || !Settings.shared.endpointConfirmed   // another copy's failed test revoked approval
            || Settings.shared.apiKey.trimmingCharacters(in: .whitespacesAndNewlines) != (config.apiKey ?? "")
        guard changed else { return false }
        stopReason = "The settings changed elsewhere, so I stopped. Start the task again."
        interrupt()
        return true
    }

    /// Live actions need evidence that the screen is still being captured: some frame or
    /// "unchanged" notice from ScreenCaptureKit within the last few seconds.
    /// ScreenCaptureKit sends nothing while a screen is static, so silence alone cannot tell a
    /// stalled stream from a quiet page. After a long silence the capture is restarted (a live
    /// stream delivers a frame at once) and the plan is dropped; only repeated restarts stop the run.
    /// `at` is when the plan being acted on was made: silence that only began while the model
    /// was thinking (a slow reply on a static screen) is not a stall of that plan.
    private func captureStalled(at reference: Date = Date()) -> Bool {
        guard config.live, sessionReady, !restartingCapture else { return false }
        let last = [recorder.latestFrameDate, recorder.latestStreamSignalDate].compactMap { $0 }.max()
        guard let last, reference.timeIntervalSince(last) > 30 else { return false }
        captureRestarts += 1
        if captureRestarts > 3 {
            stopReason = "I stopped seeing your screen, so I stopped. Check Screen Recording, then try again."
            interrupt()
            return true
        }
        restartingCapture = true
        capturePlanInvalid = true
        client.injectUserText("(Screen capture was restarted, so your remaining actions were not run. Plan again from the new screen.)")
        let restartedAt = Date()
        restartTask = Task { @MainActor in
            await recorder.stop()
            var failed = false
            do { try await recorder.start() } catch { failed = true }
            restartingCapture = false
            // The session may have ended meanwhile: its teardown waits for this task and then
            // stops capture, so a late start can never leave the screen being recorded.
            guard running, !interrupted else { return }
            if failed {
                stopReason = "I can’t see your screen any more, so I stopped. Check Screen Recording, then try again."
                interrupt()
                return
            }
            // A restart that brings a frame back means capture was healthy (a static screen):
            // it must not count towards the limit.
            for _ in 0..<30 where running && !interrupted {
                let seen = [recorder.latestFrameDate, recorder.latestStreamSignalDate].compactMap { $0 }.max()
                if let seen, seen >= restartedAt { captureRestarts = 0; return }
                try? await Task.sleep(nanoseconds: 100_000_000)
            }
        }
        return true
    }

    private func liveActionBlocked() -> Bool {
        if killSwitchLost() { return true }
        if settingsDrifted() { return true }
        if userPaused { return true }
        if captureStalled(at: plannedAt) || restartingCapture || capturePlanInvalid { return true }
        if config.live && recorder.interruptionCount != plannedInterruptions {
            // Capture was interrupted (locked, asleep, blank) after this plan began.
            client.injectUserText("(The screen was interrupted, so your remaining actions were not run. Plan again from the new screen.)")
            plannedInterruptions = recorder.interruptionCount
            return true
        }
        if config.live && !recorder.isCaptureAlive {
            stopReason = "Screen capture stopped, so I stopped. Check Screen Recording, then try again."
            interrupt()
            return true
        }
        // Live actions need a known target: an unidentifiable front app is a stale plan.
        if config.live && (plannedFront == nil || NSWorkspace.shared.frontmostApplication == nil) { return true }
        // An app that took focus and gave it back (a transient window) also ends the plan.
        if config.live, (frontChangedAt ?? .distantPast) > plannedAt {
            client.injectUserText("(Another app came to the front, so your remaining actions were not run. Plan again from the new screen.)")
            frontDroppedAt = Date()
            return true
        }
        if config.live, let planned = plannedFront,
           NSWorkspace.shared.frontmostApplication?.processIdentifier != planned {
            // The model's history already lists these actions as sent: say they were not run.
            client.injectUserText("(Another app came to the front, so your remaining actions were not run. Plan again from the new screen.)")
            frontDroppedAt = Date()
            return true
        }
        return false
    }

    private func installConfirmHandler() {
        executor.mayContinue = { [weak self] followsOwnInput, afterConfirm, point in
            await MainActor.run {
                guard let self, !self.liveActionBlocked() else { return false }
                // Later actions follow the agent's own earlier ones, which change the screen
                // on purpose: re-baseline there. The first action (and the check after a
                // countdown) must still match the screen the plan was made from.
                if followsOwnInput && !afterConfirm { self.plannedChanges = self.recorder.significantChangeCount }
                // A first action (or one after a passive wait) must still match the screen the
                // plan was made from: a page that finished loading or a dialog is a new target.
                // A click is judged by the screen around its target, so unrelated motion elsewhere
                // (a scrolling terminal, a video) cannot stop the agent. Actions with no target
                // point (typing, keys, scrolling) still use the whole-screen count.
                let screenChanged: Bool
                if let point, point.count == 2 { screenChanged = self.recorder.targetChanged(around: point) }
                else { screenChanged = self.recorder.significantChangeCount != self.plannedChanges }
                if self.config.live && (!followsOwnInput || afterConfirm) && screenChanged {
                    self.client.injectUserText("(The screen changed while you were planning, so your remaining actions were not run. Plan again from the new screen.)")
                    self.staleReplans += 1
                    if self.staleReplans >= 3 {
                        self.stopReason = "The screen keeps changing, so I stopped rather than act on a moving target. Try again when it settles."
                        self.interrupt()
                    }
                    return false
                }
                self.staleReplans = 0
                return true
            }
        }
        // The agent's own cursor follows the clicks as they happen, never the plan.
        executor.pointerHandler = { [weak self] point in
            Task { @MainActor in self?.hud.moveCursor(toNormalized: [point], ripples: true) }
        }
        executor.confirmHandler = { [weak self] reason in
            guard let self else { return true }
            return await self.confirmCountdown(reason)
        }
    }

    /// A three-second heads-up before a send/delete/buy/post. Esc twice, the
    /// stop button, the shortcut, or touching the mouse cancels it.
    private func confirmCountdown(_ reason: String) async -> Bool {
        // The model's text is bounded and flattened so the timer and the way to
        // cancel are always visible after it.
        countdownActive = true
        defer { countdownActive = false }
        let clean = String(reason.replacingOccurrences(of: "\n", with: " ").prefix(70))
        // The step was planned for this app: if another one comes to the front
        // while the countdown runs (⌘Tab, a click), the answer no longer applies.
        // The app that was in front when the screen was captured for this plan,
        // not when the reply came back.
        let frontAtStart = plannedFront
        // The screen the step was planned on must still be the screen at the end:
        // a page that finished loading or a dialog in the same app is a different target.
        if config.live && (frontAtStart == nil || NSWorkspace.shared.frontmostApplication == nil) { return false }
        for remaining in stride(from: 3, through: 1, by: -1) {
            present(status: "need_input", points: [], telemetry: "",
                    message: "About to \(clean.prefix(1).lowercased() + clean.dropFirst()) in \(remaining)… move the mouse or press Esc twice to cancel.",
                    seconds: 1.3)
            for _ in 0..<4 {
                try? await Task.sleep(nanoseconds: 250_000_000)
                // The user took over during the countdown: that is a "no", and
                // retrying the same step would ignore it. End the task.
                if running && !interrupted && Date() < pausedUntil {
                    interrupt()
                    return false
                }
                if interrupted || !running || Task.isCancelled { return false }
                if let frontAtStart, NSWorkspace.shared.frontmostApplication?.processIdentifier != frontAtStart {
                    interrupt()
                    return false
                }
                if recorder.significantChangeCount != plannedChanges {
                    client.injectUserText("(The screen changed while waiting for confirmation, so the step was not run. Plan again from the new screen.)")
                    return false
                }
            }
        }
        if killSwitchLost() { return false }
        present(status: "acting", points: [], telemetry: "", message: reason)
        return true
    }
    private let setupWindow = SetupWindow()
    private let hotkeys = HotkeyMonitor()
    private var permissionTimer: Timer?

    // MARK: Panel mode (Skydive-style app)

    /// Ctrl+Space, the same shortcut Skydive uses.
    nonisolated static func isHotkey(_ event: NSEvent) -> Bool {
        event.keyCode == 49
            && event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .control
    }

    private func setUpPanelMode() {
        let panel = ControlPanel(live: config.live)
        panel.onSubmit = { [weak self] text in self?.submit(text) }
        panel.onDismiss = { [weak self] in
            // Closing the panel withdraws a goal that is still waiting on the server check.
            if self?.verifyingServer == true { self?.verifyGeneration += 1 }
        }
        panel.onStop = { [weak self] in self?.interrupt() }
        panel.onPause = { [weak self] in self?.togglePause() }
        panel.onMic = { [weak self] on in
            if on { self?.voice?.start() } else { self?.voice?.stop() }
        }
        self.panel = panel
        // Every way of quitting (⌘Q, menu bar, relaunch) saves a pending API key.
        NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification,
                                               object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { Settings.shared.persistAPIKey() }
            H264ClipEncoder.removeOwnInFlightClips()   // ⌘Q or any normal exit mid-encode
        }
        hud.usePanel(bottomY: panel.pillBottomY, centerX: panel.pillCenterX)
        panel.onMoved = { [weak self, weak panel] in
            guard let self, let panel else { return }
            if !self.running { self.hud.usePanel(bottomY: panel.pillBottomY, centerX: panel.pillCenterX) }   // the HUD stays on the screen the run watches
            self.replyBubble.place(pill: panel.pillFrame, area: panel.pillArea)
        }
        panel.onVisibilityChange = { [weak self, weak panel] visible in
            guard let self, let panel else { return }
            self.replyBubble.setPanelVisible(visible, pill: panel.pillFrame, area: panel.pillArea)
        }
        // ⌘H hides the whole app without going through the panel's hide():
        // stop listening there too, so no unseen recording continues.
        NotificationCenter.default.addObserver(forName: NSApplication.didHideNotification,
                                               object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.voice?.stop()
                self?.panel?.setMic(false)
                if self?.verifyingServer == true { self?.verifyGeneration += 1 }
                // Hidden means the HUD and the countdown are hidden too: a
                // running task must not keep acting where nobody can see it.
                if let self, self.running {
                    self.stopReason = "Qwen Skydive was hidden, so I stopped. Start the task again."
                    self.interrupt()
                }
            }
        }
        // An open menu (the status item's) keeps a live run paused until it closes.
        NotificationCenter.default.addObserver(forName: NSMenu.didBeginTrackingNotification,
                                               object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.menuTracking = true
                // Opening a menu (even by keyboard) is the user taking control:
                // drop the plan and the running batch now.
                self?.userTookOver(isMove: false, at: nil)
            }
        }
        NotificationCenter.default.addObserver(forName: NSMenu.didEndTrackingNotification,
                                               object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.menuTracking = false
            }
        }
        // Displays plugged in/out or resized: keep the panel and the
        // countdown bubble on the primary display, where actions happen.
        NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification,
                                               object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, let panel = self.panel else { return }
                // The model saw the old primary display; actions would land on
                // a different one. End a live run instead of guessing.
                if self.running, self.mainDisplayChanged() {
                    ActionLog.note("DISPLAY changed: the watched display's id/bounds differ from the run's start")
                    self.stopReason = "The display changed, so I stopped. Start the task again."
                    self.interrupt()
                }
                panel.repositionOnPrimary()
                self.hud.refreshScreen()
                self.hud.usePanel(bottomY: panel.pillBottomY, centerX: panel.pillCenterX)
                self.replyBubble.place(pill: panel.pillFrame, area: panel.pillArea)
            }
        }

        // Menu bar item: show the panel, stop the agent, quit.
        let actions = MenuActions()
        actions.show = { [weak self] in self?.panel?.show() }
        reopenDelegate.onReopen = { [weak self] in self?.panel?.show() }
        actions.stop = { [weak self] in self?.interrupt() }
        actions.pause = { [weak self] in self?.togglePause() }
        actions.settings = { [weak self] in self?.showSetup(firstRun: false) }
        actions.quit = { [weak self] in
            self?.interrupt()
            Settings.shared.persistAPIKey()
            H264ClipEncoder.removeOwnInFlightClips()   // a clip being encoded right now
            exit(0)
        }
        menuActions = actions
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        item.button?.image = NSImage(systemSymbolName: "paperplane.fill", accessibilityDescription: "Skydive")
        let menu = NSMenu()
        menu.addItem(actions.item("Show Skydive", #selector(MenuActions.doShow)))
        let pauseItem = actions.item("Pause", #selector(MenuActions.doPause))
        pauseMenuItem = pauseItem
        menu.addItem(pauseItem)
        menu.addItem(actions.item("Stop", #selector(MenuActions.doStop)))
        menu.addItem(.separator())
        menu.addItem(actions.item("Settings…", #selector(MenuActions.doSettings)))
        menu.addItem(actions.item("Quit", #selector(MenuActions.doQuit)))
        item.menu = menu
        statusItem = item

        // Shortcut (fn / ⌘Space / ⌃Space) shows the panel, or stops a running
        // session. Permissions can arrive at any time, so keep retrying quietly.
        hotkeys.choice = Settings.shared.hotkey
        hotkeys.onTrigger = { [weak self] in self?.hotkey() }
        installTakeoverMonitor()
        NotificationCenter.default.addObserver(forName: Settings.changed, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.hotkeys.choice = Settings.shared.hotkey
                // Turning live off must stop a live run, not just relabel it.
                if self.running && self.config.live && !Settings.shared.live { self.interrupt() }
                // Screen clips must never keep flowing to a server the user just
                // replaced: a changed address or key ends the run.
                if self.running && self.sessionReady,
                   Settings.shared.endpointProblem != nil
                    || !Settings.shared.endpointConfirmed
                    || Settings.shared.endpointURL != self.config.endpoint
                    || (Settings.shared.apiKey.trimmingCharacters(in: .whitespacesAndNewlines)) != (self.config.apiKey ?? "") {
                    self.stopReason = "The server settings changed, so I stopped. Start the task again."
                    self.interrupt()
                }
                // Switching preview/live while the mic is listening idle would let a
                // phrase spoken under the old mode start a task under the new one.
                if !self.running && Settings.shared.live != self.observedLive {
                    self.voice?.stop()
                    self.panel?.setMic(false)
                    // A task typed under the old mode must not run under the new one.
                    self.panel?.clearDraft()
                }
                // A phrase spoken for the old server must not start work on a new one.
                if !self.running && Settings.shared.endpointURL != self.observedEndpoint {
                    self.voice?.stop()
                    self.panel?.setMic(false)
                    self.panel?.clearDraft()
                }
                self.observedEndpoint = Settings.shared.endpointURL
                self.observedLive = Settings.shared.live
                self.panel?.setLive(self.running ? self.config.live : Settings.shared.live)
            }
        }
        let timer = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.retryPermissionDependentParts() }
        }
        permissionTimer = timer
        retryPermissionDependentParts()
        if !Settings.shared.setupDone || !Permission.allRequiredGranted {
            showSetup(firstRun: !Settings.shared.setupDone)
        }

        panel.showQuietly()
        print("skydive: panel ready — type or talk a task. \(Settings.shared.hotkey.label) shows/hides it, Esc twice stops.")
    }

    private var menuActions: MenuActions?

    private func stopLiveRunForSettings() {
        if running && config.live { interrupt() }
    }

    private func showSetup(firstRun: Bool, pane: Pane? = nil) {
        // The model cannot see this app's windows, so the agent must never be
        // able to click while Settings is open.
        if running && config.live { interrupt() }
        setupWindow.show(firstRun: firstRun, pane: pane)
    }

    /// Starts whatever was waiting on a permission: the Esc×2 stop and the
    /// shortcut. Cheap to call repeatedly.
    private func retryPermissionDependentParts() {
        if !killSwitchOn, CGPreflightListenEventAccess() { killSwitchOn = monitor.start() }
        // A tap that was installed and later died (permission revoked and granted again)
        // must be rebuilt, but never under a run in progress.
        if killSwitchOn, !running, !monitor.isTapEnabled, CGPreflightListenEventAccess() {
            monitor.stop()
            killSwitchOn = monitor.start()
        }
        hotkeys.start()
    }

    private func hotkey() {
        if running { interrupt() } else { panel?.toggle() }
    }

    /// Typed or spoken text from the panel: starts a session when idle,
    /// steers the running one otherwise.
    private func submit(_ text: String) {
        let wasRunning = running
        submitChecked(text)
        // A task refused before it started (setup missing, Settings open…) must
        // not leave the mic listening, or later chatter could start one.
        if !wasRunning && !running { voice?.stop(); panel?.setMic(false) }
    }

    private func submitChecked(_ text: String) {
        if running { injectSteering(text); return }
        replyBubble.dismiss()   // a new task: the last reply is done with
        guard panelMode else { return }
        // Any rejection below gives the typed task back instead of losing it.
        var started = false
        defer { if !started && !running { panel?.restoreDraft(text) } }
        // The panel shows the mode last announced in this copy. If the shared setting moved
        // since (another running copy), the user has not seen what they are about to run.
        if Settings.shared.endpointURL != observedEndpoint {
            // Another running copy moved the shared server address: what is typed here
            // was written for the server this panel last showed.
            observedEndpoint = Settings.shared.endpointURL
            panel?.restoreDraft(text)
            panel?.show()
            present(status: "need_input", points: [], telemetry: "",
                    message: "The server address was changed elsewhere. Check Settings → Model, then press Return again.",
                    seconds: 6)
            return
        }
        if Settings.shared.live != observedLive {
            observedLive = Settings.shared.live
            panel?.setLive(observedLive)
            panel?.restoreDraft(text)   // the field was emptied on submit: give the task back
            panel?.show()               // and focus the field, or Return would go to the app in front
            present(status: "need_input", points: [], telemetry: "",
                    message: observedLive ? "Live mode was turned on elsewhere. Press Return again to let me act."
                                          : "Live mode was turned off elsewhere. Press Return again to run in preview.",
                    seconds: 6)
            return
        }
        if let problem = Settings.shared.endpointProblem {
            present(status: "need_input", points: [], telemetry: "", message: problem, seconds: 6)
            showSetup(firstRun: false, pane: .model)
            return
        }
        if !Settings.shared.endpointConfirmed {
            // Check the server for the user (the same request as Test connection, no screen
            // content), then carry on with their goal; only a real problem opens Settings.
            if verifyingServer {
                // The goal already waiting keeps its place; a second phrase must not replace it.
                started = true   // keep the defer from overwriting the field with a spoken second phrase
                // A typed second Return empties the field first: give that text back, so the
                // user's latest words are never lost (a non-empty field is left alone).
                if panel?.draft.isEmpty ?? true { panel?.restoreDraft(text) }
                present(status: "starting", points: [], telemetry: "", message: "Still checking the model server…", seconds: 3)
                return
            }
            verifyingServer = true
            let generation = verifyGeneration
            let liveAtStart = Settings.shared.live
            present(status: "starting", points: [], telemetry: "", message: "Checking the model server…", seconds: 6)
            Task { @MainActor in
                let problem = await Settings.shared.verifyServer()
                verifyingServer = false
                // Stopped (Esc twice, Stop) while checking: the goal is dropped, its text kept.
                if generation != verifyGeneration {
                    if panel?.draft.isEmpty ?? true { panel?.restoreDraft(text) }
                    present(status: "need_input", points: [], telemetry: "", message: "Stopped.", seconds: 3)
                    return
                }
                if let problem {
                    // The field already holds the task (the user's edits, if any, are theirs to keep).
                    present(status: "need_input", points: [], telemetry: "", message: problem, seconds: 8)
                    showSetup(firstRun: false, pane: .model)
                } else if !running {
                    observedEndpoint = Settings.shared.endpointURL
                    let now = panel?.draft ?? text
                    if now.isEmpty {
                        replyBubble.dismiss()   // the "checking" note has nothing to replace it
                        return   // the user cleared the field while it was checking: the goal is withdrawn
                    } else if now != text {
                        // The user kept typing during the check: their newer text is not what was checked.
                        present(status: "need_input", points: [], telemetry: "",
                                message: "Server confirmed. Press Return to run your edited task.", seconds: 6)
                    } else if Settings.shared.live != liveAtStart {
                        observedLive = Settings.shared.live
                        panel?.setLive(observedLive)
                        panel?.restoreDraft(text)
                        panel?.show()
                        present(status: "need_input", points: [], telemetry: "",
                                message: observedLive ? "Live mode was turned on elsewhere. Press Return again to let me act."
                                                      : "Live mode was turned off elsewhere. Press Return again to run in preview.",
                                seconds: 6)
                    } else {
                        panel?.clearDraft()   // the task is going ahead: the field was holding it meanwhile
                        submitChecked(text)
                    }
                }
            }
            return
        }
        if Settings.shared.live && (setupWindow.isOpen || ownNormalWindowOpen) {
            present(status: "need_input", points: [], telemetry: "",
                    message: "Close Settings first, then I can act on your screen.", seconds: 6)
            return
        }
        if Settings.shared.live && !AXIsProcessTrusted() {
            present(status: "need_input", points: [], telemetry: "",
                    message: "Allow Accessibility first so I can click and type for you.", seconds: 6)
            Permission.accessibility.request()
            showSetup(firstRun: false)
            return
        }
        if Settings.shared.live && !killSwitchHealthy && !IsSecureEventInputEnabled() {
            present(status: "need_input", points: [], telemetry: "",
                    message: "Allow Input Monitoring first so Esc twice can always stop me.", seconds: 6)
            Permission.inputMonitoring.request()
            showSetup(firstRun: false)
            return
        }
        started = true
        ActionLog.note("GOAL \"\(text)\" \(Settings.shared.live ? "LIVE" : "preview") front=\(NSWorkspace.shared.frontmostApplication?.localizedName ?? "?")")
        currentGoal = text
        submittedLive = Settings.shared.live
        submittedEndpoint = Settings.shared.endpointURL
        DragHelper.shared.hide()   // the permission card must never sit under a running task
        stopReason = nil   // a reason left by an earlier session must not leak into this one
        frontDroppedAt = nil
        clipFailures = 0
        stalledSwitchRetries = 0
        staleReplans = 0
        captureRestarts = 0
        capturePlanInvalid = false
        userPaused = false
        lastActionSignature = nil
        repeatedActionCount = 0
        lastScrollSignature = nil; repeatedScrollCount = 0; lastRawScrollSignature = nil
        ranBatches = 0; doneChecked = false; typedAt = [:]
        runStartedAt = Date()
        let mainID = TargetDisplay.id
        runDisplay = (mainID, CGDisplayBounds(mainID))
        pauseMenuItem?.title = "Pause"
        panel?.setPaused(false)
        sessionReady = false
        pendingSteering = []
        // Set up front so a Stop pressed while the session is still starting
        // is kept, not wiped by the session's own initialisation.
        running = true
        interrupted = false
        panel?.setLive(Settings.shared.live)
        panel?.setRunning(true)
        sessionTask = Task { await runSession() }
    }

    private func heard(_ phrase: String, token: Int) {
        // A phrase from an earlier on/off cycle of the mic is stale.
        if let voice, voice.generationToken != token { return }
        // A phrase finished after the mic was switched off must be ignored.
        if panelMode, panel?.isMicOn != true || panel?.isVisible != true { return }
        if panelMode {
            submit(phrase)
            // Rejected before it started (setup missing, Settings open…): stop
            // listening so later chatter cannot start a task on its own.
            if !running { voice?.stop(); panel?.setMic(false) }
        } else { injectSteering(phrase) }
    }

    /// Moving the physical mouse takes control back from a live agent: the
    /// current batch is dropped and the agent resumes after 1.5 s of calm.
    private func installTakeoverMonitor() {
        let mask: NSEvent.EventTypeMask = [.mouseMoved, .leftMouseDragged, .rightMouseDragged,
                                           .scrollWheel, .leftMouseDown, .rightMouseDown,
                                           .otherMouseDown, .otherMouseDragged, .keyDown, .flagsChanged]
        if let monitor = NSEvent.addGlobalMonitorForEvents(matching: mask, handler: { [weak self] event in
            // Input the agent posted carries a marker; only real input counts.
            if SyntheticEvent.isOurs(event.cgEvent) { return }
            let isMove = event.type == .mouseMoved
            let at = event.cgEvent?.location
            Task { @MainActor in self?.userTookOver(isMove: isMove, at: at) }
        }) { eventMonitors.append(monitor) }
        // Global monitors never see events aimed at this app's own windows.
        if let local = NSEvent.addLocalMonitorForEvents(matching: mask, handler: { [weak self] event in
            if !SyntheticEvent.isOurs(event.cgEvent) {
                let isMove = event.type == .mouseMoved
                let at = event.cgEvent?.location
                Task { @MainActor in self?.userTookOver(isMove: isMove, at: at) }
            }
            return event
        }) { eventMonitors.append(local) }
    }

    /// The user's own mouse and keyboard never pause or cancel a task (owner, 2026-12-18): only
    /// Esc twice or Stop do. The one exception is the 3-second countdown before an irreversible
    /// step, where touching the mouse still cancels that single step.
    private var countdownActive = false

    /// Paused by the user's own button (panel or menu bar), never by their input: the plan in
    /// flight is dropped, nothing acts until Resume, and the model replans from the screen then.
    private var userPaused = false
    /// The main display as the run saw it. macOS posts "screen parameters changed" for many
    /// harmless reasons (a Space or full-screen switch, the Dock, display sleep), so a run
    /// stops only when the main display's identity or geometry really differs from this.
    private var runDisplay: (id: CGDirectDisplayID, bounds: CGRect)?
    private func mainDisplayChanged() -> Bool {
        guard let start = runDisplay else { return false }
        return CGDisplayIsActive(start.id) == 0 || CGDisplayBounds(start.id) != start.bounds
    }
    private var pauseMenuItem: NSMenuItem?
    private var lastActionSignature: String?
    private var repeatedActionCount = 0
    /// About 30 minutes at the usual three seconds a step: long multi-part tasks (courses, forms) finish.
    private static let maxBatchesPerRun = 600
    private var lastScrollSignature: String?
    private var lastRawScrollSignature: String?
    private var repeatedScrollCount = 0
    private var ranBatches = 0
    private var runStartedAt = Date()
    private var doneChecked = false
    /// Batch numbers at which each (3+ character) text was typed, kept for the last `typedWindow` batches.
    private var typedAt: [String: [Int]] = [:]
    private static let typedWindow = 40

    /// A fingerprint of a batch for the repeat guard; nil for batches that may legitimately
    /// repeat (scrolling, key presses, waiting) so only clicks and typing are counted.
    /// Non-nil for a batch made only of scrolls: kind and amounts, so the same scroll compares equal.
    private static func scrollSignature(_ actions: [AgentAction]) -> String? {
        guard !actions.isEmpty, actions.allSatisfy({ $0.kind == .scroll }) else { return nil }
        return actions.map { String($0.amount ?? 0) }.joined(separator: ";")
    }

    private static func repeatSignature(_ actions: [AgentAction]) -> String? {
        guard actions.contains(where: { [.click, .doubleClick, .rightClick, .type, .openApp].contains($0.kind) }),
              !actions.contains(where: { $0.kind == .scroll }) else { return nil }
        return actions.map { a in
            let pt = (a.point2D ?? []).map { String(Int(($0.isFinite ? min(max($0, 0), 1000) : 0) / 20)) }.joined(separator: ",")
            return "\(a.kind.rawValue)|\(pt)|\(a.text ?? "")|\(a.key ?? "")"
        }.joined(separator: ";")
    }

    func togglePause() {
        guard running, !interrupted else { return }
        userPaused.toggle()
        pauseMenuItem?.title = userPaused ? "Resume" : "Pause"
        panel?.setPaused(userPaused)
        if userPaused {
            planEpoch += 1
            currentRequest?.cancel(); currentRequest = nil
            currentActions?.cancel(); currentActions = nil
            executor.flushAndCancel(); executor.rearm()
            present(status: "paused", points: [], telemetry: "",
                    message: "Paused. Press Resume (menu bar or the play button) to continue.")
        } else {
            client.injectUserText("(The user paused you and has resumed. Plan again from the current screen.)")
            present(status: "starting", points: [], telemetry: "", message: "Resuming…")
        }
    }

    private func userTookOver(isMove: Bool, at location: CGPoint?) {
        guard running, !interrupted, config.live, countdownActive else { return }
        // A cursor warp posts no marked event; ignore the few ms around one.
        if isMove && executor.isOwnWarpMove(at: location) { return }
        let alreadyPaused = Date() < pausedUntil
        pausedUntil = Date().addingTimeInterval(1.5)
        guard !alreadyPaused else { return }
        planEpoch += 1
        let cutBatchShort = currentActions != nil
        currentRequest?.cancel()
        currentRequest = nil
        currentActions?.cancel()
        currentActions = nil
        executor.flushAndCancel()
        executor.rearm()
        if cutBatchShort {
            client.injectUserText("(The user took control mid-action: some of your last actions did not run. Plan again from the new screen.)")
        }
        print("skydive: you moved the mouse — paused; resuming when you stop.")
        present(status: "paused", points: [], telemetry: "",
                message: "You have control. I'll continue when you stop.")
    }

    /// Kill switch: cancels the in-flight request and flushes queued actions.
    func interrupt() {
        if panelMode && !running {
            voice?.stop()
            panel?.setMic(false)
            // Stop during "Checking the model server…" cancels the goal waiting on it.
            if verifyingServer { verifyGeneration += 1 }
            return
        }
        guard running, !interrupted else { return }
        interrupted = true
        // Stopping stops recording right now, not whenever the loop notices.
        if panelMode { voice?.stop(); panel?.setMic(false) }
        currentRequest?.cancel()
        currentRequest = nil
        currentActions?.cancel()
        currentActions = nil
        executor.flushAndCancel()
        hud.clear()
        print("skydive: interrupt — in-flight request cancelled, action queue flushed.")
        ActionLog.note("STOP (Esc twice, Stop, or shortcut) reason=\(stopReason ?? "user")")
    }

    /// Voice steering: a spoken phrase interrupts the current task and
    /// becomes the next instruction, rather than being queued behind it.
    func injectSteering(_ phrase: String) {
        guard running, !interrupted else { return }
        if panelMode && !sessionReady {
            pendingSteering.append(phrase)   // delivered once the new conversation exists
            return
        }
        print("[voice] steering — \(phrase)")
        // A batch that was cut short did not all happen: the model's history lists it whole.
        if currentActions != nil {
            client.injectUserText("(The user interrupted: actions from your last plan that had not run yet were cancelled.)")
        }
        planEpoch += 1   // a reply already on its way describes the old instruction
        currentRequest?.cancel()
        currentRequest = nil
        currentActions?.cancel()
        currentActions = nil
        executor.flushAndCancel()
        // A voice interrupt ends the current batch but the run continues, so
        // clear the latch again or no later action would ever fire.
        executor.rearm()
        client.injectSteering(phrase)
    }

    private func finish(status: String, message: String) {
        conclude(status: 0, hudStatus: status, message: message)
    }

    /// CLI runs exit; panel sessions go back to idle and keep the app alive.
    private func conclude(status: Int32, hudStatus: String = "done", message: String = "") {
        userPaused = false
        pauseMenuItem?.title = "Pause"
        ActionLog.note("END status=\(hudStatus) elapsed=\(String(format: "%.1f", Date().timeIntervalSince(runStartedAt)))s batches=\(ranBatches) \"\(message)\"")
        guard panelMode else {
            // Say why a safety stop ended the run before the process exits.
            if !message.isEmpty && status != 0 {
                FileHandle.standardError.write(Data("skydive: \(message)\n".utf8))
            }
            terminate(status: status)
            return
        }
        running = false
        interrupted = false
        currentRequest = nil
        currentActions = nil
        sessionTask = nil
        let pendingRestart = restartTask
        restartTask = nil
        restartingCapture = false
        recorderStop = Task { [recorder] in
            await pendingRestart?.value   // a restart still in flight must finish before the final stop
            await recorder.stop()
        }
        // Drop the conversation, and the screen clips in it, while idle.
        client = BasaltClient(config: config)
        // Stopping must also stop listening, or the next spoken phrase would
        // start a new task on its own.
        voice?.stop()
        panel?.setMic(false)
        hud.clear()
        present(status: hudStatus, points: [], telemetry: "", message: message, seconds: 6)
        // Text drafted as preview steering must not become a live task when the
        // mode was switched during the run.
        if config.live != Settings.shared.live || submittedEndpoint != Settings.shared.endpointURL { panel?.clearDraft() }
        panel?.setLive(Settings.shared.live)
        panel?.setRunning(false)
        if let panel { hud.usePanel(bottomY: panel.pillBottomY, centerX: panel.pillCenterX) }   // back on the pill's screen
        panel?.setStatus(hudStatus)
    }

    /// Keeps the panel's dot and placeholder in step with what the HUD shows.
    private func present(status: String, points: [[Double]], telemetry: String,
                         message: String = "", seconds: Double = 4.0) {
        // Words for the person go in the reply bubble, which stays until they close it. While the agent
        // is acting it is click-through, so it never gets in the way of a click.
        let acting = status == "acting" || status == "starting"
        if let panel {
            if !message.isEmpty {
                replyBubble.show(message, interactive: !acting, pill: panel.pillFrame, area: panel.pillArea)
            } else if replyBubble.isShowing {
                replyBubble.setInteractive(!acting)
            }
        }
        hud.present(status: status, points: points, telemetry: telemetry,
                    message: panelMode ? "" : message, seconds: seconds)
        panel?.setStatus(status)
    }

    private func terminate(status: Int32) {
        running = false
        monitor.stop()
        voice?.stop()
        hud.clear()
        Task {
            await recorder.stop()
            // NSApplication only honors `stop` when it next handles an event,
            // and an accessory app with a click-through window receives
            // almost none, so terminate explicitly instead of risking a hang.
            await MainActor.run { exit(status) }
        }
    }
}

// MARK: - Entry

// Line-buffer stdout: a piped or redirected run should show progress as it
// happens rather than losing everything if the process is stopped.
setlinebuf(stdout)

if CommandLine.arguments.contains("--probe-server") {
    let args = CommandLine.arguments
    // Strict arguments: anything unknown (or a flag without a value) is an
    // error, so a typo like --endpoint=… can never send a key to the default server.
    do {
        let known: Set<String> = ["--endpoint", "--model", "--api-key"]
        var i = 1
        var seen = Set<String>()
        while i < args.count {
            if args[i] == "--probe-server" { i += 1; continue }
            guard known.contains(args[i]), seen.insert(args[i]).inserted,
                  args.indices.contains(i + 1), !args[i + 1].hasPrefix("--") else {
                // Never echo the offending argument: it may be a key.
                FileHandle.standardError.write(Data("probe: unsupported, repeated or incomplete arguments. Use --endpoint URL, --model NAME, --api-key KEY.\n".utf8))
                exit(2)
            }
            i += 2
        }
    }
    func validProbeURL(_ text: String?) -> URL? {
        guard let text, let u = URL(string: text),
              ["http", "https"].contains(u.scheme?.lowercased() ?? ""), u.host() != nil else { return nil }
        return u
    }
    var endpoint = Config.defaultEndpoint
    // An override that is present but invalid is an error, never a silent
    // fallback that would send a credential to the default server.
    if let env = ProcessInfo.processInfo.environment["BASALT_ENDPOINT"] {
        guard let u = validProbeURL(env) else {
            FileHandle.standardError.write(Data("probe: BASALT_ENDPOINT is not a valid http(s) address.\n".utf8))
            exit(2)
        }
        endpoint = u
    }
    if let i = args.firstIndex(of: "--endpoint") {
        guard args.indices.contains(i + 1), let u = validProbeURL(args[i + 1]) else {
            FileHandle.standardError.write(Data("probe: --endpoint needs a valid http(s) address.\n".utf8))
            exit(2)
        }
        endpoint = u
    }
    func value(after flag: String) -> String? {
        args.firstIndex(of: flag).flatMap { args.indices.contains($0 + 1) ? args[$0 + 1] : nil }
    }
    // An environment key belongs to the configured server: never hand it to a
    // server chosen with --endpoint; that needs an explicit --api-key.
    let inheritedKey = args.contains("--endpoint") ? nil : ProcessInfo.processInfo.environment["BASALT_API_KEY"]
    exit(await SelfTest.probeServer(endpoint: endpoint,
                                    model: value(after: "--model") ?? Config.defaultModel,
                                    apiKey: value(after: "--api-key") ?? inheritedKey))
}

if CommandLine.arguments.contains("--selftest") {
    exit(await SelfTest.run())
}

let options = parseCLI()

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
app.delegate = reopenDelegate

do {
    let loop = try AgentLoop(options: options)
    Task { @MainActor in
        await loop.run()
    }
    // The controller must live as long as the app: menu actions, timers and
    // event taps only hold it weakly or by raw pointer.
    withExtendedLifetime(loop) { app.run() }
} catch {
    FileHandle.standardError.write(Data("skydive: startup failed — \(error)\n".utf8))
    exit(1)
}
