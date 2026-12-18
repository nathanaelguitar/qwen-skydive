import AppKit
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
    var permissionsOnly: Bool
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
    var permissionsOnly = false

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
        switch arg {
        case "--goal":
            goal = requiredValue("--goal")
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
        case "--permissions":
            permissionsOnly = true
        case "--help", "-h":
            printUsage()
            exit(0)
        default:
            FileHandle.standardError.write(Data("skydive: unknown argument \(arg)\n".utf8))
            printUsage()
            exit(2)
        }
    }

    guard !goal.isEmpty || permissionsOnly else {
        FileHandle.standardError.write(Data("skydive: --goal is required\n".utf8))
        printUsage()
        exit(2)
    }
    guard (3.0...4.0).contains(fps) else {
        FileHandle.standardError.write(Data("skydive: --fps must be 3...4 (got \(fps))\n".utf8))
        exit(2)
    }
    return CLIOptions(goal: goal, endpoint: endpoint, apiKey: apiKey, model: model,
                      fps: fps, reasoning: reasoning, live: live, voice: voice,
                      permissionsOnly: permissionsOnly)
}

func printUsage() {
    print("""
    qwen-skydive — native macOS GUI agent driven by Qwen4-35B-A3B on Basalt.

    usage: qwen-skydive --goal "<task>" [options]
           qwen-skydive --permissions [--live] [--voice]

      --goal <text>        the task to pursue (required unless --permissions)
      --endpoint <url>     Basalt chat-completions URL
                           (env BASALT_ENDPOINT, default http://100.80.87.25:8081/v1/chat/completions)
      --model <name>       served model name (default \(Config.defaultModel))
      --api-key <key>      bearer token (env BASALT_API_KEY; optional on a tailnet)
      --fps <3|4>          clip frame rate (default 4)
      --reasoning <none|low> reasoning effort (default none)
      --live               actually fire CGEvents (default is dry-run)
      --voice              enable voice steering interrupts (asks for mic + speech)
      --permissions        open the permission setup window and exit when it is done
      -h, --help           this help

    Permissions: a first run opens a setup window for the permissions the
    selected mode needs and continues once they are granted. Screen Recording
    is always required; --live adds Accessibility and Input Monitoring;
    --voice adds Microphone and Speech Recognition.

    Kill switch: press Esc twice within 0.4 s anywhere to cancel in-flight
    work and stop the run.
    """)
}

// MARK: - Agent loop

/// Owns one run: capture -> clip -> request -> actions, until the model
/// says done/need_input, the kill switch fires, or the run is stopped.
@MainActor
final class AgentLoop {
    private let config: Config
    private let client: BasaltClient
    private let recorder: ScreenRecorder
    private let executor: ActionExecutor
    private let hud: OverlayHUD
    private let monitor: InterruptMonitor
    private var voice: VoiceInputManager?
    private var currentRequest: Task<AgentResponse, Error>?
    private var currentActions: Task<Void, Never>?
    private var latencyTelemetry: String?
    private var running = false
    private var interrupted = false

    init(options: CLIOptions) throws {
        config = Config(
            endpoint: options.endpoint,
            apiKey: options.apiKey,
            model: options.model,
            goal: options.goal,
            fps: options.fps,
            reasoning: options.reasoning,
            live: options.live
        )
        client = BasaltClient(config: config)
        recorder = try ScreenRecorder(config: config)
        executor = ActionExecutor(config: config)
        hud = OverlayHUD()
        monitor = InterruptMonitor()
        monitor.setInterruptHandler { [weak self] in self?.interrupt() }
        if options.voice {
            let voice = VoiceInputManager { [weak self] phrase in
                Task { @MainActor in self?.injectSteering(phrase) }
            }
            self.voice = voice
        }
    }

