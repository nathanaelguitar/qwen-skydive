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

    let args = Array(CommandLine.arguments.dropFirst())
    var i = 0
    while i < args.count {
        let arg = args[i]
        func value() -> String? {
            guard i + 1 < args.count else { return nil }
            i += 1
            return args[i]
        }
        switch arg {
        case "--goal":
            if let v = value() { goal = v }
        case "--endpoint":
            if let v = value(), let url = URL(string: v) { endpoint = url }
        case "--model":
            if let v = value() { model = v }
        case "--api-key":
            if let v = value() { apiKey = v }
        case "--fps":
            if let v = value(), let parsed = Double(v) { fps = parsed }
        case "--reasoning":
            if let v = value(), let parsed = ReasoningEffort(rawValue: v) { reasoning = parsed }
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

    guard !goal.isEmpty else {
        FileHandle.standardError.write(Data("skydive: --goal is required\n".utf8))
        printUsage()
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

    usage: qwen-skydive --goal "<task>" [options]

      --goal <text>        the task to pursue (required)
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
        monitor.start()
        voice?.start()

        let mode = config.live ? "LIVE" : "DRY-RUN (pass --live to act)"
        print("skydive: goal \"\(config.goal)\" — \(mode)")
        print("skydive: endpoint \(config.endpoint.absoluteString) model \(config.model)")

        do {
            try await recorder.start()
        } catch {
            print("skydive: \(error)")
            finish()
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

            let request = Task<AgentResponse, Error> {
                try await client.send(videoBase64: clip.base64EncodedString()) { seconds, tokens in
                    Task { @MainActor in
                        let tokenText = tokens.map { "\($0) tok" } ?? "tok n/a"
                        self.hud.present(status: self.lastStatus, points: [],
                                         telemetry: String(format: "%.1fs • %@", seconds, tokenText))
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
                        telemetry: response.thought)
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
                await executor.execute(response.actions)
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
        executor.flushAndCancel()
        hud.clear()
        print("skydive: interrupt — in-flight request cancelled, action queue flushed.")
    }

    /// Voice steering: inject a user turn mid-task.
    func injectSteering(_ phrase: String) {
        guard running, !interrupted else { return }
        print("[voice] \(phrase)")
        client.injectUserText(phrase)
    }

    private func finish() {
        running = false
        monitor.stop()
        voice?.stop()
        Task { await recorder.stop() }
        hud.clear()
        NSApplication.shared.stop(nil)
    }
}

// MARK: - Entry

let options = parseCLI()

let app = NSApplication.shared
app.setActivationPolicy(.accessory)

do {
    let loop = try AgentLoop(options: options)
    Task { @MainActor in
        await loop.run()
    }
    app.run()
} catch {
    FileHandle.standardError.write(Data("skydive: startup failed — \(error)\n".utf8))
    exit(1)
}