    func run() async {
        running = true
        client.seed(goal: config.goal)

        let mode = config.live ? "LIVE" : "DRY-RUN (pass --live to act)"
        print("skydive: goal \"\(config.goal)\" — \(mode)")
        print("skydive: endpoint \(config.endpoint.absoluteString) model \(config.model)")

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
        hud.present(status: "starting",
                    points: [],
                    telemetry: killSwitchInstalled ? "kill switch armed (Esc ×2)" : "kill switch OFF")
        voice?.start()

        do {
            try await recorder.start()
        } catch {
            print("skydive: \(error)")
            terminate(status: 1)
            return
        }

        while running && !interrupted {
            guard recorder.consumeTrigger() else {
                try? await Task.sleep(nanoseconds: 100_000_000)  // 0.1 s
                continue
            }
            let clip: Data
            do {
                clip = try await recorder.captureClip()
            } catch {
                print("skydive: clip failed — \(error)")
                try? await Task.sleep(nanoseconds: 500_000_000)
                continue
            }
            // A kill switch that arrived while the clip was encoding has
            // nothing to cancel yet; without this check the loop would send a
            // fresh request and wait on it.
            if interrupted { break }

            let request = Task<AgentResponse, Error> {
                try await client.send(videoBase64: clip.base64EncodedString()) { seconds, tokens in
                    Task { @MainActor in
                        let tokenText = tokens.map { "\($0) tok" } ?? "tok n/a"
                        // Kept so the per-step redraw does not immediately
                        // overwrite the latency line with the thought.
                        self.latencyTelemetry = String(format: "%.1fs • %@", seconds, tokenText)
                        self.hud.present(status: self.lastStatus, points: [],
                                         telemetry: self.latencyTelemetry ?? "")
                    }
                }
            }
            currentRequest = request

            let response: AgentResponse
            do {
                response = try await request.value
            } catch is CancellationError {
                currentRequest = nil
                continue
            } catch {
                currentRequest = nil
                if interrupted { continue }
                print("skydive: request failed — \(error)")
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                continue
            }
            currentRequest = nil
            if interrupted { continue }

            lastStatus = response.status.rawValue
            hud.present(status: response.status.rawValue,
                        points: response.actions.compactMap { $0.point2D },
                        telemetry: [latencyTelemetry, response.thought]
                            .compactMap { $0 }.joined(separator: " • "))
            print("[\(response.status.rawValue)] \(response.thought)")

            switch response.status {
            case .done:
                print("skydive: goal reported done.")
                finish()
                return
            case .needInput:
                print("skydive: blocked on user input — stopping. Re-run with more context in --goal.")
                finish()
                return
            case .acting:
                // The batch runs as its own task so the kill switch can cancel
                // it mid-action instead of only between actions.
                let actions = Task { await executor.execute(response.actions) }
                currentActions = actions
                await actions.value
                currentActions = nil
            }
        }

        finish()
    }

    private var lastStatus = "acting"

    /// Kill switch: cancels the in-flight request and flushes queued actions.
    func interrupt() {
        guard running, !interrupted else { return }
        interrupted = true
        currentRequest?.cancel()
        currentRequest = nil
        currentActions?.cancel()
        currentActions = nil
        executor.flushAndCancel()
        hud.clear()
        print("skydive: interrupt — in-flight request cancelled, action queue flushed.")
    }

    /// Voice steering: a spoken phrase interrupts the current task and
    /// becomes the next instruction, rather than being queued behind it.
    func injectSteering(_ phrase: String) {
        guard running, !interrupted else { return }
        print("[voice] steering — \(phrase)")
        currentRequest?.cancel()
        currentRequest = nil
        currentActions?.cancel()
        currentActions = nil
        executor.flushAndCancel()
        // A voice interrupt ends the current batch but the run continues, so
        // clear the latch again or no later action would ever fire.
        executor.rearm()
        client.injectUserText(phrase)
    }

    private func finish() {
        terminate(status: 0)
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

if CommandLine.arguments.contains("--selftest") {
    exit(await SelfTest.run())
}
if CommandLine.arguments.contains("--selftest-permissions") {
    exit(SelfTest.runPermissions())
}

let options = parseCLI()

let app = NSApplication.shared
app.setActivationPolicy(.accessory)

Task { @MainActor in
    switch await PermissionGate.prepare(options: options, app: app) {
    case .exit(let status):
        exit(status)
    case .proceed(let updated):
        if updated.permissionsOnly {
            exit(0)
        }
        do {
            let loop = try AgentLoop(options: updated)
            await loop.run()
        } catch {
            FileHandle.standardError.write(Data("skydive: startup failed — \(error)\n".utf8))
            exit(1)
        }
    }
}
app.run()
